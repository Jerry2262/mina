//! 单请求状态机：先存后发、设置保存、失败重试、尝试编号与旧结果丢弃。
//! 同步、无界面依赖；设置与传输由最小网关注入，方便主机测试。

use super::clear::{
    ClearAction, ClearBlockReason, ClearOutcome, ClearResult, ClearState, ClearStep,
    CLEAR_GENERATION_INITIAL, CLEAR_REVOKE_TIMEOUT_MS,
};
use super::conversation::{self, Conversation, ErrorCode, InputError, Message, Turn, TurnState};
use super::protocol::{
    self, ReasoningEffortUpdate, RequestConfig, RolePromptUpdate, SaveSettingsError, SettingsError,
    SettingsState, StreamAccumulator, TransportTerminal,
};
use super::requests::{
    AttemptSequence, RequestContent, RequestId, RequestList, RequestLog, RequestParams,
    RequestRecord, RequestResult, ServiceCategory, TimelineId,
};
use super::store::{
    ClearFilesOutcome, ClearMarkerState, LoadOutcome, MarkerRemovalOutcome, MarkerWriteOutcome,
    Store, UnavailableReason,
};

/// 设置读取/保存网关。实现方负责把 JNI 失败映射为固定状态/错误。
pub trait SettingsGateway: Send {
    fn summary(&mut self) -> SettingsState;
    fn save(&mut self, request_json: &str) -> Result<SettingsState, SaveSettingsError>;
}

/// 传输网关。正常路径异步回调 `on_result`；返回 `Err` 表示调用本身失败（按 internal）。
pub trait TransportGateway: Send {
    fn send(
        &mut self,
        request_id: u64,
        attempt_id: u64,
        clear_generation: u64,
        endpoint_url: &str,
        request_body: &str,
    ) -> Result<(), ()>;

    /// 撤销所有 `generation <= up_to_generation` 的写出许可并释放旧活动槽。
    /// 返回 true 仅在确认旧代次不能写、已获准的旧写已结束或放弃且旧槽已按身份释放；
    /// 超时或无法确认返回 false，可幂等重试继续核实。
    fn revoke_writes(&mut self, up_to_generation: u64, timeout_ms: u64) -> bool;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationView {
    Loading,
    Unavailable(UnavailableReason),
    Ready {
        conversation: Conversation,
        corrupted: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatPhase {
    Loading,
    Unavailable,
    Unconfigured,
    ConfigUnreadable,
    Waiting,
    Streaming,
    Failed,
    Empty,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamProjectionState {
    Streaming,
    FailedPartial,
}

/// 仅内存的流式临时投影；不写入对话文件、不参与上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamProjection {
    pub attempt_id: u64,
    pub text: String,
    pub state: StreamProjectionState,
}

/// 界面渲染所需的完整投影；规则与存档才是真源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSnapshot {
    pub loading: bool,
    pub settings: SettingsState,
    pub conversation: ConversationView,
    pub stream: Option<StreamProjection>,
    /// 当前角色时间线；单角色阶段固定为 `TimelineId::DEFAULT`。
    pub timeline_id: u64,
    /// 当前时间线的请求记录集修订号，用于触发按需查询；不包含正文或摘要。
    pub request_revision: u64,
    pub clear_state: ClearState,
    /// 进程内清除代次；旧代次命令、查询与快照无效。
    pub clear_generation: u64,
}

impl ChatSnapshot {
    pub fn loading() -> Self {
        Self {
            loading: true,
            settings: SettingsState::Missing,
            conversation: ConversationView::Loading,
            stream: None,
            timeline_id: TimelineId::DEFAULT.get(),
            request_revision: 0,
            clear_state: ClearState::Ready,
            clear_generation: CLEAR_GENERATION_INITIAL,
        }
    }

    pub fn phase(&self) -> ChatPhase {
        if self.loading || matches!(&self.conversation, ConversationView::Loading) {
            return ChatPhase::Loading;
        }
        if matches!(&self.conversation, ConversationView::Unavailable(_)) {
            return ChatPhase::Unavailable;
        }
        if !self.settings.is_configured() {
            return if matches!(&self.settings, SettingsState::Unreadable) {
                ChatPhase::ConfigUnreadable
            } else {
                ChatPhase::Unconfigured
            };
        }
        let ConversationView::Ready { conversation, .. } = &self.conversation else {
            return ChatPhase::Unavailable;
        };
        match &conversation.turn {
            Some(turn) if turn.state == TurnState::Pending => {
                if self.stream.as_ref().is_some_and(|projection| {
                    projection.attempt_id == turn.attempt_id
                        && projection.state == StreamProjectionState::Streaming
                }) {
                    ChatPhase::Streaming
                } else {
                    ChatPhase::Waiting
                }
            }
            Some(_) => ChatPhase::Failed,
            None if conversation.messages.is_empty() => ChatPhase::Empty,
            None => ChatPhase::Ready,
        }
    }

    pub fn pending_attempt(&self) -> Option<u64> {
        match &self.conversation {
            ConversationView::Ready { conversation, .. } => conversation
                .turn
                .as_ref()
                .filter(|turn| turn.state == TurnState::Pending)
                .map(|turn| turn.attempt_id),
            _ => None,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending_attempt().is_some()
    }

    pub fn failed_turn(&self) -> Option<&Turn> {
        match &self.conversation {
            ConversationView::Ready { conversation, .. } => conversation
                .turn
                .as_ref()
                .filter(|turn| turn.state == TurnState::Failed),
            _ => None,
        }
    }

    pub fn failure_message(&self) -> Option<&'static str> {
        self.failed_turn()
            .and_then(|turn| turn.error)
            .map(ErrorCode::user_message)
    }

    pub fn messages(&self) -> &[Message] {
        match &self.conversation {
            ConversationView::Ready { conversation, .. } => &conversation.messages,
            _ => &[],
        }
    }

    pub fn corrupted(&self) -> bool {
        match &self.conversation {
            ConversationView::Ready { corrupted, .. } => *corrupted,
            _ => false,
        }
    }

    pub fn stream(&self) -> Option<&StreamProjection> {
        self.stream.as_ref()
    }

    /// 清除中、未完成或待核实时，对话内容被遮蔽并暂停发送、重试、回看与设置。
    pub fn clear_locks_chat(&self) -> bool {
        self.clear_state.locks_chat()
    }

    /// 清除入口是否可用；未来版或存储读失败时保留存档并禁用。
    pub fn clear_available(&self) -> bool {
        self.clear_block_reason().is_none()
    }

    pub fn clear_block_reason(&self) -> Option<ClearBlockReason> {
        if self.loading || matches!(&self.conversation, ConversationView::Loading) {
            return Some(ClearBlockReason::Loading);
        }
        if self.clear_state.locks_chat() {
            return Some(ClearBlockReason::InProgress);
        }
        match &self.conversation {
            ConversationView::Unavailable(UnavailableReason::UnsupportedVersion) => {
                Some(ClearBlockReason::UnsupportedVersion)
            }
            ConversationView::Unavailable(UnavailableReason::Storage) => {
                Some(ClearBlockReason::Storage)
            }
            _ => None,
        }
    }

    /// 设置入口在读取中与等待回复时禁用；对话不可用或未配置时仍可用。
    pub fn settings_enabled(&self) -> bool {
        !self.loading && self.pending_attempt().is_none() && !self.clear_state.locks_chat()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendRejection {
    Empty,
    TooLong,
    Busy,
    Unavailable,
    NotConfigured,
    Config,
    NotSaved,
    Stale,
    ClearInProgress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    Accepted { attempt_id: u64 },
    Rejected(SendRejection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryRejection {
    Busy,
    Unavailable,
    NotConfigured,
    Config,
    NotSaved,
    NothingToRetry,
    Stale,
    ClearInProgress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryOutcome {
    Accepted { attempt_id: u64 },
    Rejected(RetryRejection),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveSettingsOutcome {
    Saved(SettingsState),
    Invalid,
    KeyRequired,
    /// 角色设定超过 2000 字（桥错误码 role_too_long）。
    RoleTooLong,
    /// 角色设定包含不支持的字符（桥错误码 role_invalid）。
    RoleInvalid,
    Storage,
    /// 请求进行中禁止改配置；界面同时禁用设置入口，这里是控制器层兜底。
    Busy,
}

pub struct ChatController {
    store: Store,
    settings: Box<dyn SettingsGateway>,
    transport: Box<dyn TransportGateway>,
    settings_state: SettingsState,
    conversation: Option<Conversation>,
    unavailable: Option<UnavailableReason>,
    corrupted: bool,
    loaded: bool,
    stream: Option<StreamProjection>,
    stream_parser: Option<StreamAccumulator>,
    attempt_stream: bool,
    timeline_id: TimelineId,
    requests: RequestLog,
    current_request_id: Option<RequestId>,
    clear_state: ClearState,
    clear_generation: u64,
    clear_committed: bool,
    clear_start_uncertain: bool,
    clear_epoch_counted: bool,
    pending_clear_action: Option<ClearAction>,
}

impl ChatController {
    pub fn new(
        store: Store,
        settings: Box<dyn SettingsGateway>,
        transport: Box<dyn TransportGateway>,
    ) -> Self {
        Self {
            store,
            settings,
            transport,
            settings_state: SettingsState::Missing,
            conversation: None,
            unavailable: None,
            corrupted: false,
            loaded: false,
            stream: None,
            stream_parser: None,
            attempt_stream: false,
            timeline_id: TimelineId::DEFAULT,
            requests: RequestLog::new(),
            current_request_id: None,
            clear_state: ClearState::Ready,
            clear_generation: CLEAR_GENERATION_INITIAL,
            clear_committed: false,
            clear_start_uncertain: false,
            clear_epoch_counted: false,
            pending_clear_action: None,
        }
    }

    /// 首次读取本机对话与设置摘要；只执行一次，不发起网络请求。
    /// 在读取、隔离、恢复或写入对话前先检查清除标记。
    pub fn load(&mut self) -> ChatSnapshot {
        if !self.loaded {
            self.requests.invalidate_timeline(self.timeline_id);
            self.current_request_id = None;
            self.stream = None;
            self.stream_parser = None;
            self.attempt_stream = false;
            self.settings_state = self.settings.summary();
            match self.store.check_clear_marker() {
                ClearMarkerState::Present => {
                    self.loaded = true;
                    self.clear_generation += 1;
                    self.clear_epoch_counted = true;
                    self.clear_committed = true;
                    self.clear_start_uncertain = false;
                    self.clear_state = ClearState::Clearing;
                    self.conversation = Some(Conversation::new());
                    self.unavailable = None;
                    self.corrupted = false;
                    let _ = self.run_committed_clear();
                }
                ClearMarkerState::Unknown => {
                    self.loaded = true;
                    self.clear_state = ClearState::PendingVerification;
                    self.clear_committed = false;
                    self.clear_start_uncertain = false;
                    self.clear_epoch_counted = false;
                    self.conversation = Some(Conversation::new());
                    self.unavailable = None;
                    self.corrupted = false;
                }
                ClearMarkerState::Absent => {
                    self.loaded = true;
                    self.clear_state = ClearState::Ready;
                    self.load_conversation();
                }
            }
            self.loaded = true;
        }
        self.snapshot()
    }

    pub fn snapshot(&self) -> ChatSnapshot {
        let clear_locks = self.clear_state.locks_chat();
        let conversation = if !self.loaded {
            ConversationView::Loading
        } else if clear_locks {
            ConversationView::Ready {
                conversation: Conversation::new(),
                corrupted: false,
            }
        } else if let Some(conversation) = &self.conversation {
            ConversationView::Ready {
                conversation: conversation.clone(),
                corrupted: self.corrupted,
            }
        } else {
            ConversationView::Unavailable(self.unavailable.unwrap_or(UnavailableReason::Storage))
        };
        ChatSnapshot {
            loading: !self.loaded,
            settings: self.settings_state.clone(),
            conversation,
            stream: if clear_locks {
                None
            } else {
                self.stream.clone()
            },
            timeline_id: self.timeline_id.get(),
            request_revision: self.requests.revision(self.timeline_id),
            clear_state: self.clear_state,
            clear_generation: self.clear_generation,
        }
    }

    pub fn timeline_id(&self) -> u64 {
        self.timeline_id.get()
    }

    pub fn request_revision(&self) -> u64 {
        self.requests.revision(self.timeline_id)
    }

    pub fn clear_generation(&self) -> u64 {
        self.clear_generation
    }

    pub fn clear_state(&self) -> ClearState {
        self.clear_state
    }

    pub fn request_list(&self) -> RequestList {
        if self.clear_state.locks_chat() {
            return RequestList {
                has_evicted: false,
                entries: Vec::new(),
            };
        }
        self.requests.list(self.timeline_id)
    }

    pub fn request_detail(&self, id: u64) -> Option<&RequestRecord> {
        if self.clear_state.locks_chat() {
            return None;
        }
        self.requests.detail(self.timeline_id, RequestId::new(id))
    }

    pub fn current_request_id(&self) -> Option<RequestId> {
        self.current_request_id
    }

    #[cfg(test)]
    fn request_id_for_attempt(&self, attempt_id: u64) -> Option<RequestId> {
        self.requests
            .list(self.timeline_id)
            .entries
            .into_iter()
            .find_map(|summary| {
                self.requests
                    .detail(self.timeline_id, summary.id)
                    .filter(|record| record.attempt_id == attempt_id)
                    .map(|record| record.id)
            })
    }

    /// 发送新消息：校验 -> 保存用户消息与等待状态 -> 清空由界面负责 -> 发出请求。
    pub fn send_message(&mut self, text: &str) -> SendOutcome {
        self.send_message_with_generation(text, self.clear_generation)
    }

    /// 带清除代次的发送；旧代次或清除锁定时拒绝，不保存、不发送。
    pub fn send_message_with_generation(
        &mut self,
        text: &str,
        clear_generation: u64,
    ) -> SendOutcome {
        if !self.loaded {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        }
        if clear_generation != self.clear_generation {
            return SendOutcome::Rejected(SendRejection::Stale);
        }
        if self.clear_state.locks_chat() {
            return SendOutcome::Rejected(SendRejection::ClearInProgress);
        }
        let Some(current) = self.conversation.clone() else {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        };
        if current
            .turn
            .as_ref()
            .is_some_and(|turn| turn.state == TurnState::Pending)
        {
            return SendOutcome::Rejected(SendRejection::Busy);
        }
        match conversation::validate_user_input(text) {
            Err(InputError::Empty) => return SendOutcome::Rejected(SendRejection::Empty),
            Err(InputError::TooLong) => return SendOutcome::Rejected(SendRejection::TooLong),
            Ok(()) => {}
        }
        let config = match self.prepare_request_config() {
            Ok(config) => config,
            Err(rejection) => return SendOutcome::Rejected(rejection),
        };
        let stream_enabled = self.settings_state.stream_enabled();
        let mut next = current;
        let attempt_id = match next.begin_new_turn(text) {
            Ok(attempt_id) => attempt_id,
            Err(_) => return SendOutcome::Rejected(SendRejection::Unavailable),
        };
        let turn_number = next.current_turn_number().unwrap_or(0);
        if self.store.save(&next).is_err() {
            return SendOutcome::Rejected(SendRejection::NotSaved);
        }
        self.conversation = Some(next);
        self.begin_stream_attempt(stream_enabled);
        let request_id = self.accept_request(
            turn_number,
            attempt_id,
            AttemptSequence::First,
            &config,
            stream_enabled,
        );
        self.dispatch(attempt_id, request_id, &config, stream_enabled);
        SendOutcome::Accepted { attempt_id }
    }

    /// 重试最新失败轮次：复用用户消息，写入新的等待状态后再发送。
    pub fn retry(&mut self) -> RetryOutcome {
        self.retry_with_generation(self.clear_generation)
    }

    /// 带清除代次的重试；旧代次或清除锁定时拒绝，不保存、不发送。
    pub fn retry_with_generation(&mut self, clear_generation: u64) -> RetryOutcome {
        if !self.loaded {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        }
        if clear_generation != self.clear_generation {
            return RetryOutcome::Rejected(RetryRejection::Stale);
        }
        if self.clear_state.locks_chat() {
            return RetryOutcome::Rejected(RetryRejection::ClearInProgress);
        }
        let Some(current) = self.conversation.clone() else {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        };
        match current.turn.as_ref() {
            Some(turn) if turn.state == TurnState::Pending => {
                return RetryOutcome::Rejected(RetryRejection::Busy)
            }
            Some(turn) if turn.state == TurnState::Failed => {}
            _ => return RetryOutcome::Rejected(RetryRejection::NothingToRetry),
        }
        let config = match self.prepare_request_config() {
            Ok(config) => config,
            Err(SendRejection::NotConfigured) => {
                return RetryOutcome::Rejected(RetryRejection::NotConfigured)
            }
            Err(SendRejection::Config) => return RetryOutcome::Rejected(RetryRejection::Config),
            Err(_) => return RetryOutcome::Rejected(RetryRejection::Unavailable),
        };
        let stream_enabled = self.settings_state.stream_enabled();
        let mut next = current;
        let attempt_id = match next.begin_retry() {
            Ok(attempt_id) => attempt_id,
            Err(_) => return RetryOutcome::Rejected(RetryRejection::NothingToRetry),
        };
        let turn_number = next.current_turn_number().unwrap_or(0);
        if self.store.save(&next).is_err() {
            return RetryOutcome::Rejected(RetryRejection::NotSaved);
        }
        self.conversation = Some(next);
        self.begin_stream_attempt(stream_enabled);
        let sequence = self.next_retry_sequence(turn_number);
        let request_id =
            self.accept_request(turn_number, attempt_id, sequence, &config, stream_enabled);
        self.dispatch(attempt_id, request_id, &config, stream_enabled);
        RetryOutcome::Accepted { attempt_id }
    }

    /// 处理清除命令：`Start` 新清除、`Retry` 继续未完成清除、`Recheck` 重新检查待核实。
    /// 单线程测试辅助；运行时先调用 `clear_begin` 发布 Clearing 快照，再调用 `clear_continue`。
    pub fn clear(&mut self, action: ClearAction, clear_generation: u64) -> ClearOutcome {
        match self.clear_begin(action, clear_generation) {
            ClearStep::Finished(outcome) => outcome,
            ClearStep::Started => self.clear_continue(),
        }
    }

    /// 校验代次与状态并进入 Clearing；开始阻塞工作前由运行时发布中间快照。
    pub fn clear_begin(&mut self, action: ClearAction, clear_generation: u64) -> ClearStep {
        if !self.loaded {
            return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked));
        }
        if clear_generation != self.clear_generation {
            return ClearStep::Finished(self.clear_outcome(ClearResult::Stale));
        }
        match action {
            ClearAction::Start => {
                if self.clear_state != ClearState::Ready || self.clear_blocked_reason().is_some() {
                    return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked));
                }
                self.clear_generation += 1;
                self.clear_state = ClearState::Clearing;
                self.clear_committed = false;
                self.clear_start_uncertain = true;
                self.clear_epoch_counted = true;
                self.pending_clear_action = Some(action);
                ClearStep::Started
            }
            ClearAction::Retry => {
                if self.clear_state != ClearState::Incomplete {
                    return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked));
                }
                self.clear_state = ClearState::Clearing;
                self.pending_clear_action = Some(action);
                ClearStep::Started
            }
            ClearAction::Recheck => {
                if self.clear_state != ClearState::PendingVerification {
                    return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked));
                }
                self.clear_state = ClearState::Clearing;
                self.pending_clear_action = Some(action);
                ClearStep::Started
            }
        }
    }

    /// 执行已开始的清除工作并返回最终状态；调用方随后发布最终快照。
    pub fn clear_continue(&mut self) -> ClearOutcome {
        let Some(action) = self.pending_clear_action.take() else {
            return self.clear_outcome(ClearResult::Blocked);
        };
        match action {
            ClearAction::Start => self.continue_start_clear(),
            ClearAction::Retry | ClearAction::Recheck => self.continue_pending_clear(),
        }
    }

    fn continue_start_clear(&mut self) -> ClearOutcome {
        match self.store.write_clear_marker() {
            MarkerWriteOutcome::NotWritten => {
                self.clear_state = ClearState::Ready;
                self.clear_committed = false;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = false;
                self.clear_outcome(ClearResult::NotStarted)
            }
            MarkerWriteOutcome::Written => {
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = true;
                self.run_committed_clear()
            }
            MarkerWriteOutcome::Unknown => {
                self.clear_state = ClearState::PendingVerification;
                self.clear_committed = false;
                self.clear_start_uncertain = true;
                self.clear_epoch_counted = true;
                self.clear_outcome(ClearResult::PendingVerification)
            }
        }
    }

    fn continue_pending_clear(&mut self) -> ClearOutcome {
        match self.store.check_clear_marker() {
            ClearMarkerState::Present => {
                if !self.clear_epoch_counted {
                    self.clear_generation += 1;
                    self.clear_epoch_counted = true;
                }
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.run_committed_clear()
            }
            ClearMarkerState::Unknown => {
                self.clear_state = ClearState::PendingVerification;
                self.clear_outcome(ClearResult::PendingVerification)
            }
            ClearMarkerState::Absent => {
                let committed = self.clear_committed;
                let uncertain_start = self.clear_start_uncertain;
                match self.store.has_conversation_files() {
                    None => {
                        self.clear_state = ClearState::PendingVerification;
                        self.clear_outcome(ClearResult::PendingVerification)
                    }
                    Some(has_files) => {
                        if !uncertain_start {
                            if has_files {
                                // 标记已确认缺失并同步成功：不再删除，只按现状加载。
                                self.load_conversation();
                            } else {
                                self.conversation = Some(Conversation::new());
                                self.unavailable = None;
                                self.corrupted = false;
                            }
                        }
                        self.clear_state = ClearState::Ready;
                        self.clear_committed = false;
                        self.clear_start_uncertain = false;
                        self.clear_epoch_counted = false;
                        let result = if uncertain_start {
                            ClearResult::NotStarted
                        } else if committed {
                            if has_files {
                                ClearResult::Restored
                            } else {
                                ClearResult::Cleared
                            }
                        } else {
                            ClearResult::Restored
                        };
                        self.clear_outcome(result)
                    }
                }
            }
        }
    }

    fn run_committed_clear(&mut self) -> ClearOutcome {
        self.invalidate_for_clear();
        if !self.transport.revoke_writes(
            self.clear_generation.saturating_sub(1),
            CLEAR_REVOKE_TIMEOUT_MS,
        ) {
            self.clear_state = ClearState::Incomplete;
            self.clear_committed = true;
            self.clear_start_uncertain = false;
            self.clear_epoch_counted = true;
            return self.clear_outcome(ClearResult::Incomplete);
        }
        if self.store.clear_conversation_files() != ClearFilesOutcome::Cleared {
            self.clear_state = ClearState::Incomplete;
            self.clear_committed = true;
            self.clear_start_uncertain = false;
            self.clear_epoch_counted = true;
            return self.clear_outcome(ClearResult::Incomplete);
        }
        match self.store.remove_clear_marker() {
            MarkerRemovalOutcome::RemovedSynced => {
                self.clear_state = ClearState::Ready;
                self.conversation = Some(Conversation::new());
                self.unavailable = None;
                self.corrupted = false;
                self.clear_committed = false;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = false;
                self.clear_outcome(ClearResult::Cleared)
            }
            MarkerRemovalOutcome::RemovedUnsynced | MarkerRemovalOutcome::Unknown => {
                self.clear_state = ClearState::PendingVerification;
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = true;
                self.clear_outcome(ClearResult::PendingVerification)
            }
            MarkerRemovalOutcome::StillPresent => {
                self.clear_state = ClearState::Incomplete;
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = true;
                self.clear_outcome(ClearResult::Incomplete)
            }
        }
    }

    fn invalidate_for_clear(&mut self) {
        self.requests.invalidate_timeline(self.timeline_id);
        self.current_request_id = None;
        self.stream = None;
        self.stream_parser = None;
        self.attempt_stream = false;
        self.conversation = Some(Conversation::new());
        self.unavailable = None;
        self.corrupted = false;
    }

    fn load_conversation(&mut self) {
        match self.store.load() {
            LoadOutcome::Loaded {
                conversation,
                corrupted,
            } => {
                self.conversation = Some(conversation);
                self.unavailable = None;
                self.corrupted = corrupted;
            }
            LoadOutcome::Unavailable(reason) => {
                self.conversation = None;
                self.unavailable = Some(reason);
                self.corrupted = false;
            }
        }
    }

    fn clear_blocked_reason(&self) -> Option<ClearBlockReason> {
        if !self.loaded {
            return Some(ClearBlockReason::Loading);
        }
        if self.clear_state.locks_chat() {
            return Some(ClearBlockReason::InProgress);
        }
        match self.unavailable {
            Some(UnavailableReason::UnsupportedVersion) => {
                Some(ClearBlockReason::UnsupportedVersion)
            }
            Some(UnavailableReason::Storage) => Some(ClearBlockReason::Storage),
            _ => None,
        }
    }

    fn clear_outcome(&self, result: ClearResult) -> ClearOutcome {
        ClearOutcome {
            clear_generation: self.clear_generation,
            result,
        }
    }

    /// 处理流式数据回调；按请求标识匹配，只接受当前等待中的尝试，旧/重复/终止后丢弃。
    pub fn on_request_stream_data(&mut self, request_id: RequestId, data: &str) {
        if self.current_request_id != Some(request_id) {
            return;
        }
        let Some(attempt_id) = self
            .requests
            .detail(self.timeline_id, request_id)
            .map(|record| record.attempt_id)
        else {
            return;
        };
        let Some(current) = self.conversation.as_ref() else {
            return;
        };
        let Some(turn) = current.turn.as_ref() else {
            return;
        };
        if turn.state != TurnState::Pending {
            return;
        }
        if !self.attempt_stream {
            return;
        }
        let Some(parser) = self.stream_parser.as_mut() else {
            return;
        };
        parser.on_data(data);
        self.stream = parser.partial().map(|text| StreamProjection {
            attempt_id,
            text: text.to_string(),
            state: StreamProjectionState::Streaming,
        });
    }

    /// 处理传输终态回调；按请求标识匹配，只有当前等待中的尝试才被接受，其余全部丢弃。
    pub fn on_request_result(&mut self, request_id: RequestId, result_json: &str) {
        if self.current_request_id != Some(request_id) {
            return;
        }
        let Some(attempt_id) = self
            .requests
            .detail(self.timeline_id, request_id)
            .map(|record| record.attempt_id)
        else {
            return;
        };
        let Some(current) = self.conversation.clone() else {
            return;
        };
        let Some(turn) = current.turn.as_ref() else {
            return;
        };
        if turn.state != TurnState::Pending {
            return;
        }
        self.current_request_id = None;
        match protocol::parse_transport_terminal(result_json) {
            Ok(TransportTerminal::Error(code)) => {
                let code = self.finish_terminal_error(attempt_id, code);
                self.requests
                    .mark_result(request_id, RequestResult::Failed(code));
            }
            Ok(TransportTerminal::Body(body)) => {
                let stream_data_seen = self.attempt_stream
                    && self
                        .stream_parser
                        .as_ref()
                        .is_some_and(StreamAccumulator::saw_data);
                if stream_data_seen {
                    let code = self.finish_terminal_error(attempt_id, ErrorCode::InvalidResponse);
                    self.requests
                        .mark_result(request_id, RequestResult::Failed(code));
                    return;
                }
                self.stream = None;
                self.stream_parser = None;
                self.attempt_stream = false;
                let completion = protocol::parse_chat_completion(&body);
                match completion.result {
                    Ok(content) => {
                        let result = self.complete_attempt(attempt_id, content);
                        self.requests.mark_result(request_id, result);
                    }
                    Err(code) => {
                        self.fail_attempt_with_partial(attempt_id, code, completion.partial);
                        self.requests
                            .mark_result(request_id, RequestResult::Failed(code));
                    }
                }
            }
            Ok(TransportTerminal::StreamEnd) => {
                if !self.attempt_stream {
                    self.fail_attempt(attempt_id, ErrorCode::InvalidResponse);
                    self.requests.mark_result(
                        request_id,
                        RequestResult::Failed(ErrorCode::InvalidResponse),
                    );
                    return;
                }
                let Some(parser) = self.stream_parser.take() else {
                    self.fail_attempt(attempt_id, ErrorCode::InvalidResponse);
                    self.requests.mark_result(
                        request_id,
                        RequestResult::Failed(ErrorCode::InvalidResponse),
                    );
                    return;
                };
                self.attempt_stream = false;
                let completion = parser.finish();
                match completion.result {
                    Ok(content) => {
                        let result = self.complete_attempt(attempt_id, content);
                        self.requests.mark_result(request_id, result);
                    }
                    Err(code) => {
                        self.fail_attempt_with_partial(attempt_id, code, completion.partial);
                        self.requests
                            .mark_result(request_id, RequestResult::Failed(code));
                    }
                }
            }
            Err(code) => {
                let code = self.finish_terminal_error(attempt_id, code);
                self.requests
                    .mark_result(request_id, RequestResult::Failed(code));
            }
        }
    }

    /// 原生阶段证据只更新记录，不改变对话状态；未知或失效请求忽略。
    pub fn on_request_stage(&mut self, request_id: RequestId, stage: &str) -> bool {
        match stage {
            "pre_write" => self.requests.mark_pre_write_rejected(request_id),
            "written" => self.requests.mark_written(request_id),
            "response" => self.requests.mark_response(request_id),
            _ => false,
        }
    }

    fn finish_terminal_error(&mut self, attempt_id: u64, terminal_code: ErrorCode) -> ErrorCode {
        let parser_error = self
            .stream_parser
            .as_ref()
            .and_then(StreamAccumulator::error);
        let filtered = self
            .stream_parser
            .as_ref()
            .is_some_and(StreamAccumulator::filtered);
        let partial = if filtered {
            None
        } else {
            self.stream_parser
                .as_ref()
                .and_then(|parser| parser.partial().map(str::to_string))
        };
        let code = parser_error.unwrap_or_else(|| {
            if filtered {
                ErrorCode::Filtered
            } else {
                terminal_code
            }
        });
        let config_changed = matches!(code, ErrorCode::Config | ErrorCode::NotConfigured)
            || matches!(terminal_code, ErrorCode::Config | ErrorCode::NotConfigured);
        self.fail_attempt_with_partial(attempt_id, code, partial);
        if config_changed {
            self.refresh_settings();
        }
        code
    }

    /// 兜底超时：仅当尝试编号仍是当前等待中的尝试时生效。
    pub fn expire_attempt(&mut self, attempt_id: u64) -> bool {
        let Some(current) = self.conversation.as_ref() else {
            return false;
        };
        let Some(turn) = current.turn.as_ref() else {
            return false;
        };
        if turn.state != TurnState::Pending || turn.attempt_id != attempt_id {
            return false;
        }
        let parser_error = self
            .stream_parser
            .as_ref()
            .and_then(StreamAccumulator::error);
        let filtered = self
            .stream_parser
            .as_ref()
            .is_some_and(StreamAccumulator::filtered);
        let partial = if filtered {
            None
        } else {
            self.stream_parser
                .as_ref()
                .and_then(|parser| parser.partial().map(str::to_string))
        };
        let code = parser_error.unwrap_or_else(|| {
            if filtered {
                ErrorCode::Filtered
            } else {
                ErrorCode::Timeout
            }
        });
        self.fail_attempt_with_partial(attempt_id, code, partial);
        true
    }

    /// 兜底超时按请求标识匹配；旧请求超时不能结束新尝试。
    pub fn expire_request(&mut self, request_id: RequestId) -> bool {
        if self.current_request_id != Some(request_id) {
            return false;
        }
        let Some(attempt_id) = self
            .requests
            .detail(self.timeline_id, request_id)
            .map(|record| record.attempt_id)
        else {
            return false;
        };
        if !self.expire_attempt(attempt_id) {
            return false;
        }
        self.current_request_id = None;
        let code = self
            .conversation
            .as_ref()
            .and_then(|conversation| conversation.turn.as_ref())
            .and_then(|turn| turn.error)
            .unwrap_or(ErrorCode::Timeout);
        self.requests
            .mark_result(request_id, RequestResult::Failed(code));
        true
    }

    /// 旧界面保存入口：省略 reasoningEffort，由 Kotlin 保留旧值或按换源/换模型清除。
    pub fn save_settings(
        &mut self,
        base_url: &str,
        model: &str,
        api_key: &str,
    ) -> SaveSettingsOutcome {
        self.save_settings_with_stream_and_effort_and_role(
            base_url,
            model,
            api_key,
            None,
            ReasoningEffortUpdate::Omitted,
            RolePromptUpdate::Omitted,
        )
    }

    /// 保存设置并显式提交流式开关；`None` 时请求省略 `streamEnabled`。
    pub fn save_settings_with_stream(
        &mut self,
        base_url: &str,
        model: &str,
        api_key: &str,
        stream_enabled: Option<bool>,
    ) -> SaveSettingsOutcome {
        self.save_settings_with_stream_and_effort_and_role(
            base_url,
            model,
            api_key,
            stream_enabled,
            ReasoningEffortUpdate::Omitted,
            RolePromptUpdate::Omitted,
        )
    }

    /// 保存设置并提交思考强度更新；`Omitted` 保留旧值，`Clear` 显式清空。
    pub fn save_settings_with_effort(
        &mut self,
        base_url: &str,
        model: &str,
        api_key: &str,
        reasoning_effort: ReasoningEffortUpdate,
    ) -> SaveSettingsOutcome {
        self.save_settings_with_stream_and_effort_and_role(
            base_url,
            model,
            api_key,
            None,
            reasoning_effort,
            RolePromptUpdate::Omitted,
        )
    }

    /// 保存设置并提交角色更新；`Omitted` 保留旧值，`Clear` 显式清空。
    pub fn save_settings_with_role(
        &mut self,
        base_url: &str,
        model: &str,
        api_key: &str,
        role_prompt: RolePromptUpdate,
    ) -> SaveSettingsOutcome {
        self.save_settings_with_stream_and_effort_and_role(
            base_url,
            model,
            api_key,
            None,
            ReasoningEffortUpdate::Omitted,
            role_prompt,
        )
    }

    /// 组合保存设置：流式开关与思考强度同一次原子提交，保留旧角色。
    pub fn save_settings_with_stream_and_effort(
        &mut self,
        base_url: &str,
        model: &str,
        api_key: &str,
        stream_enabled: Option<bool>,
        reasoning_effort: ReasoningEffortUpdate,
    ) -> SaveSettingsOutcome {
        self.save_settings_with_stream_and_effort_and_role(
            base_url,
            model,
            api_key,
            stream_enabled,
            reasoning_effort,
            RolePromptUpdate::Omitted,
        )
    }

    /// 组合保存设置：流式开关、思考强度与角色同一次原子提交。Rust 先校验，
    /// Kotlin 权威；只读写设置文件，不碰对话、不发送。
    pub fn save_settings_with_stream_and_effort_and_role(
        &mut self,
        base_url: &str,
        model: &str,
        api_key: &str,
        stream_enabled: Option<bool>,
        reasoning_effort: ReasoningEffortUpdate,
        role_prompt: RolePromptUpdate,
    ) -> SaveSettingsOutcome {
        if self.has_pending_turn() || self.clear_state.locks_chat() {
            return SaveSettingsOutcome::Busy;
        }
        let validated = match protocol::validate_settings(
            &self.settings_state,
            base_url,
            model,
            api_key,
            stream_enabled,
            reasoning_effort,
            role_prompt,
        ) {
            Ok(validated) => validated,
            Err(SettingsError::Invalid) => return SaveSettingsOutcome::Invalid,
            Err(SettingsError::KeyRequired) => return SaveSettingsOutcome::KeyRequired,
            Err(SettingsError::RoleTooLong) => return SaveSettingsOutcome::RoleTooLong,
            Err(SettingsError::RoleInvalid) => return SaveSettingsOutcome::RoleInvalid,
        };
        let request_json = protocol::save_settings_request_json(&validated);
        match self.settings.save(&request_json) {
            Ok(summary) => {
                self.settings_state = summary.clone();
                SaveSettingsOutcome::Saved(summary)
            }
            Err(SaveSettingsError::Invalid) => SaveSettingsOutcome::Invalid,
            Err(SaveSettingsError::KeyRequired) => SaveSettingsOutcome::KeyRequired,
            Err(SaveSettingsError::RoleTooLong) => SaveSettingsOutcome::RoleTooLong,
            Err(SaveSettingsError::RoleInvalid) => SaveSettingsOutcome::RoleInvalid,
            Err(SaveSettingsError::Storage) => SaveSettingsOutcome::Storage,
        }
    }

    fn endpoint_from_settings(&self) -> Result<RequestConfig, SendRejection> {
        match &self.settings_state {
            SettingsState::Ok {
                base_url,
                model,
                has_key: true,
                ..
            } => {
                protocol::prepare_request_config(base_url, model).map_err(|_| SendRejection::Config)
            }
            _ => Err(SendRejection::NotConfigured),
        }
    }

    fn prepare_request_config(&mut self) -> Result<RequestConfig, SendRejection> {
        match self.endpoint_from_settings() {
            Ok(config) => Ok(config),
            Err(SendRejection::Config) => {
                self.refresh_settings();
                self.endpoint_from_settings()
            }
            Err(other) => Err(other),
        }
    }

    fn refresh_settings(&mut self) {
        self.settings_state = self.settings.summary();
    }

    fn has_pending_turn(&self) -> bool {
        self.conversation
            .as_ref()
            .and_then(|conversation| conversation.turn.as_ref())
            .is_some_and(|turn| turn.state == TurnState::Pending)
    }

    fn accept_request(
        &mut self,
        turn_number: u64,
        attempt_id: u64,
        sequence: AttemptSequence,
        config: &RequestConfig,
        stream_enabled: bool,
    ) -> RequestId {
        let params = RequestParams {
            model: config.model.clone(),
            service: ServiceCategory::from_base_url(&config.base_url),
            stream: stream_enabled,
            reasoning_effort: self.settings_state.reasoning_effort(),
        };
        let request_id =
            self.requests
                .accept(self.timeline_id, turn_number, attempt_id, sequence, params);
        self.current_request_id = Some(request_id);
        request_id
    }

    fn next_retry_sequence(&self, turn_number: u64) -> AttemptSequence {
        for summary in self.requests.list(self.timeline_id).entries {
            if summary.turn_number != turn_number {
                continue;
            }
            return match summary.sequence {
                AttemptSequence::First => AttemptSequence::Retry(1),
                AttemptSequence::Retry(n) => AttemptSequence::Retry(n.saturating_add(1)),
                AttemptSequence::RetryUnknown => AttemptSequence::RetryUnknown,
            };
        }
        AttemptSequence::RetryUnknown
    }

    /// 当前等待中的尝试是否使用流式请求（供宿主兜底计时选择时限）。
    pub fn pending_stream_enabled(&self) -> bool {
        self.has_pending_turn() && self.attempt_stream
    }

    fn begin_stream_attempt(&mut self, stream_enabled: bool) {
        self.stream = None;
        self.attempt_stream = stream_enabled;
        self.stream_parser = if stream_enabled {
            Some(StreamAccumulator::new())
        } else {
            None
        };
    }

    fn dispatch(
        &mut self,
        attempt_id: u64,
        request_id: RequestId,
        config: &RequestConfig,
        stream_enabled: bool,
    ) {
        let reasoning_effort = self.settings_state.reasoning_effort();
        let role_prompt = self.settings_state.role_prompt();
        let Some(plan) = self
            .conversation
            .as_ref()
            .and_then(|conversation| conversation.context_plan())
        else {
            self.current_request_id = None;
            self.requests
                .mark_result(request_id, RequestResult::Failed(ErrorCode::Internal));
            self.fail_attempt(attempt_id, ErrorCode::Internal);
            return;
        };
        if let Some(content) = RequestContent::from_plan(role_prompt, &plan) {
            self.requests.attach_content(request_id, content);
        }
        let body = match protocol::build_request_body(
            &config.base_url,
            &config.model,
            &plan.context_messages(),
            stream_enabled,
            reasoning_effort,
            role_prompt,
        ) {
            Ok(body) => body,
            Err(code) => {
                self.current_request_id = None;
                self.requests.mark_pre_write_rejected(request_id);
                self.requests
                    .mark_result(request_id, RequestResult::Failed(code));
                self.fail_attempt(attempt_id, code);
                return;
            }
        };
        self.requests.attach_body(request_id, body.clone());
        self.requests.mark_handed(request_id);
        if self
            .transport
            .send(
                request_id.get(),
                attempt_id,
                self.clear_generation,
                &config.endpoint_url,
                &body,
            )
            .is_err()
        {
            self.current_request_id = None;
            self.requests
                .mark_result(request_id, RequestResult::Failed(ErrorCode::Internal));
            self.fail_attempt(attempt_id, ErrorCode::Internal);
        }
    }

    fn complete_attempt(&mut self, attempt_id: u64, content: String) -> RequestResult {
        let Some(current) = self.conversation.clone() else {
            return RequestResult::Failed(ErrorCode::Internal);
        };
        let mut next = current;
        if next.complete_turn(attempt_id, content).is_err() {
            return RequestResult::Failed(ErrorCode::Internal);
        }
        if self.store.save(&next).is_ok() {
            self.conversation = Some(next);
            self.stream = None;
            self.stream_parser = None;
            self.attempt_stream = false;
            RequestResult::Succeeded
        } else {
            // 回复未能落盘：丢弃回复，该轮按存储失败处理。
            self.fail_attempt(attempt_id, ErrorCode::Storage);
            RequestResult::Failed(ErrorCode::Storage)
        }
    }

    fn fail_attempt(&mut self, attempt_id: u64, code: ErrorCode) {
        self.fail_attempt_with_partial(attempt_id, code, None);
    }

    fn fail_attempt_with_partial(
        &mut self,
        attempt_id: u64,
        code: ErrorCode,
        partial: Option<String>,
    ) {
        let partial = if code == ErrorCode::Filtered {
            None
        } else {
            partial.filter(|text| !text.trim().is_empty())
        };
        self.stream = partial.map(|text| StreamProjection {
            attempt_id,
            text,
            state: StreamProjectionState::FailedPartial,
        });
        self.stream_parser = None;
        self.attempt_stream = false;
        let Some(conversation) = self.conversation.as_mut() else {
            return;
        };
        if conversation.fail_turn(attempt_id, code).is_ok() {
            // 失败状态先尽力落盘；写不进去也按失败显示。
            let _ = self.store.save(conversation);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::conversation::Role;
    use crate::chat::protocol::{ReasoningEffort, RolePromptUpdate};
    use crate::chat::requests::SendStage;
    use crate::chat::store::{StoreFaults, CLEAR_MARKER_FILE_NAME};
    use serde_json::Value;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    impl ChatController {
        fn on_result(&mut self, attempt_id: u64, result_json: &str) {
            if let Some(request_id) = self.request_id_for_attempt(attempt_id) {
                self.on_request_result(request_id, result_json);
            }
        }

        fn on_stream_data(&mut self, attempt_id: u64, data: &str) {
            if let Some(request_id) = self.request_id_for_attempt(attempt_id) {
                self.on_request_stream_data(request_id, data);
            }
        }
    }

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("mina-chat-ctrl-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct SendCall {
        request_id: u64,
        attempt_id: u64,
        clear_generation: u64,
        endpoint_url: String,
        request_body: String,
    }

    struct SettingsFake {
        summary: SettingsState,
        summary_calls: usize,
        save_calls: usize,
        save_requests: Vec<String>,
        save_override: Option<Result<SettingsState, SaveSettingsError>>,
    }

    #[derive(Clone)]
    struct SettingsHandle(Arc<Mutex<SettingsFake>>);

    impl SettingsGateway for SettingsHandle {
        fn summary(&mut self) -> SettingsState {
            let mut fake = self.0.lock().unwrap();
            fake.summary_calls += 1;
            fake.summary.clone()
        }

        fn save(&mut self, request_json: &str) -> Result<SettingsState, SaveSettingsError> {
            let mut fake = self.0.lock().unwrap();
            fake.save_calls += 1;
            fake.save_requests.push(request_json.to_string());
            if let Some(response) = fake.save_override.clone() {
                return response;
            }
            let value: Value = serde_json::from_str(request_json).unwrap();
            let base_url = value["baseUrl"].as_str().unwrap().to_string();
            let model = value["model"].as_str().unwrap().to_string();
            let has_key = value.get("apiKey").is_some()
                || matches!(&fake.summary, SettingsState::Ok { has_key: true, .. });
            let role_prompt = match value.get("rolePrompt") {
                None => match &fake.summary {
                    SettingsState::Ok { role_prompt, .. } => role_prompt.clone(),
                    _ => String::new(),
                },
                Some(Value::Null) => String::new(),
                Some(Value::String(text)) => {
                    protocol::normalize_role_prompt(text).expect("Rust request carries valid role")
                }
                Some(other) => panic!("unexpected rolePrompt in request: {other}"),
            };
            let stream_enabled = match value.get("streamEnabled") {
                Some(stream) => stream.as_bool().unwrap(),
                None => match &fake.summary {
                    SettingsState::Ok { stream_enabled, .. } => *stream_enabled,
                    _ => true,
                },
            };
            let target = protocol::is_reasoning_effort_target(&base_url, &model);
            let old_target = matches!(
                &fake.summary,
                SettingsState::Ok {
                    base_url: old_base,
                    model: old_model,
                    ..
                } if protocol::is_reasoning_effort_target(old_base, old_model)
            );
            let preserved = if target && old_target {
                match &fake.summary {
                    SettingsState::Ok {
                        reasoning_effort, ..
                    } => *reasoning_effort,
                    _ => None,
                }
            } else {
                None
            };
            let requested = match value.get("reasoningEffort") {
                None => preserved,
                Some(Value::Null) => None,
                Some(Value::String(text)) if text.is_empty() => None,
                Some(Value::String(text)) => {
                    let effort =
                        ReasoningEffort::parse(text).expect("Rust request carries valid effort");
                    assert!(
                        target,
                        "non-target effort must be rejected before the bridge"
                    );
                    Some(effort)
                }
                Some(other) => panic!("unexpected reasoningEffort in request: {other}"),
            };
            let reasoning_effort = if target { requested } else { None };
            let summary = SettingsState::Ok {
                base_url,
                model,
                has_key,
                role_prompt,
                stream_enabled,
                reasoning_effort,
            };
            fake.summary = summary.clone();
            Ok(summary)
        }
    }

    struct TransportFake {
        sends: Vec<SendCall>,
        fail_jni: bool,
        revoke_calls: Vec<(u64, u64)>,
        revoke_results: Vec<bool>,
    }

    #[derive(Clone)]
    struct TransportHandle(Arc<Mutex<TransportFake>>);

    impl TransportGateway for TransportHandle {
        fn send(
            &mut self,
            request_id: u64,
            attempt_id: u64,
            clear_generation: u64,
            endpoint_url: &str,
            request_body: &str,
        ) -> Result<(), ()> {
            let mut fake = self.0.lock().unwrap();
            if fake.fail_jni {
                return Err(());
            }
            fake.sends.push(SendCall {
                request_id,
                attempt_id,
                clear_generation,
                endpoint_url: endpoint_url.to_string(),
                request_body: request_body.to_string(),
            });
            Ok(())
        }

        fn revoke_writes(&mut self, up_to_generation: u64, timeout_ms: u64) -> bool {
            let mut fake = self.0.lock().unwrap();
            fake.revoke_calls.push((up_to_generation, timeout_ms));
            if fake.revoke_results.is_empty() {
                true
            } else {
                fake.revoke_results.remove(0)
            }
        }
    }

    fn ok_settings(base_url: &str, model: &str) -> SettingsState {
        ok_settings_with_stream(base_url, model, true)
    }

    fn ok_settings_with_stream(base_url: &str, model: &str, stream_enabled: bool) -> SettingsState {
        ok_settings_with_stream_and_effort(base_url, model, stream_enabled, None)
    }

    fn ok_settings_with_effort(
        base_url: &str,
        model: &str,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> SettingsState {
        ok_settings_with_stream_and_effort(base_url, model, true, reasoning_effort)
    }

    fn ok_settings_with_stream_and_effort(
        base_url: &str,
        model: &str,
        stream_enabled: bool,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> SettingsState {
        ok_settings_with_stream_and_effort_and_role(
            base_url,
            model,
            stream_enabled,
            reasoning_effort,
            "",
        )
    }

    fn ok_settings_with_role(base_url: &str, model: &str, role_prompt: &str) -> SettingsState {
        ok_settings_with_stream_and_effort_and_role(base_url, model, true, None, role_prompt)
    }

    fn ok_settings_with_stream_and_effort_and_role(
        base_url: &str,
        model: &str,
        stream_enabled: bool,
        reasoning_effort: Option<ReasoningEffort>,
        role_prompt: &str,
    ) -> SettingsState {
        SettingsState::Ok {
            base_url: base_url.to_string(),
            model: model.to_string(),
            has_key: true,
            role_prompt: role_prompt.to_string(),
            stream_enabled,
            reasoning_effort,
        }
    }

    fn default_settings() -> SettingsState {
        ok_settings("https://api.deepseek.com", "deepseek-flash")
    }

    fn build_controller(
        store_dir: &Path,
        initial: SettingsState,
    ) -> (ChatController, SettingsHandle, TransportHandle) {
        let settings = SettingsHandle(Arc::new(Mutex::new(SettingsFake {
            summary: initial,
            summary_calls: 0,
            save_calls: 0,
            save_requests: Vec::new(),
            save_override: None,
        })));
        let transport = TransportHandle(Arc::new(Mutex::new(TransportFake {
            sends: Vec::new(),
            fail_jni: false,
            revoke_calls: Vec::new(),
            revoke_results: Vec::new(),
        })));
        let controller = ChatController::new(
            Store::new(store_dir.to_path_buf()),
            Box::new(settings.clone()),
            Box::new(transport.clone()),
        );
        (controller, settings, transport)
    }

    struct Harness {
        _dir: TempDir,
        store_dir: PathBuf,
        controller: ChatController,
        settings: SettingsHandle,
        transport: TransportHandle,
    }

    impl Harness {
        fn new(initial: SettingsState) -> Self {
            let dir = TempDir::new();
            let store_dir = dir.0.join("chat");
            let (controller, settings, transport) = build_controller(&store_dir, initial);
            Self {
                _dir: dir,
                store_dir,
                controller,
                settings,
                transport,
            }
        }

        fn load(mut self) -> Self {
            self.controller.load();
            self
        }

        fn reopen(
            &self,
            initial: SettingsState,
        ) -> (ChatController, SettingsHandle, TransportHandle) {
            build_controller(&self.store_dir, initial)
        }

        fn sends(&self) -> Vec<SendCall> {
            self.transport.0.lock().unwrap().sends.clone()
        }

        fn last_send(&self) -> SendCall {
            self.sends().last().cloned().unwrap()
        }

        fn summary_calls(&self) -> usize {
            self.settings.0.lock().unwrap().summary_calls
        }

        fn save_calls(&self) -> usize {
            self.settings.0.lock().unwrap().save_calls
        }

        fn save_requests(&self) -> Vec<String> {
            self.settings.0.lock().unwrap().save_requests.clone()
        }

        fn set_summary(&self, state: SettingsState) {
            self.settings.0.lock().unwrap().summary = state;
        }

        fn set_save_override(&self, response: Option<Result<SettingsState, SaveSettingsError>>) {
            self.settings.0.lock().unwrap().save_override = response;
        }

        fn set_fail_jni(&self, fail: bool) {
            self.transport.0.lock().unwrap().fail_jni = fail;
        }

        fn set_revoke_results(&self, results: Vec<bool>) {
            self.transport.0.lock().unwrap().revoke_results = results;
        }

        fn revoke_calls(&self) -> Vec<(u64, u64)> {
            self.transport.0.lock().unwrap().revoke_calls.clone()
        }

        fn store(&self) -> &Store {
            &self.controller.store
        }

        fn on_disk(&self) -> Option<Conversation> {
            let bytes = fs::read(self.store_dir.join("conversation.v1.json")).ok()?;
            Some(serde_json::from_slice(&bytes).unwrap())
        }

        fn on_disk_bytes(&self) -> Option<Vec<u8>> {
            fs::read(self.store_dir.join("conversation.v1.json")).ok()
        }

        fn sabotage_writes(&self) {
            fs::create_dir_all(self.store_dir.join("conversation.v1.json.tmp")).unwrap();
        }

        fn repair_writes(&self) {
            let _ = fs::remove_dir_all(self.store_dir.join("conversation.v1.json.tmp"));
        }

        fn write_raw(&self, name: &str, bytes: &[u8]) {
            fs::create_dir_all(&self.store_dir).unwrap();
            fs::write(self.store_dir.join(name), bytes).unwrap();
        }
    }

    fn success_result(content: &str) -> String {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": content}}]
        })
        .to_string();
        serde_json::json!({"ok": true, "body": body}).to_string()
    }

    fn error_result(code: &str) -> String {
        serde_json::json!({"ok": false, "error": code}).to_string()
    }

    fn stream_content(content: &str) -> String {
        serde_json::json!({"choices": [{"delta": {"content": content}}]}).to_string()
    }

    fn stream_finish(reason: &str) -> String {
        serde_json::json!({"choices": [{"delta": {}, "finish_reason": reason}]}).to_string()
    }

    fn stream_end_result() -> String {
        r#"{"ok":true}"#.to_string()
    }

    fn body_result(body: &str) -> String {
        serde_json::json!({"ok": true, "body": body}).to_string()
    }

    fn body_messages(body: &str) -> Vec<(String, String)> {
        let value: Value = serde_json::from_str(body).unwrap();
        value["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| {
                (
                    message["role"].as_str().unwrap().to_string(),
                    message["content"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn load_projects_loading_unconfigured_empty_and_unreadable() {
        let mut harness = Harness::new(SettingsState::Missing);
        assert!(harness.controller.snapshot().loading);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Loading);
        let snapshot = harness.controller.load();
        assert!(!snapshot.loading);
        assert_eq!(snapshot.phase(), ChatPhase::Unconfigured);
        assert_eq!(harness.summary_calls(), 1);
        assert!(harness.sends().is_empty());
        assert!(snapshot.messages().is_empty());

        let harness = Harness::new(default_settings()).load();
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Empty);
        assert!(harness.sends().is_empty());

        let harness = Harness::new(SettingsState::Unreadable).load();
        assert_eq!(
            harness.controller.snapshot().phase(),
            ChatPhase::ConfigUnreadable
        );
    }

    #[test]
    fn send_saves_pending_before_transport_and_success_is_saved_first() {
        let mut harness = Harness::new(ok_settings("https://a.example/v1", "m1")).load();
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);

        let outcome = harness.controller.send_message("hello");
        assert_eq!(outcome, SendOutcome::Accepted { attempt_id: 1 });
        assert_eq!(harness.sends().len(), 1);
        let send = harness.last_send();
        assert_eq!(send.attempt_id, 1);
        assert_eq!(send.endpoint_url, "https://a.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m1");
        assert_eq!(value["stream"], true);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hello".to_string())]
        );

        // 先存后发：发送返回时文件已是等待状态。
        let disk = harness.on_disk().unwrap();
        let turn = disk.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Pending);
        assert_eq!(turn.attempt_id, 1);
        assert_eq!(disk.messages.len(), 1);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Waiting);
        assert_eq!(snapshot.pending_attempt(), Some(1));

        // 单请求闸门。
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Rejected(SendRejection::Busy)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::Busy)
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk().unwrap().messages.len(), 1);

        harness.controller.on_result(1, &success_result("world"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].role, Role::Assistant);
        assert_eq!(snapshot.messages()[1].text, "world");
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.turn, None);
        assert_eq!(disk.messages.len(), 2);
        assert_eq!(disk.last_attempt_id, 1);

        // 重复回调被丢弃。
        harness.controller.on_result(1, &success_result("again"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NothingToRetry)
        );
    }

    #[test]
    fn send_pre_save_failure_does_not_send_or_add_message() {
        let mut harness = Harness::new(default_settings()).load();
        harness.sabotage_writes();
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Rejected(SendRejection::NotSaved)
        );
        assert!(harness.sends().is_empty());
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);
        assert!(harness.controller.snapshot().messages().is_empty());
        assert!(harness.on_disk().is_none());

        harness.repair_writes();
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(harness.sends().len(), 1);
    }

    #[test]
    fn failure_then_retry_reuses_user_message_with_new_attempt() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_result(1, &error_result("auth"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failure_message(),
            Some("API Key 无效或没有访问权限")
        );
        assert_eq!(snapshot.messages().len(), 1);
        let disk = harness.on_disk().unwrap();
        let turn = disk.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Auth));
        assert_eq!(turn.attempt_id, 1);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.sends().len(), 2);
        let send = harness.last_send();
        assert_eq!(send.attempt_id, 2);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.last_attempt_id, 2);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);

        // 重试后旧尝试的迟到结果被丢弃。
        harness.controller.on_result(1, &success_result("stale"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);

        harness.controller.on_result(2, &success_result("fresh"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "fresh");
        assert_eq!(harness.on_disk().unwrap().last_attempt_id, 2);
    }

    #[test]
    fn failed_writeback_retry_requires_successful_pending_save() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.sabotage_writes();
        harness.controller.on_result(1, &error_result("server"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("模型服务暂时不可用"));
        // 失败状态写不进去，文件仍是 pending。
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 1);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NotSaved)
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().state,
            TurnState::Pending
        );

        harness.repair_writes();
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.sends().len(), 2);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn reply_save_failure_discards_reply_and_marks_storage() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.sabotage_writes();
        harness.controller.on_result(1, &success_result("reply"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("无法保存到本机"));
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(snapshot.messages()[0].role, Role::User);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);

        harness.repair_writes();
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        harness.controller.on_result(2, &success_result("reply-2"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "reply-2");
    }

    #[test]
    fn restart_pending_becomes_interrupted_without_auto_send() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        assert_eq!(harness.sends().len(), 1);

        let (mut restarted, _settings, transport) = harness.reopen(default_settings());
        let snapshot = restarted.load();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("上次发送未完成"));
        let turn = snapshot.failed_turn().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Interrupted));
        assert_eq!(turn.attempt_id, 1);
        assert_eq!(snapshot.messages().len(), 1);
        assert!(transport.0.lock().unwrap().sends.is_empty());

        let disk = harness.on_disk().unwrap();
        assert_eq!(
            disk.turn.as_ref().unwrap().error,
            Some(ErrorCode::Interrupted)
        );
        assert_eq!(disk.last_attempt_id, 1);

        assert_eq!(restarted.retry(), RetryOutcome::Accepted { attempt_id: 2 });
        assert_eq!(transport.0.lock().unwrap().sends.len(), 1);
        assert_eq!(transport.0.lock().unwrap().sends[0].attempt_id, 2);
    }

    #[test]
    fn last_attempt_id_continues_after_restart_for_new_message() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_result(1, &error_result("rejected"));

        let (mut restarted, _settings, transport) = harness.reopen(default_settings());
        restarted.load();
        assert_eq!(
            restarted.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let snapshot = restarted.snapshot();
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].text, "hi");
        assert_eq!(snapshot.messages()[1].text, "next");
        let send = transport.0.lock().unwrap().sends[0].clone();
        assert_eq!(send.attempt_id, 2);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "next".to_string())]
        );
    }

    #[test]
    fn old_and_duplicate_callbacks_never_overwrite_new_attempts() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_result(1, &error_result("timeout"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness.controller.on_result(1, &success_result("late"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        harness.controller.on_result(2, &success_result("fresh"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages()[1].text, "fresh");

        // 重复回调。
        harness
            .controller
            .on_result(2, &success_result("duplicate"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(harness.controller.snapshot().messages()[1].text, "fresh");

        // 兜底超时：只对当前等待尝试生效；旧尝试迟到结果仍被丢弃。
        harness.controller.send_message("third");
        assert_eq!(
            harness.controller.send_message("blocked"),
            SendOutcome::Rejected(SendRejection::Busy)
        );
        assert!(harness.controller.expire_attempt(3));
        assert!(!harness.controller.expire_attempt(3));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.controller.snapshot().failure_message(),
            Some("等待模型回复超时")
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 4 }
        );
        assert!(!harness.controller.expire_attempt(3));
        harness.controller.on_result(3, &success_result("late-3"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        harness.controller.on_result(4, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn new_message_after_failure_keeps_old_user_but_excludes_it_from_context() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("first");
        harness.controller.on_result(1, &error_result("rejected"));
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Waiting);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].text, "first");
        assert_eq!(snapshot.messages()[1].text, "second");
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![("user".to_string(), "second".to_string())]
        );
        // 旧失败尝试的迟到结果不能覆盖新消息的等待状态。
        harness.controller.on_result(1, &success_result("late-old"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);

        harness.controller.on_result(2, &success_result("answer"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 3);
        assert_eq!(snapshot.messages()[1].role, Role::User);
        assert_eq!(snapshot.messages()[2].role, Role::Assistant);

        assert_eq!(
            harness.controller.send_message("third"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![
                ("user".to_string(), "second".to_string()),
                ("assistant".to_string(), "answer".to_string()),
                ("user".to_string(), "third".to_string()),
            ]
        );
        let disk = harness.on_disk().unwrap();
        disk.validate().unwrap();
    }

    #[test]
    fn config_changes_keep_history_and_do_not_send() {
        let mut harness = Harness::new(ok_settings("https://a.example/v1", "m1")).load();
        harness.controller.send_message("q1");
        harness.controller.on_result(1, &success_result("a1"));
        assert_eq!(harness.sends().len(), 1);
        let bytes_before_save = harness.on_disk_bytes().unwrap();

        let outcome = harness
            .controller
            .save_settings("https://b.example/v1", "m2", "new-key");
        assert_eq!(
            outcome,
            SaveSettingsOutcome::Saved(ok_settings("https://b.example/v1", "m2"))
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_save);
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["baseUrl"], "https://b.example/v1");
        assert_eq!(request["model"], "m2");
        assert_eq!(request["apiKey"], "new-key");
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);

        // 新配置发送：本机历史连续，新请求只带新模型与新地址。
        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://b.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m2");
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string()),
            ]
        );
        assert!(!send.request_body.contains("new-key"));
        harness.controller.on_result(2, &success_result("a2"));

        // 同源改路径与模型：留空密钥，请求里省略 apiKey。
        let outcome = harness
            .controller
            .save_settings("https://b.example/v2", "m3", "");
        assert!(matches!(outcome, SaveSettingsOutcome::Saved(_)));
        assert_eq!(harness.sends().len(), 2);
        let request: Value = serde_json::from_str(&harness.save_requests()[1]).unwrap();
        assert!(request.get("apiKey").is_none());
        assert_eq!(request["baseUrl"], "https://b.example/v2");
        assert_eq!(
            harness.controller.snapshot().settings,
            ok_settings("https://b.example/v2", "m3")
        );

        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://b.example/v2/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m3");
        assert_eq!(value["messages"].as_array().unwrap().len(), 5);
        harness.controller.on_result(3, &success_result("a3"));

        // 换源留空密钥：拒绝，不调用 Kotlin，不发送。
        let saves_before = harness.save_calls();
        assert_eq!(
            harness
                .controller
                .save_settings("https://c.example/v1", "m4", ""),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(harness.save_calls(), saves_before);
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(
            harness.controller.snapshot().settings,
            ok_settings("https://b.example/v2", "m3")
        );

        // 换源并填写新密钥：覆盖旧密钥，历史继续保留。
        assert!(matches!(
            harness
                .controller
                .save_settings("https://c.example/v1", "m4", "key-c"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.sends().len(), 3);
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["apiKey"], "key-c");
        assert_eq!(harness.controller.snapshot().messages().len(), 6);

        // 切回旧服务商并重填密钥：历史仍连续，旧密钥不参与新请求。
        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example/v1", "m1", "key-a2"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(
            harness.controller.send_message("q4"),
            SendOutcome::Accepted { attempt_id: 4 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://a.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m1");
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string()),
                ("assistant".to_string(), "a2".to_string()),
                ("user".to_string(), "q3".to_string()),
                ("assistant".to_string(), "a3".to_string()),
                ("user".to_string(), "q4".to_string()),
            ]
        );
        assert!(!send.request_body.contains("key-a2"));
        assert!(!send.request_body.contains("key-c"));
        assert_eq!(harness.controller.snapshot().messages().len(), 7);
    }

    #[test]
    fn settings_save_works_when_conversation_is_unavailable_and_never_touches_it() {
        let mut harness = Harness::new(SettingsState::Missing);
        let high_version =
            br#"{"version":2,"last_attempt_id":5,"messages":[],"future":true}"#.to_vec();
        harness.write_raw("conversation.v1.json", &high_version);
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.phase(), ChatPhase::Unavailable);
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::Unavailable)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::Unavailable)
        );

        let outcome = harness
            .controller
            .save_settings("https://a.example", "m", "k");
        assert!(matches!(outcome, SaveSettingsOutcome::Saved(_)));
        assert_eq!(harness.sends().len(), 0);
        assert_eq!(
            fs::read(harness.store_dir.join("conversation.v1.json")).unwrap(),
            high_version
        );
        assert_eq!(
            harness.controller.snapshot().phase(),
            ChatPhase::Unavailable
        );
        assert!(harness.controller.snapshot().settings_enabled());
    }

    #[test]
    fn config_failure_rereads_settings_and_retry_uses_current_config() {
        let mut harness = Harness::new(ok_settings("https://a.example/v1", "m1")).load();
        harness.controller.send_message("hi");
        assert_eq!(harness.summary_calls(), 1);

        // 模拟 Kotlin 侧已保存配置变化。
        harness.set_summary(ok_settings("https://b.example/v1", "m2"));
        harness.controller.on_result(1, &error_result("config"));
        assert_eq!(harness.summary_calls(), 2);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failure_message(),
            Some("模型配置已变化，请重新设置")
        );
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().error,
            Some(ErrorCode::Config)
        );

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://b.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m2");
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );

        // 重试失败且配置随后缺失：历史保留，不能重试；重新配置后可用当前配置重试。
        harness.set_summary(SettingsState::Missing);
        harness.controller.on_result(2, &error_result("config"));
        assert_eq!(harness.summary_calls(), 3);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Unconfigured);
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NotConfigured)
        );
        assert_eq!(harness.sends().len(), 2);

        assert!(matches!(
            harness
                .controller
                .save_settings("https://c.example/v1", "m3", "k3"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://c.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m3");
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        harness.controller.on_result(3, &success_result("done"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "done");
    }

    #[test]
    fn unreadable_config_keeps_history_and_reconfigured_retry_works() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_result(1, &error_result("auth"));

        let (mut restarted, settings, transport) = harness.reopen(SettingsState::Unreadable);
        let snapshot = restarted.load();
        assert_eq!(snapshot.phase(), ChatPhase::ConfigUnreadable);
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            restarted.send_message("more"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert_eq!(
            restarted.retry(),
            RetryOutcome::Rejected(RetryRejection::NotConfigured)
        );
        assert!(transport.0.lock().unwrap().sends.is_empty());

        assert!(matches!(
            restarted.save_settings("https://new.example/v1", "m-new", "k-new"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(restarted.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(restarted.snapshot().messages().len(), 1);
        assert_eq!(restarted.retry(), RetryOutcome::Accepted { attempt_id: 2 });
        let send = transport.0.lock().unwrap().sends[0].clone();
        assert_eq!(send.endpoint_url, "https://new.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m-new");
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        let settings_before = settings.0.lock().unwrap().save_calls;
        assert_eq!(settings_before, 1);
        restarted.on_result(2, &success_result("ok"));
        assert_eq!(restarted.snapshot().messages().len(), 2);
    }

    #[test]
    fn not_configured_result_refreshes_summary_and_keeps_history() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.set_summary(SettingsState::Missing);
        harness
            .controller
            .on_result(1, &error_result("not_configured"));
        assert_eq!(harness.summary_calls(), 2);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Unconfigured);
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().error,
            Some(ErrorCode::NotConfigured)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NotConfigured)
        );
        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example", "m", "k"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
    }

    #[test]
    fn settings_validation_and_bridge_errors_are_mapped() {
        let mut harness = Harness::new(SettingsState::Missing).load();
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example", "m", ""),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(harness.save_calls(), 0);
        assert_eq!(
            harness
                .controller
                .save_settings("http://a.example", "m", "k"),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example", "  ", "k"),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(harness.save_calls(), 0);

        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example/v1/", " m ", " k "),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.save_calls(), 1);
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["baseUrl"], "https://a.example/v1");
        assert_eq!(request["model"], "m");
        assert_eq!(request["apiKey"], "k");
        assert_eq!(
            harness.controller.snapshot().settings,
            ok_settings("https://a.example/v1", "m")
        );

        // 同源路径变化保留旧密钥。
        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example/v2", "m", ""),
            SaveSettingsOutcome::Saved(_)
        ));
        let request: Value = serde_json::from_str(&harness.save_requests()[1]).unwrap();
        assert!(request.get("apiKey").is_none());
        assert_eq!(
            harness.controller.snapshot().settings,
            ok_settings("https://a.example/v2", "m")
        );

        // Kotlin 返回的错误映射到固定结果，且不改变摘要。
        let before = harness.controller.snapshot().settings;
        for (error, expected) in [
            (SaveSettingsError::Storage, SaveSettingsOutcome::Storage),
            (SaveSettingsError::Invalid, SaveSettingsOutcome::Invalid),
            (
                SaveSettingsError::KeyRequired,
                SaveSettingsOutcome::KeyRequired,
            ),
            (
                SaveSettingsError::RoleTooLong,
                SaveSettingsOutcome::RoleTooLong,
            ),
            (
                SaveSettingsError::RoleInvalid,
                SaveSettingsOutcome::RoleInvalid,
            ),
        ] {
            harness.set_save_override(Some(Err(error)));
            assert_eq!(
                harness
                    .controller
                    .save_settings("https://b.example", "m2", "k2"),
                expected
            );
            assert_eq!(harness.controller.snapshot().settings, before);
        }
        harness.set_save_override(None);
        assert!(matches!(
            harness
                .controller
                .save_settings("https://b.example", "m2", "k2"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert!(harness.sends().is_empty());
    }

    #[test]
    fn jni_transport_failure_marks_internal() {
        let mut harness = Harness::new(default_settings()).load();
        harness.set_fail_jni(true);
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("应用内部错误，请重试"));
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().error,
            Some(ErrorCode::Internal)
        );
        assert!(harness.sends().is_empty());

        harness.set_fail_jni(false);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.sends().len(), 1);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn malformed_and_error_results_map_to_fixed_codes() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");

        harness.controller.on_result(1, "not json");
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Internal)
        );

        let cases = [
            (
                serde_json::json!({"ok": true, "body": "not json"}).to_string(),
                ErrorCode::InvalidResponse,
            ),
            (
                serde_json::json!({"ok": true, "body": r#"{"choices":[{"message":{"content":"   "}}]}"#})
                    .to_string(),
                ErrorCode::InvalidResponse,
            ),
            (error_result("too_large"), ErrorCode::TooLarge),
            (error_result("weird"), ErrorCode::Internal),
            (error_result("rate_limited"), ErrorCode::RateLimited),
            (error_result("redirect"), ErrorCode::Redirect),
        ];
        let mut attempt = 1;
        for (result, expected) in cases {
            assert_eq!(
                harness.controller.retry(),
                RetryOutcome::Accepted {
                    attempt_id: attempt + 1
                }
            );
            attempt += 1;
            harness.controller.on_result(attempt, &result);
            assert_eq!(
                harness.controller.snapshot().failed_turn().unwrap().error,
                Some(expected),
                "{result}"
            );
        }
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted {
                attempt_id: attempt + 1
            }
        );
        harness
            .controller
            .on_result(attempt + 1, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn input_rejections_do_not_save_or_send() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(
            harness.controller.send_message(" \t\n "),
            SendOutcome::Rejected(SendRejection::Empty)
        );
        assert_eq!(
            harness.controller.send_message(&"a".repeat(2001)),
            SendOutcome::Rejected(SendRejection::TooLong)
        );
        assert!(harness.sends().is_empty());
        assert!(harness.on_disk().is_none());
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);

        assert_eq!(
            harness.controller.send_message("  keep  "),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(harness.on_disk().unwrap().messages[0].text, "  keep  ");
        assert_eq!(
            body_messages(&harness.last_send().request_body)[0].1,
            "  keep  "
        );
    }

    #[test]
    fn send_without_usable_config_is_rejected_before_saving() {
        let mut missing = Harness::new(SettingsState::Missing).load();
        assert_eq!(
            missing.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert!(missing.sends().is_empty());
        assert!(missing.on_disk().is_none());

        let mut unreadable = Harness::new(SettingsState::Unreadable).load();
        assert_eq!(
            unreadable.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert!(unreadable.sends().is_empty());

        let mut keyless = Harness::new(SettingsState::Ok {
            base_url: "https://a.example".to_string(),
            model: "m".to_string(),
            has_key: false,
            role_prompt: String::new(),
            stream_enabled: true,
            reasoning_effort: None,
        })
        .load();
        assert_eq!(
            keyless.controller.snapshot().phase(),
            ChatPhase::Unconfigured
        );
        assert_eq!(
            keyless.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );

        // 摘要标为 ok 但基础地址不可用：按 config 拒绝，并重新读取摘要。
        let mut invalid = Harness::new(SettingsState::Ok {
            base_url: "http://bad.example".to_string(),
            model: "m".to_string(),
            has_key: true,
            role_prompt: String::new(),
            stream_enabled: true,
            reasoning_effort: None,
        })
        .load();
        let calls = invalid.summary_calls();
        assert_eq!(
            invalid.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::Config)
        );
        assert_eq!(invalid.summary_calls(), calls + 1);
        assert!(invalid.sends().is_empty());
        assert!(invalid.on_disk().is_none());
    }

    #[test]
    fn request_body_too_large_fails_after_saving_message() {
        // 用大量极短完整轮次撑大 JSON 开销：正文合计仍在上限内，但请求体超过 64 KiB。
        let mut conversation = Conversation::new();
        for _ in 0..2000 {
            conversation.begin_new_turn("a").unwrap();
            let attempt_id = conversation.last_attempt_id;
            conversation
                .complete_turn(attempt_id, "b".to_string())
                .unwrap();
        }
        conversation.validate().unwrap();
        let mut harness = Harness::new(default_settings());
        let (controller, settings, transport) =
            build_controller(&harness.store_dir, default_settings());
        harness.controller = controller;
        harness.settings = settings;
        harness.transport = transport;
        Store::new(harness.store_dir.clone())
            .save(&conversation)
            .unwrap();
        harness.controller.load();

        let outcome = harness.controller.send_message("now");
        assert_eq!(outcome, SendOutcome::Accepted { attempt_id: 2001 });
        assert!(harness.sends().is_empty());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("请求或回复过大"));
        assert_eq!(snapshot.messages().len(), 4001);
        let disk = harness.on_disk().unwrap();
        let turn = disk.turn.as_ref().unwrap();
        assert_eq!(turn.error, Some(ErrorCode::TooLarge));
        assert_eq!(turn.attempt_id, 2001);
    }

    #[test]
    fn phase_projection_matches_design_states() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);
        assert!(harness.controller.snapshot().settings_enabled());
        harness.controller.send_message("hi");
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert!(!harness.controller.snapshot().settings_enabled());
        harness.controller.on_result(1, &error_result("network"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert!(harness.controller.snapshot().settings_enabled());
        assert_eq!(
            harness.controller.snapshot().failure_message(),
            Some("网络不可用或无法安全连接模型服务")
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn corrupted_conversation_is_reported_and_usable() {
        let mut harness = Harness::new(default_settings());
        harness.write_raw("conversation.v1.json", b"broken");
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.phase(), ChatPhase::Empty);
        assert!(snapshot.corrupted());
        assert!(snapshot.messages().is_empty());
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(harness.sends().len(), 1);
        assert!(harness.controller.snapshot().corrupted());
    }

    #[test]
    fn settings_save_is_rejected_while_request_pending() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        let sends_before = harness.sends().len();
        let saves_before = harness.save_calls();
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example", "m", "k"),
            SaveSettingsOutcome::Busy
        );
        assert_eq!(
            harness.controller.save_settings_with_stream(
                "https://a.example",
                "m",
                "k",
                Some(false)
            ),
            SaveSettingsOutcome::Busy
        );
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                RolePromptUpdate::explicit("角色"),
            ),
            SaveSettingsOutcome::Busy
        );
        assert_eq!(harness.save_calls(), saves_before);
        assert_eq!(harness.controller.snapshot().settings, default_settings());
        assert_eq!(harness.sends().len(), sends_before);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().pending_attempt(), Some(1));
        harness.controller.on_result(1, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);

        // 请求结束后设置保存恢复可用。
        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example", "m", "k"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.save_calls(), saves_before + 1);
    }

    #[test]
    fn streaming_lifecycle_is_in_memory_until_saved_and_ignores_stale_events() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], true);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert!(harness.controller.pending_stream_enabled());

        let disk_pending = harness.on_disk_bytes().unwrap();
        harness.controller.on_stream_data(
            1,
            r#"{"choices":[{"delta":{"role":"assistant","content":""}}]}"#,
        );
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().stream(), None);

        harness.controller.on_stream_data(1, &stream_content("Hel"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Streaming);
        assert_eq!(
            snapshot.stream(),
            Some(&StreamProjection {
                attempt_id: 1,
                text: "Hel".to_string(),
                state: StreamProjectionState::Streaming,
            })
        );
        assert_eq!(snapshot.pending_attempt(), Some(1));
        assert!(!snapshot.settings_enabled());
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), disk_pending);
        assert_eq!(harness.sends().len(), 1);

        // 其他尝试编号的数据被丢弃；投影只存在内存中。
        harness
            .controller
            .on_stream_data(99, &stream_content("bad"));
        assert_eq!(harness.controller.snapshot().stream().unwrap().text, "Hel");
        harness.controller.on_stream_data(1, &stream_content("lo"));
        assert_eq!(
            harness.controller.snapshot().stream().unwrap().text,
            "Hello"
        );
        assert_eq!(harness.on_disk_bytes().unwrap(), disk_pending);

        harness.controller.on_stream_data(1, &stream_finish("stop"));
        harness.controller.on_stream_data(1, "[DONE]");
        harness.controller.on_result(1, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.stream(), None);
        assert!(!harness.controller.pending_stream_enabled());
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].role, Role::Assistant);
        assert_eq!(snapshot.messages()[1].text, "Hello");
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.turn, None);
        assert_eq!(disk.messages.len(), 2);
        assert_eq!(disk.last_attempt_id, 1);

        // 重复终态与迟到数据都不会覆盖已保存消息。
        harness
            .controller
            .on_stream_data(1, &stream_content("late"));
        harness.controller.on_result(1, &stream_end_result());
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(harness.controller.snapshot().messages()[1].text, "Hello");

        // 后续请求只使用已保存消息。
        assert_eq!(
            harness.controller.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![
                ("user".to_string(), "hello".to_string()),
                ("assistant".to_string(), "Hello".to_string()),
                ("user".to_string(), "next".to_string()),
            ]
        );
    }

    #[test]
    fn truncated_stream_keeps_partial_in_memory_and_new_message_clears_it() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_stream_data(1, &stream_content("cut"));
        harness
            .controller
            .on_stream_data(1, &stream_finish("length"));
        harness.controller.on_stream_data(1, "[DONE]");
        harness.controller.on_result(1, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Truncated)
        );
        assert_eq!(
            snapshot.failure_message(),
            Some("回复达到长度上限，未保存，请重试")
        );
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            snapshot.stream(),
            Some(&StreamProjection {
                attempt_id: 1,
                text: "cut".to_string(),
                state: StreamProjectionState::FailedPartial,
            })
        );
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(
            disk.turn.as_ref().unwrap().error,
            Some(ErrorCode::Truncated)
        );
        assert!(!String::from_utf8(harness.on_disk_bytes().unwrap())
            .unwrap()
            .contains("cut"));

        // 进程重启后残文消失，失败轮次与已保存的用户消息保留。
        let (mut reopened, _settings, transport) = harness.reopen(default_settings());
        let reopened_snapshot = reopened.load();
        assert_eq!(reopened_snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            reopened_snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Truncated)
        );
        assert_eq!(reopened_snapshot.stream(), None);
        assert_eq!(reopened_snapshot.messages().len(), 1);
        assert!(transport.0.lock().unwrap().sends.is_empty());

        // 新消息清空残文；失败轮次不进入上下文。
        assert_eq!(
            harness.controller.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Waiting);
        assert_eq!(snapshot.stream(), None);
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![("user".to_string(), "next".to_string())]
        );
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].text, "hi");
        assert_eq!(snapshot.messages()[1].text, "next");
        harness
            .controller
            .on_stream_data(1, &stream_content("stale"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().stream(), None);
    }

    #[test]
    fn filtered_stream_hides_partial_and_never_saves_content() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness
            .controller
            .on_stream_data(1, &stream_content("hidden"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Streaming);
        harness.controller.on_stream_data(
            1,
            &serde_json::json!({"choices": [{"delta": {"refusal": "blocked"}}]}).to_string(),
        );
        assert_eq!(harness.controller.snapshot().stream(), None);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        harness.controller.on_stream_data(1, &stream_finish("stop"));
        harness.controller.on_stream_data(1, "[DONE]");
        harness.controller.on_result(1, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Filtered)
        );
        assert_eq!(
            snapshot.failure_message(),
            Some("回复被内容过滤拦截，未保存")
        );
        assert_eq!(snapshot.stream(), None);
        assert_eq!(snapshot.messages().len(), 1);
        assert!(!String::from_utf8(harness.on_disk_bytes().unwrap())
            .unwrap()
            .contains("hidden"));

        // 200 JSON 的 content_filter 同样不展示残文。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let body = r#"{"choices":[{"message":{"content":"hidden-json"},"finish_reason":"content_filter"}]}"#;
        harness.controller.on_result(2, &body_result(body));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Filtered)
        );
        assert_eq!(snapshot.stream(), None);
        assert_eq!(snapshot.messages().len(), 1);
        assert!(!String::from_utf8(harness.on_disk_bytes().unwrap())
            .unwrap()
            .contains("hidden-json"));
    }

    #[test]
    fn stream_error_beats_done_and_keeps_partial() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness
            .controller
            .on_stream_data(1, &stream_content("kept"));
        harness
            .controller
            .on_stream_data(1, r#"{"error":{"message":"secret provider detail"}}"#);
        harness.controller.on_stream_data(1, "[DONE]");
        harness.controller.on_result(1, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Server)
        );
        assert_eq!(snapshot.failure_message(), Some("模型服务暂时不可用"));
        assert_eq!(
            snapshot.stream(),
            Some(&StreamProjection {
                attempt_id: 1,
                text: "kept".to_string(),
                state: StreamProjectionState::FailedPartial,
            })
        );
        assert_eq!(snapshot.messages().len(), 1);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains("secret provider detail"));
        assert!(!disk.contains("kept"));
        // 不自动重试或补发请求。
        assert_eq!(harness.sends().len(), 1);

        // 已发生的流内错误优先于后续到达的传输错误终态。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness
            .controller
            .on_stream_data(2, &stream_content("kept-again"));
        harness
            .controller
            .on_stream_data(2, r#"{"error":{"message":"secret again"}}"#);
        harness.controller.on_result(2, &error_result("network"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Server)
        );
        assert_eq!(
            snapshot.stream().map(|projection| projection.text.as_str()),
            Some("kept-again")
        );
        assert_eq!(harness.sends().len(), 2);
    }

    #[test]
    fn stream_protocol_violation_and_missing_termination_keep_partial_with_failure_code() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness
            .controller
            .on_stream_data(1, &stream_content("kept"));
        harness.controller.on_stream_data(1, &stream_finish("stop"));
        harness
            .controller
            .on_stream_data(1, &stream_content("late"));
        harness.controller.on_stream_data(1, "[DONE]");
        harness.controller.on_result(1, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::InvalidResponse)
        );
        assert_eq!(
            snapshot.stream().map(|projection| projection.text.as_str()),
            Some("kept")
        );
        assert_eq!(snapshot.messages().len(), 1);

        // 干净 EOF 前既无 [DONE] 也无 finish_reason → network，残文保留。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness
            .controller
            .on_stream_data(2, &stream_content("partial"));
        harness.controller.on_result(2, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Network)
        );
        assert_eq!(
            snapshot.stream(),
            Some(&StreamProjection {
                attempt_id: 2,
                text: "partial".to_string(),
                state: StreamProjectionState::FailedPartial,
            })
        );

        // 传输终态错误在已有残文时保留残文并采用传输错误码。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 3 }
        );
        harness
            .controller
            .on_stream_data(3, &stream_content("part"));
        harness.controller.on_result(3, &error_result("timeout"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Timeout)
        );
        assert_eq!(
            snapshot.stream().map(|projection| projection.text.as_str()),
            Some("part")
        );
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(harness.sends().len(), 3);
    }

    #[test]
    fn streaming_save_failure_clears_projection_and_marks_storage() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness
            .controller
            .on_stream_data(1, &stream_content("answer"));
        harness.controller.on_stream_data(1, &stream_finish("stop"));
        harness.controller.on_stream_data(1, "[DONE]");
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Streaming);
        harness.sabotage_writes();
        harness.controller.on_result(1, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Storage)
        );
        assert_eq!(snapshot.failure_message(), Some("无法保存到本机"));
        assert_eq!(snapshot.stream(), None);
        assert_eq!(snapshot.messages().len(), 1);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);

        harness.repair_writes();
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness.controller.on_result(2, &success_result("saved"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages()[1].text, "saved");
    }

    #[test]
    fn retry_after_stream_failure_clears_projection_and_uses_current_stream_setting() {
        let mut harness =
            Harness::new(ok_settings_with_stream("https://a.example/v1", "m1", true)).load();
        harness.controller.send_message("hi");
        harness.controller.on_stream_data(1, &stream_content("cut"));
        harness
            .controller
            .on_stream_data(1, &stream_finish("length"));
        harness.controller.on_stream_data(1, "[DONE]");
        harness.controller.on_result(1, &stream_end_result());
        assert_eq!(
            harness.controller.snapshot().stream(),
            Some(&StreamProjection {
                attempt_id: 1,
                text: "cut".to_string(),
                state: StreamProjectionState::FailedPartial,
            })
        );
        let disk_before = harness.on_disk_bytes().unwrap();

        // 设置保存成功：不清残文、不请求、不改对话文件；显式关闭流式。
        assert_eq!(
            harness.controller.save_settings_with_stream(
                "https://a.example/v2",
                "m2",
                "",
                Some(false)
            ),
            SaveSettingsOutcome::Saved(ok_settings_with_stream(
                "https://a.example/v2",
                "m2",
                false
            ))
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), disk_before);
        assert_eq!(
            harness
                .controller
                .snapshot()
                .stream()
                .map(|p| p.text.as_str()),
            Some("cut")
        );
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["streamEnabled"], false);
        assert!(request.get("apiKey").is_none());

        // 旧保存入口省略 streamEnabled 时保留当前开关。
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example/v3", "m3", ""),
            SaveSettingsOutcome::Saved(ok_settings_with_stream(
                "https://a.example/v3",
                "m3",
                false
            ))
        );
        let request: Value = serde_json::from_str(&harness.save_requests()[1]).unwrap();
        assert!(request.get("streamEnabled").is_none());
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), disk_before);
        assert_eq!(
            harness
                .controller
                .snapshot()
                .stream()
                .map(|p| p.text.as_str()),
            Some("cut")
        );

        // 重试：清投影、复用用户消息、使用当前配置与关闭流式，尝试编号递增。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Waiting);
        assert_eq!(snapshot.stream(), None);
        assert!(!harness.controller.pending_stream_enabled());
        assert!(!snapshot.settings_enabled());
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://a.example/v3/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["model"], "m3");
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        assert_eq!(harness.sends().len(), 2);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);

        // 旧尝试/当前非流式尝试的流式事件与旧终态都被丢弃。
        harness
            .controller
            .on_stream_data(1, &stream_content("stale"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().stream(), None);
        harness.controller.on_result(1, &stream_end_result());
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        harness
            .controller
            .on_stream_data(2, &stream_content("ignored"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().stream(), None);

        harness.controller.on_result(2, &success_result("fresh"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "fresh");
        assert_eq!(snapshot.stream(), None);
        assert_eq!(harness.on_disk().unwrap().last_attempt_id, 2);
        assert!(!String::from_utf8(harness.on_disk_bytes().unwrap())
            .unwrap()
            .contains("cut"));
    }

    #[test]
    fn json_200_with_stream_enabled_skips_streaming_and_uses_common_classification() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["stream"], true);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);

        let length_body = r#"{"choices":[{"message":{"content":"cut"},"finish_reason":"length"}]}"#;
        harness.controller.on_result(1, &body_result(length_body));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Truncated)
        );
        assert_eq!(
            snapshot.stream(),
            Some(&StreamProjection {
                attempt_id: 1,
                text: "cut".to_string(),
                state: StreamProjectionState::FailedPartial,
            })
        );
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(harness.sends().len(), 1);
        assert!(!String::from_utf8(harness.on_disk_bytes().unwrap())
            .unwrap()
            .contains("cut"));

        // 顶层 error 不展示其响应内容。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let error_body = r#"{"error":{"message":"secret"},"choices":[{"message":{"content":"hidden"},"finish_reason":"stop"}]}"#;
        harness.controller.on_result(2, &body_result(error_body));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Server)
        );
        assert_eq!(snapshot.stream(), None);
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(harness.sends().len(), 2);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains("hidden"));
        assert!(!disk.contains("secret"));
    }

    #[test]
    fn non_stream_requests_ignore_stream_data_and_reject_sse_paths() {
        let mut harness =
            Harness::new(ok_settings_with_stream("https://a.example/v1", "m1", false)).load();
        harness.controller.send_message("hi");
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert!(!harness.controller.pending_stream_enabled());
        let disk_pending = harness.on_disk_bytes().unwrap();
        harness
            .controller
            .on_stream_data(1, &stream_content("ignored"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().stream(), None);
        assert_eq!(harness.on_disk_bytes().unwrap(), disk_pending);

        harness.controller.on_result(1, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::InvalidResponse)
        );
        assert_eq!(snapshot.stream(), None);
        assert_eq!(snapshot.messages().len(), 1);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["stream"], false);
        let raw_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n";
        harness.controller.on_result(2, &body_result(raw_sse));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::InvalidResponse)
        );
        assert_eq!(snapshot.stream(), None);
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(harness.sends().len(), 2);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 3 }
        );
        harness.controller.on_result(3, &success_result("plain"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "plain");
        assert_eq!(snapshot.stream(), None);
        assert_eq!(harness.sends().len(), 3);

        assert_eq!(
            harness.controller.send_message("next"),
            SendOutcome::Accepted { attempt_id: 4 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["stream"], false);
    }

    #[test]
    fn stream_timeout_keeps_partial_and_filtered_timeout_hides_it() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness
            .controller
            .on_stream_data(1, &stream_content("slow"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Streaming);
        assert!(harness.controller.expire_attempt(1));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Timeout)
        );
        assert_eq!(snapshot.failure_message(), Some("等待模型回复超时"));
        assert_eq!(
            snapshot.stream(),
            Some(&StreamProjection {
                attempt_id: 1,
                text: "slow".to_string(),
                state: StreamProjectionState::FailedPartial,
            })
        );
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().error,
            Some(ErrorCode::Timeout)
        );

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness
            .controller
            .on_stream_data(2, &stream_content("hidden"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Streaming);
        harness.controller.on_stream_data(
            2,
            &serde_json::json!({"choices": [{"delta": {"refusal": "blocked"}}]}).to_string(),
        );
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().stream(), None);
        assert!(harness.controller.expire_attempt(2));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Filtered)
        );
        assert_eq!(
            snapshot.failure_message(),
            Some("回复被内容过滤拦截，未保存")
        );
        assert_eq!(snapshot.stream(), None);
        assert_eq!(snapshot.messages().len(), 1);
        assert!(!String::from_utf8(harness.on_disk_bytes().unwrap())
            .unwrap()
            .contains("hidden"));
    }

    #[test]
    fn restart_during_streaming_drops_projection_and_keeps_interrupted_turn() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness
            .controller
            .on_stream_data(1, &stream_content("draft"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Streaming);
        assert_eq!(
            harness.controller.snapshot().stream().unwrap().text,
            "draft"
        );

        let (mut restarted, _settings, transport) = harness.reopen(default_settings());
        let snapshot = restarted.load();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("上次发送未完成"));
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Interrupted)
        );
        assert_eq!(snapshot.stream(), None);
        assert_eq!(snapshot.messages().len(), 1);
        assert!(transport.0.lock().unwrap().sends.is_empty());
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().error,
            Some(ErrorCode::Interrupted)
        );

        assert_eq!(restarted.retry(), RetryOutcome::Accepted { attempt_id: 2 });
        assert_eq!(restarted.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(restarted.snapshot().stream(), None);
        assert_eq!(transport.0.lock().unwrap().sends.len(), 1);
        restarted.on_result(2, &success_result("ok"));
        assert_eq!(restarted.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn target_reasoning_effort_request_matrix_and_non_target_omits() {
        // stream:true/false × 目标配置低/高/最高档：顶层 reasoning_effort 正确且 stream 保持。
        for (effort, wire) in [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ] {
            for stream in [false, true] {
                let mut harness = Harness::new(ok_settings_with_stream_and_effort(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    stream,
                    Some(effort),
                ))
                .load();
                assert_eq!(
                    harness.controller.snapshot().settings.reasoning_effort(),
                    Some(effort)
                );
                assert_eq!(
                    harness.controller.snapshot().settings.stream_enabled(),
                    stream
                );
                assert_eq!(
                    harness.controller.send_message("hi"),
                    SendOutcome::Accepted { attempt_id: 1 }
                );
                let send = harness.last_send();
                let value: Value = serde_json::from_str(&send.request_body).unwrap();
                assert_eq!(value["reasoning_effort"], wire);
                assert_eq!(value["stream"], stream);
                let object = value.as_object().unwrap();
                assert_eq!(object.len(), 4);
                for forbidden in [
                    "system",
                    "thinking",
                    "temperature",
                    "top_p",
                    "reasoning_content",
                    "stream_options",
                    "tools",
                ] {
                    assert!(
                        !object.contains_key(forbidden),
                        "unexpected field {forbidden}"
                    );
                }
                harness.controller.on_result(1, &success_result("ok"));
                assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
            }
        }

        // 非规范化目标在请求前按现有规则规范化，档位保持生效。
        let mut normalized = Harness::new(ok_settings_with_effort(
            "https://API.DeepSeek.COM:443/",
            "  deepseek-flash  ",
            Some(ReasoningEffort::Max),
        ))
        .load();
        assert_eq!(
            normalized.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = normalized.last_send();
        assert_eq!(
            send.endpoint_url,
            "https://api.deepseek.com/chat/completions"
        );
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "deepseek-flash");
        assert_eq!(value["reasoning_effort"], "max");
        assert_eq!(value["stream"], true);

        // 目标配置默认档位：省略 reasoning_effort，stream 保持。
        for stream in [false, true] {
            let mut default = Harness::new(ok_settings_with_stream_and_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                stream,
                None,
            ))
            .load();
            default.controller.send_message("hi");
            let value: Value = serde_json::from_str(&default.last_send().request_body).unwrap();
            assert_eq!(value.as_object().unwrap().len(), 3);
            assert!(!value.as_object().unwrap().contains_key("reasoning_effort"));
            assert!(!value.as_object().unwrap().contains_key("system"));
            assert_eq!(value["stream"], stream);
        }

        // 非目标配置（含旧名/其他主机/路径）即使摘要带档位也不发送。
        for (base, model) in [
            ("https://api.deepseek.com/v1", "deepseek-flash"),
            ("https://api.deepseek.com", "deepseek-v4-flash"),
            ("https://api.deepseek.com", "deepseek-v4-pro"),
            ("https://proxy.example/v1", "deepseek-flash"),
        ] {
            for stream in [false, true] {
                let mut harness = Harness::new(ok_settings_with_stream_and_effort(
                    base,
                    model,
                    stream,
                    Some(ReasoningEffort::Max),
                ))
                .load();
                assert_eq!(
                    harness.controller.snapshot().settings.reasoning_effort(),
                    None
                );
                assert_eq!(
                    harness.controller.send_message("hi"),
                    SendOutcome::Accepted { attempt_id: 1 }
                );
                let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
                let object = value.as_object().unwrap();
                assert_eq!(object.len(), 3, "{base} / {model}");
                assert!(!object.contains_key("reasoning_effort"), "{base} / {model}");
                assert!(!object.contains_key("system"));
                assert_eq!(value["stream"], stream);
                assert_eq!(harness.sends().len(), 1);
                harness.controller.on_result(1, &success_result("ok"));
                assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
            }
        }
    }

    #[test]
    fn save_settings_with_effort_sets_preserves_clears_and_controls_next_requests() {
        let mut harness = Harness::new(default_settings()).load();
        let max_settings = ok_settings_with_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            Some(ReasoningEffort::Max),
        );
        assert_eq!(
            harness.controller.save_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "sk-effort-1",
                ReasoningEffortUpdate::Value(ReasoningEffort::Max),
            ),
            SaveSettingsOutcome::Saved(max_settings.clone())
        );
        assert_eq!(harness.save_calls(), 1);
        assert_eq!(harness.sends().len(), 0);
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["reasoningEffort"], "max");
        assert_eq!(request["apiKey"], "sk-effort-1");
        assert_eq!(harness.controller.snapshot().settings, max_settings);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);

        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "max");
        assert_eq!(value["stream"], true);
        harness.controller.on_result(1, &success_result("a1"));

        // 旧保存入口省略 reasoningEffort：目标/目标缺省保留旧档位，且不发送、不改历史。
        let bytes_before_save = harness.on_disk_bytes().unwrap();
        let messages_before_save = harness.controller.snapshot().messages().len();
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.deepseek.com", "deepseek-flash", ""),
            SaveSettingsOutcome::Saved(max_settings.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("reasoningEffort").is_none());
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_save);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before_save
        );
        assert_eq!(
            harness.controller.snapshot().settings.reasoning_effort(),
            Some(ReasoningEffort::Max)
        );

        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "max");
        harness.controller.on_result(2, &success_result("a2"));

        // 显式清空写 null；摘要与下一次请求回到默认。
        let cleared = ok_settings_with_effort("https://api.deepseek.com", "deepseek-flash", None);
        let bytes_before_save = harness.on_disk_bytes().unwrap();
        assert_eq!(
            harness.controller.save_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::explicit(None),
            ),
            SaveSettingsOutcome::Saved(cleared.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("reasoningEffort").is_some_and(|v| v.is_null()));
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_save);
        assert_eq!(harness.controller.snapshot().settings, cleared);

        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 3);
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["stream"], true);
        harness.controller.on_result(3, &success_result("a3"));

        // 显式设置低/高：只影响之后的发送，不触发请求或修改历史。
        let mut attempt = 4;
        let mut send_count = 3;
        for (effort, wire) in [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
        ] {
            let expected =
                ok_settings_with_effort("https://api.deepseek.com", "deepseek-flash", Some(effort));
            let bytes_before_save = harness.on_disk_bytes().unwrap();
            let messages_before_save = harness.controller.snapshot().messages().len();
            assert_eq!(
                harness.controller.save_settings_with_effort(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    "",
                    ReasoningEffortUpdate::explicit(Some(effort)),
                ),
                SaveSettingsOutcome::Saved(expected.clone())
            );
            let request: Value =
                serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
            assert_eq!(request["reasoningEffort"], wire);
            assert_eq!(harness.sends().len(), send_count);
            assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_save);
            assert_eq!(
                harness.controller.snapshot().messages().len(),
                messages_before_save
            );
            assert_eq!(harness.controller.snapshot().settings, expected);

            assert_eq!(
                harness.controller.send_message("next"),
                SendOutcome::Accepted {
                    attempt_id: attempt
                }
            );
            let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
            assert_eq!(value["reasoning_effort"], wire);
            harness
                .controller
                .on_result(attempt, &success_result("next answer"));
            attempt += 1;
            send_count += 1;
        }
    }

    #[test]
    fn failure_and_failed_save_do_not_auto_retry_or_change_effort_and_retry_uses_current_settings()
    {
        let max_settings = ok_settings_with_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            Some(ReasoningEffort::Max),
        );
        let mut harness = Harness::new(max_settings.clone()).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "max");
        assert_eq!(value["stream"], true);
        harness.controller.on_result(1, &error_result("rejected"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );
        assert_eq!(
            snapshot.failure_message(),
            Some("请求被模型服务拒绝，请检查模型名或上下文长度")
        );
        assert_eq!(snapshot.settings, max_settings);
        assert_eq!(
            snapshot.settings.reasoning_effort(),
            Some(ReasoningEffort::Max)
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.save_calls(), 0);

        // 保存失败保留旧档位与失败轮次，不触发请求。
        let bytes_before_save = harness.on_disk_bytes().unwrap();
        harness.set_save_override(Some(Err(SaveSettingsError::Storage)));
        assert_eq!(
            harness.controller.save_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Clear,
            ),
            SaveSettingsOutcome::Storage
        );
        assert_eq!(harness.controller.snapshot().settings, max_settings);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_save);
        assert_eq!(harness.sends().len(), 1);
        harness.set_save_override(None);

        // 手动保存清空成功；失败轮次与历史不变，不触发请求。
        let cleared = ok_settings_with_effort("https://api.deepseek.com", "deepseek-flash", None);
        assert_eq!(
            harness.controller.save_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Clear,
            ),
            SaveSettingsOutcome::Saved(cleared.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request["reasoningEffort"].is_null());
        assert_eq!(harness.controller.snapshot().settings, cleared);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_save);

        // 手动重试使用当前已保存配置（无档位），复用同一用户消息。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["stream"], true);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        assert_eq!(harness.sends().len(), 2);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);

        // 再次失败后保存高档位，手动重试立即使用当前档位；不自动重发。
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
        harness.controller.on_result(3, &error_result("rejected"));
        assert_eq!(harness.sends().len(), 3);
        let high_settings = ok_settings_with_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            Some(ReasoningEffort::High),
        );
        assert_eq!(
            harness.controller.save_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Value(ReasoningEffort::High),
            ),
            SaveSettingsOutcome::Saved(high_settings.clone())
        );
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(harness.controller.snapshot().messages().len(), 3);
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 4 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "high");
        assert_eq!(value["stream"], true);
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("user".to_string(), "hi".to_string()),
                ("assistant".to_string(), "ok".to_string()),
                ("user".to_string(), "second".to_string()),
            ]
        );
        assert_eq!(harness.sends().len(), 4);
        harness.controller.on_result(4, &success_result("done"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 4);
    }

    #[test]
    fn combined_save_and_rejected_single_request_use_current_stream_and_effort() {
        let mut harness = Harness::new(default_settings()).load();
        let disabled_high = ok_settings_with_stream_and_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            false,
            Some(ReasoningEffort::High),
        );
        assert_eq!(
            harness.controller.save_settings_with_stream_and_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "sk-combined",
                Some(false),
                ReasoningEffortUpdate::Value(ReasoningEffort::High),
            ),
            SaveSettingsOutcome::Saved(disabled_high.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["apiKey"], "sk-combined");
        assert_eq!(request["streamEnabled"], false);
        assert_eq!(request["reasoningEffort"], "high");
        assert_eq!(harness.controller.snapshot().settings, disabled_high);
        assert_eq!(harness.sends().len(), 0);

        // 传输层将 HTTP 400/422 等映射为 rejected；Rust 控制器只做单次失败，不自动降级或重试。
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["reasoning_effort"], "high");
        harness.controller.on_result(1, &error_result("rejected"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );
        assert_eq!(snapshot.settings, disabled_high);
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.save_calls(), 1);

        // 手动重试仍使用当前配置，不自动降级档位或流式开关。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["reasoning_effort"], "high");
        assert_eq!(harness.sends().len(), 2);
        harness.controller.on_result(2, &error_result("rejected"));
        assert_eq!(harness.sends().len(), 2);

        // 改回默认档位并开启流式：手动重试使用当前配置，不带 reasoning_effort。
        let default_stream = ok_settings_with_stream_and_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            true,
            None,
        );
        assert_eq!(
            harness.controller.save_settings_with_stream_and_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                Some(true),
                ReasoningEffortUpdate::Clear,
            ),
            SaveSettingsOutcome::Saved(default_stream.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["streamEnabled"], true);
        assert!(request["reasoningEffort"].is_null());
        assert_eq!(harness.controller.snapshot().settings, default_stream);
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], true);
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(harness.sends().len(), 3);
        harness.controller.on_result(3, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn max_effort_stream_uses_existing_content_limit_and_expiry_layers() {
        let max_settings = ok_settings_with_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            Some(ReasoningEffort::Max),
        );
        let mut harness = Harness::new(max_settings.clone()).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], true);
        assert_eq!(value["reasoning_effort"], "max");

        // 内容限额复用既有流式累计器：每帧 50k/35k 远低于传输单帧 64 KiB 上限，
        // 无需等待即可触发 TooLarge，并保留溢出前已累计的残文。
        for size in [50_000, 50_000, 50_000, 50_000, 35_000, 35_000] {
            harness
                .controller
                .on_stream_data(1, &stream_content(&"a".repeat(size)));
        }
        harness.controller.on_result(1, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::TooLarge)
        );
        assert_eq!(snapshot.messages().len(), 1);
        let stream = snapshot.stream().unwrap();
        assert_eq!(stream.attempt_id, 1);
        assert_eq!(stream.state, StreamProjectionState::FailedPartial);
        assert_eq!(stream.text.len(), 235_000);
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.controller.snapshot().settings, max_settings);

        // 超时继续复用既有控制器到期/过滤分层，不重复传输层长等待。
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        harness
            .controller
            .on_stream_data(2, &stream_content("slow"));
        assert!(harness.controller.expire_attempt(2));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Timeout)
        );
        assert_eq!(snapshot.failure_message(), Some("等待模型回复超时"));
        assert_eq!(
            snapshot.stream(),
            Some(&StreamProjection {
                attempt_id: 2,
                text: "slow".to_string(),
                state: StreamProjectionState::FailedPartial,
            })
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.controller.snapshot().settings, max_settings);
    }

    #[test]
    fn non_target_effort_settings_are_invalid_or_clear_and_switching_clears() {
        let mut missing = Harness::new(SettingsState::Missing).load();
        assert_eq!(
            missing.controller.save_settings_with_effort(
                "https://api.deepseek.com/v1",
                "deepseek-flash",
                "k",
                ReasoningEffortUpdate::Value(ReasoningEffort::Low),
            ),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(
            missing.controller.save_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-v4-flash",
                "",
                ReasoningEffortUpdate::Value(ReasoningEffort::Low),
            ),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(missing.save_calls(), 0);
        assert_eq!(
            missing.controller.save_settings_with_effort(
                "https://api.deepseek.com/v1",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Clear,
            ),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(missing.save_calls(), 0);
        let non_target = ok_settings("https://api.deepseek.com/v1", "deepseek-flash");
        assert_eq!(
            missing.controller.save_settings_with_effort(
                "https://api.deepseek.com/v1",
                "deepseek-flash",
                "k",
                ReasoningEffortUpdate::Clear,
            ),
            SaveSettingsOutcome::Saved(non_target.clone())
        );
        let request: Value =
            serde_json::from_str(&missing.save_requests().last().unwrap()).unwrap();
        assert!(request["reasoningEffort"].is_null());
        assert_eq!(request["apiKey"], "k");
        assert_eq!(missing.controller.snapshot().settings, non_target);
        assert_eq!(missing.sends().len(), 0);
        assert_eq!(
            missing.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&missing.last_send().request_body).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 3);
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["stream"], true);
        missing.controller.on_result(1, &success_result("ok"));

        let target_max = ok_settings_with_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            Some(ReasoningEffort::Max),
        );
        let mut harness = Harness::new(target_max.clone()).load();
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "max");
        harness.controller.on_result(1, &success_result("a1"));
        let bytes_before = harness.on_disk_bytes().unwrap();
        let messages_before = harness.controller.snapshot().messages().len();

        // 换模型到非目标：缺省保存由 Kotlin 清除档位；Rust 请求省略字段，不发送。
        let non_target_model = ok_settings("https://api.deepseek.com", "deepseek-v4-flash");
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.deepseek.com", "deepseek-v4-flash", "",),
            SaveSettingsOutcome::Saved(non_target_model.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("reasoningEffort").is_none());
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.controller.snapshot().settings, non_target_model);
        assert_eq!(
            harness.controller.snapshot().settings.reasoning_effort(),
            None
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
        harness.controller.on_result(2, &success_result("a2"));

        // 切回目标且缺省保存：已清除的档位不会恢复。
        let target_default = ok_settings("https://api.deepseek.com", "deepseek-flash");
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.deepseek.com", "deepseek-flash", ""),
            SaveSettingsOutcome::Saved(target_default.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("reasoningEffort").is_none());
        assert_eq!(harness.controller.snapshot().settings, target_default);
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
        harness.controller.on_result(3, &success_result("a3"));

        // 目标设高档后换源到非目标：新密钥规则不变，缺省保存清除档位。
        let target_high = ok_settings_with_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            Some(ReasoningEffort::High),
        );
        assert_eq!(
            harness.controller.save_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Value(ReasoningEffort::High),
            ),
            SaveSettingsOutcome::Saved(target_high.clone())
        );
        let other = ok_settings("https://api.example.com/v1", "deepseek-flash");
        assert_eq!(
            harness.controller.save_settings(
                "https://api.example.com/v1",
                "deepseek-flash",
                "key-x",
            ),
            SaveSettingsOutcome::Saved(other.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["apiKey"], "key-x");
        assert!(request.get("reasoningEffort").is_none());
        assert_eq!(harness.controller.snapshot().settings, other);
        assert_eq!(
            harness.controller.snapshot().settings.reasoning_effort(),
            None
        );
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(harness.controller.snapshot().messages().len(), 6);
        assert_eq!(
            harness.controller.send_message("q4"),
            SendOutcome::Accepted { attempt_id: 4 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
        harness.controller.on_result(4, &success_result("a4"));
    }

    #[test]
    fn reasoning_content_is_not_requested_or_stored() {
        let mut harness = Harness::new(ok_settings_with_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            Some(ReasoningEffort::High),
        ))
        .load();
        assert_eq!(
            harness.controller.send_message("question"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = harness.last_send();
        assert!(!send.request_body.contains("thinking"));
        assert!(!send.request_body.contains("reasoning_content"));
        let response_body = r#"{"choices":[{"message":{"role":"assistant","content":"answer","reasoning_content":"private chain"}}]}"#;
        harness.controller.on_result(
            1,
            &serde_json::json!({"ok": true, "body": response_body}).to_string(),
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "answer");
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains("private chain"));
        assert!(!disk.contains("reasoning_content"));
    }

    #[test]
    fn retry_after_switching_model_or_source_uses_current_config_without_effort() {
        let mut harness = Harness::new(ok_settings_with_effort(
            "https://api.deepseek.com",
            "deepseek-flash",
            Some(ReasoningEffort::Max),
        ))
        .load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "max");
        harness.controller.on_result(1, &error_result("rejected"));
        let bytes_before = harness.on_disk_bytes().unwrap();

        // 换模型到非目标并缺省保存：档位清空，历史/失败轮次不变，不触发请求。
        let non_target = ok_settings("https://api.deepseek.com", "deepseek-v4-flash");
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.deepseek.com", "deepseek-v4-flash", "",),
            SaveSettingsOutcome::Saved(non_target.clone())
        );
        assert_eq!(harness.controller.snapshot().settings, non_target);
        assert_eq!(
            harness.controller.snapshot().settings.reasoning_effort(),
            None
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["model"], "deepseek-v4-flash");
        assert_eq!(value["stream"], true);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        assert_eq!(harness.sends().len(), 2);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);

        // 目标高档位失败后换源到非目标并缺省保存：重试使用新源且不带档位。
        assert_eq!(
            harness.controller.save_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Value(ReasoningEffort::High),
            ),
            SaveSettingsOutcome::Saved(ok_settings_with_effort(
                "https://api.deepseek.com",
                "deepseek-flash",
                Some(ReasoningEffort::High),
            ))
        );
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "high");
        harness.controller.on_result(3, &error_result("rejected"));
        let other = ok_settings("https://api.example.com/v1", "deepseek-flash");
        assert_eq!(
            harness.controller.save_settings(
                "https://api.example.com/v1",
                "deepseek-flash",
                "key-switch",
            ),
            SaveSettingsOutcome::Saved(other.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("reasoningEffort").is_none());
        assert_eq!(request["apiKey"], "key-switch");
        assert_eq!(harness.controller.snapshot().settings, other);
        assert_eq!(harness.sends().len(), 3);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 4 }
        );
        let send = harness.last_send();
        assert_eq!(
            send.endpoint_url,
            "https://api.example.com/v1/chat/completions"
        );
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("user".to_string(), "hi".to_string()),
                ("assistant".to_string(), "ok".to_string()),
                ("user".to_string(), "second".to_string()),
            ]
        );
        assert_eq!(harness.sends().len(), 4);
        harness.controller.on_result(4, &success_result("done"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 4);
    }

    #[test]
    fn role_prompt_system_message_on_send_and_empty_role_omits_system() {
        let role = "ROLE-UNIQUE-SECRET-11F3\n温和";
        let mut harness =
            Harness::new(ok_settings_with_role("https://a.example/v1", "m", role)).load();
        assert_eq!(harness.controller.snapshot().settings.role_prompt(), role);
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[0],
            serde_json::json!({"role": "system", "content": role})
        );
        assert_eq!(
            messages[1],
            serde_json::json!({"role": "user", "content": "hello"})
        );
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 3);
        assert_eq!(value["stream"], true);
        assert!(!object.contains_key("developer"));
        assert!(!object.contains_key("reasoning_effort"));
        assert!(messages.iter().all(|m| m["role"] != "developer"));
        assert_eq!(messages.iter().filter(|m| m["role"] == "system").count(), 1);

        harness.controller.on_result(1, &success_result("reply"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].role, Role::User);
        assert_eq!(snapshot.messages()[1].role, Role::Assistant);
        assert_eq!(snapshot.messages()[1].text, "reply");
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(role));
        assert!(!disk.contains("\"system\""));
        let conv = harness.on_disk().unwrap();
        assert_eq!(conv.messages.len(), 2);
        assert_eq!(conv.messages[0].role, Role::User);
        assert_eq!(conv.messages[1].role, Role::Assistant);

        for empty_role in ["", " \t\n\r ", "\u{3000}"] {
            let mut harness = Harness::new(ok_settings_with_role(
                "https://a.example/v1",
                "m",
                empty_role,
            ))
            .load();
            assert_eq!(
                harness.controller.send_message("hi"),
                SendOutcome::Accepted { attempt_id: 1 }
            );
            let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
            let messages = value["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 1, "{empty_role:?}");
            assert_eq!(
                messages[0],
                serde_json::json!({"role": "user", "content": "hi"})
            );
            assert_eq!(value.as_object().unwrap().len(), 3);
            assert_eq!(value["stream"], true);
        }
    }

    #[test]
    fn save_role_prompt_trims_preserves_clears_and_does_not_send() {
        let mut harness = Harness::new(default_settings()).load();
        let saved_role = "温和\n简洁";
        let saved = ok_settings_with_role("https://api.deepseek.com", "deepseek-flash", saved_role);
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "sk-role-1",
                RolePromptUpdate::explicit("  温和\n简洁  "),
            ),
            SaveSettingsOutcome::Saved(saved.clone())
        );
        assert_eq!(harness.save_calls(), 1);
        assert_eq!(harness.sends().len(), 0);
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["rolePrompt"], saved_role);
        assert_eq!(request["apiKey"], "sk-role-1");
        assert_eq!(harness.controller.snapshot().settings, saved);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);
        assert!(harness.on_disk_bytes().is_none());

        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": saved_role})
        );
        harness.controller.on_result(1, &success_result("a1"));
        let bytes_after_q1 = harness.on_disk_bytes().unwrap();
        assert_eq!(harness.controller.snapshot().messages().len(), 2);

        // 旧保存入口/缺省 rolePrompt：保留已保存角色；不请求、不改历史。
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.deepseek.com", "deepseek-flash", ""),
            SaveSettingsOutcome::Saved(saved.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("rolePrompt").is_none());
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_after_q1);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(
            harness.controller.snapshot().settings.role_prompt(),
            saved_role
        );

        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": saved_role})
        );
        harness.controller.on_result(2, &success_result("a2"));

        // 保存失败保留旧设置与历史，不触发请求。
        let bytes_before_failure = harness.on_disk_bytes().unwrap();
        let role_before_failure = harness.controller.snapshot().settings.clone();
        harness.set_save_override(Some(Err(SaveSettingsError::Storage)));
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                RolePromptUpdate::explicit("新角色"),
            ),
            SaveSettingsOutcome::Storage
        );
        assert_eq!(harness.controller.snapshot().settings, role_before_failure);
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_failure);
        assert_eq!(harness.controller.snapshot().messages().len(), 4);
        harness.set_save_override(None);

        // 显式清空写空串（非 null）；摘要与后续请求回到无 system。
        let cleared = ok_settings("https://api.deepseek.com", "deepseek-flash");
        let bytes_before_clear = harness.on_disk_bytes().unwrap();
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                RolePromptUpdate::explicit(" \n\t "),
            ),
            SaveSettingsOutcome::Saved(cleared.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "");
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_clear);
        assert_eq!(harness.controller.snapshot().settings, cleared);
        assert_eq!(harness.controller.snapshot().settings.role_prompt(), "");
        assert_eq!(harness.controller.snapshot().messages().len(), 4);

        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 5);
        assert_eq!(
            messages.last().unwrap(),
            &serde_json::json!({"role": "user", "content": "q3"})
        );
        assert_eq!(
            messages[0],
            serde_json::json!({"role": "user", "content": "q1"})
        );
        assert!(messages.iter().all(|m| m["role"] != "system"));
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(saved_role));
        assert!(!disk.contains("新角色"));
    }

    #[test]
    fn role_validation_errors_follow_field_order_and_do_not_call_bridge() {
        let mut missing = Harness::new(SettingsState::Missing).load();
        let too_long = "a".repeat(protocol::MAX_ROLE_CHARS + 1);
        let invalid = "bad\0role";
        // 非目标显式思考档位 invalid 优先于密钥与角色校验。
        assert_eq!(
            missing
                .controller
                .save_settings_with_stream_and_effort_and_role(
                    "https://api.deepseek.com/v1",
                    "deepseek-flash",
                    "",
                    None,
                    ReasoningEffortUpdate::Value(ReasoningEffort::Low),
                    RolePromptUpdate::explicit(too_long.as_str()),
                ),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "http://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "",
                "k",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "bad\nkey",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::Invalid
        );
        // API Key 缺失/换源规则先于角色校验。
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "",
                RolePromptUpdate::explicit(invalid),
            ),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::RoleTooLong
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(invalid),
            ),
            SaveSettingsOutcome::RoleInvalid
        );
        assert_eq!(missing.save_calls(), 0);
        assert_eq!(missing.sends().len(), 0);
        assert_eq!(
            missing.controller.snapshot().settings,
            SettingsState::Missing
        );

        // 同源已有密钥时留空：密钥通过后角色错误照常返回，不调用桥。
        let old = ok_settings_with_role("https://a.example/v1", "m", "旧角色");
        let mut retained = Harness::new(old.clone()).load();
        assert_eq!(
            retained.controller.save_settings_with_role(
                "https://a.example/v2",
                "m",
                "",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::RoleTooLong
        );
        assert_eq!(retained.save_calls(), 0);
        assert_eq!(retained.sends().len(), 0);
        assert_eq!(retained.controller.snapshot().settings, old);

        // 2000 字边界可保存；请求不被截断。
        let exact = "你".repeat(protocol::MAX_ROLE_CHARS);
        let target = ok_settings_with_role("https://a.example", "m", &exact);
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(exact.as_str()),
            ),
            SaveSettingsOutcome::Saved(target.clone())
        );
        assert_eq!(missing.save_calls(), 1);
        let request: Value =
            serde_json::from_str(&missing.save_requests().last().unwrap()).unwrap();
        assert_eq!(
            request["rolePrompt"].as_str().unwrap().chars().count(),
            protocol::MAX_ROLE_CHARS
        );
        assert_eq!(request["rolePrompt"], exact);
        assert_eq!(missing.controller.snapshot().settings, target);
        assert_eq!(
            missing
                .controller
                .snapshot()
                .settings
                .role_prompt()
                .chars()
                .count(),
            protocol::MAX_ROLE_CHARS
        );
        assert_eq!(missing.sends().len(), 0);
    }

    #[test]
    fn role_survives_source_and_model_switches_without_sending_or_losing_history() {
        let mut harness =
            Harness::new(ok_settings_with_role("https://a.example/v1", "m1", "角色A")).load();
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness.controller.on_result(1, &success_result("a1"));
        assert_eq!(harness.sends().len(), 1);
        let messages_before = harness.controller.snapshot().messages().len();
        let bytes_before = harness.on_disk_bytes().unwrap();

        // 换模型（同源、留空密钥）：缺省保存不清角色，历史不变，不发送。
        let model_changed = ok_settings_with_role("https://a.example/v1", "m2", "角色A");
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example/v1", "m2", ""),
            SaveSettingsOutcome::Saved(model_changed.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("rolePrompt").is_none());
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.controller.snapshot().settings, model_changed);
        assert_eq!(
            harness.controller.snapshot().settings.role_prompt(),
            "角色A"
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m2");
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness.controller.on_result(2, &success_result("a2"));
        assert_eq!(harness.sends().len(), 2);
        let messages_before = harness.controller.snapshot().messages().len();
        let bytes_before = harness.on_disk_bytes().unwrap();

        // 换源（需新密钥）：角色保留；换源留空密钥仍被拒绝。
        assert_eq!(
            harness
                .controller
                .save_settings("https://c.example/v1", "m3", ""),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(
            harness.controller.snapshot().settings.role_prompt(),
            "角色A"
        );
        assert_eq!(harness.sends().len(), 2);
        let source_changed = ok_settings_with_role("https://b.example/v1", "m3", "角色A");
        assert_eq!(
            harness
                .controller
                .save_settings("https://b.example/v1", "m3", "key-b"),
            SaveSettingsOutcome::Saved(source_changed.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("rolePrompt").is_none());
        assert_eq!(request["apiKey"], "key-b");
        assert_eq!(harness.controller.snapshot().settings, source_changed);
        assert_eq!(
            harness.controller.snapshot().settings.role_prompt(),
            "角色A"
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://b.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m3");
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness.controller.on_result(3, &success_result("a3"));
        assert_eq!(harness.sends().len(), 3);
        let messages_before = harness.controller.snapshot().messages().len();
        let bytes_before = harness.on_disk_bytes().unwrap();

        // 显式更新角色（同源空密钥）：不发送、不改历史；后续请求使用新角色。
        let role_changed = ok_settings_with_role("https://b.example/v1", "m3", "角色B");
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://b.example/v1",
                "m3",
                "",
                RolePromptUpdate::explicit("  角色B  "),
            ),
            SaveSettingsOutcome::Saved(role_changed.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "角色B");
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.controller.snapshot().settings, role_changed);
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        assert_eq!(
            harness.controller.send_message("q4"),
            SendOutcome::Accepted { attempt_id: 4 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色B"})
        );
        harness.controller.on_result(4, &success_result("a4"));
        assert_eq!(harness.controller.snapshot().messages().len(), 8);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains("角色A"));
        assert!(!disk.contains("角色B"));
        assert!(!disk.contains("\"system\""));
        assert_eq!(harness.sends().len(), 4);
    }

    #[test]
    fn manual_retry_uses_current_role_and_reuses_user_message() {
        let mut harness =
            Harness::new(ok_settings_with_role("https://a.example/v1", "m", "角色A")).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness.controller.on_result(1, &error_result("rejected"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(snapshot.settings.role_prompt(), "角色A");
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.save_calls(), 0);

        let bytes_before = harness.on_disk_bytes().unwrap();
        let role_b = ok_settings_with_role("https://a.example/v1", "m", "角色B");
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://a.example/v1",
                "m",
                "",
                RolePromptUpdate::explicit("  角色B  "),
            ),
            SaveSettingsOutcome::Saved(role_b.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "角色B");
        assert_eq!(harness.controller.snapshot().settings, role_b);
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": "角色B"},
                {"role": "user", "content": "hi"}
            ])
        );
        assert_eq!(harness.sends().len(), 2);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains("角色A"));
        assert!(!disk.contains("角色B"));

        // 再次失败后显式清空角色；重试复用同一用户消息且不带 system。
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色B"})
        );
        harness.controller.on_result(3, &error_result("server"));
        let bytes_before_clear = harness.on_disk_bytes().unwrap();
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://a.example/v1",
                "m",
                "",
                RolePromptUpdate::explicit(""),
            ),
            SaveSettingsOutcome::Saved(ok_settings("https://a.example/v1", "m"))
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "");
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_clear);
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(harness.controller.snapshot().messages().len(), 3);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 4 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": "second"}
            ])
        );
        assert_eq!(harness.sends().len(), 4);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 3);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 4);
        harness.controller.on_result(4, &success_result("done"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 4);
    }

    #[test]
    fn role_is_not_stored_in_history_or_counted_against_context_budget() {
        let secret_role = "ROLE-UNIQUE-SECRET-11F3";
        let mut harness = Harness::new(ok_settings_with_role(
            "https://a.example/v1",
            "m",
            secret_role,
        ))
        .load();
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": secret_role})
        );
        harness.controller.on_result(1, &success_result("reply"));
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(secret_role));
        assert!(!disk.contains("\"system\""));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].role, Role::User);
        assert_eq!(snapshot.messages()[1].role, Role::Assistant);

        assert_eq!(
            harness.controller.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": secret_role},
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": "reply"},
                {"role": "user", "content": "next"}
            ])
        );
        assert_eq!(
            value["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "system")
                .count(),
            1
        );

        // 6000 字对话上下文 + 2000 字角色：角色不计入 6000 预算，请求仍完整。
        let mut conversation = Conversation::new();
        assert_eq!(conversation.begin_new_turn(&"a".repeat(1000)), Ok(1));
        conversation.complete_turn(1, "b".repeat(1000)).unwrap();
        assert_eq!(conversation.begin_new_turn(&"c".repeat(1500)), Ok(2));
        conversation.complete_turn(2, "d".repeat(1500)).unwrap();
        conversation.validate().unwrap();
        let role = "r".repeat(protocol::MAX_ROLE_CHARS);
        let settings = ok_settings_with_role("https://api.deepseek.com", "deepseek-flash", &role);
        let mut harness = Harness::new(settings.clone());
        let (controller, settings_handle, transport) =
            build_controller(&harness.store_dir, settings);
        harness.controller = controller;
        harness.settings = settings_handle;
        harness.transport = transport;
        Store::new(harness.store_dir.clone())
            .save(&conversation)
            .unwrap();
        harness.controller.load();

        let current = "e".repeat(1000);
        assert_eq!(
            harness.controller.send_message(&current),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 6);
        assert_eq!(
            messages[0],
            serde_json::json!({"role": "system", "content": role})
        );
        assert_eq!(
            messages[0]["content"].as_str().unwrap().chars().count(),
            protocol::MAX_ROLE_CHARS
        );
        let context_chars: usize = messages[1..]
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count())
            .sum();
        assert_eq!(context_chars, 6000);
        let context_lens: Vec<usize> = messages[1..]
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count())
            .collect();
        assert_eq!(context_lens, vec![1000, 1000, 1500, 1500, 1000]);
        assert_eq!(messages.iter().filter(|m| m["role"] == "system").count(), 1);
        assert!(send.request_body.len() < protocol::MAX_REQUEST_BODY_BYTES);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(&role));
    }

    #[test]
    fn system_stream_effort_controller_matrix_and_non_target_omission() {
        let role = "  温和\n简洁  ";
        let expected_role = "温和\n简洁";
        let cases: [(Option<ReasoningEffort>, Option<&str>, usize); 4] = [
            (None, None, 3),
            (Some(ReasoningEffort::Low), Some("low"), 4),
            (Some(ReasoningEffort::High), Some("high"), 4),
            (Some(ReasoningEffort::Max), Some("max"), 4),
        ];
        for stream in [false, true] {
            for (effort, wire, top_fields) in cases {
                let mut harness = Harness::new(ok_settings_with_stream_and_effort_and_role(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    stream,
                    effort,
                    role,
                ))
                .load();
                assert_eq!(
                    harness.controller.send_message("hi"),
                    SendOutcome::Accepted { attempt_id: 1 }
                );
                let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
                let messages = value["messages"].as_array().unwrap();
                assert_eq!(messages.len(), 2);
                assert_eq!(
                    messages[0],
                    serde_json::json!({"role": "system", "content": expected_role})
                );
                assert_eq!(
                    messages[1],
                    serde_json::json!({"role": "user", "content": "hi"})
                );
                let object = value.as_object().unwrap();
                assert_eq!(value["stream"], stream);
                assert_eq!(object.len(), top_fields);
                match wire {
                    None => assert!(!object.contains_key("reasoning_effort")),
                    Some(wire) => assert_eq!(value["reasoning_effort"], wire),
                }
                assert!(!object.contains_key("system"));
                assert!(!object.contains_key("developer"));
                harness.controller.on_result(1, &success_result("ok"));
                assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
            }

            // 非目标配置：角色/system 保留，stream 保持，reasoning_effort 省略。
            for (base, model) in [
                ("https://api.deepseek.com/v1", "deepseek-flash"),
                ("https://api.deepseek.com", "deepseek-v4-flash"),
            ] {
                let mut harness = Harness::new(ok_settings_with_stream_and_effort_and_role(
                    base,
                    model,
                    stream,
                    Some(ReasoningEffort::Max),
                    role,
                ))
                .load();
                assert_eq!(
                    harness.controller.snapshot().settings.reasoning_effort(),
                    None
                );
                assert_eq!(
                    harness.controller.send_message("hi"),
                    SendOutcome::Accepted { attempt_id: 1 }
                );
                let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
                let messages = value["messages"].as_array().unwrap();
                assert_eq!(messages.len(), 2);
                assert_eq!(messages[0]["role"], "system");
                assert_eq!(messages[0]["content"], expected_role);
                assert_eq!(messages[1]["role"], "user");
                assert_eq!(value["stream"], stream);
                let object = value.as_object().unwrap();
                assert_eq!(object.len(), 3, "{base} / {model}");
                assert!(!object.contains_key("reasoning_effort"));
                harness.controller.on_result(1, &success_result("ok"));
                assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
            }

            // 空/全空白角色省略 system，stream 与档位仍生效。
            for empty in ["", " \t\n", "\u{3000}"] {
                let mut harness = Harness::new(ok_settings_with_stream_and_effort_and_role(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    stream,
                    Some(ReasoningEffort::High),
                    empty,
                ))
                .load();
                assert_eq!(
                    harness.controller.send_message("hi"),
                    SendOutcome::Accepted { attempt_id: 1 }
                );
                let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
                let messages = value["messages"].as_array().unwrap();
                assert_eq!(messages.len(), 1, "{empty:?}");
                assert_eq!(
                    messages[0],
                    serde_json::json!({"role": "user", "content": "hi"})
                );
                assert_eq!(value["stream"], stream);
                assert_eq!(value["reasoning_effort"], "high");
                assert_eq!(value.as_object().unwrap().len(), 4);
                harness.controller.on_result(1, &success_result("ok"));
                assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
            }
        }
    }

    #[test]
    fn combined_save_and_manual_retry_use_current_role_stream_and_effort() {
        let initial = ok_settings_with_stream_and_effort_and_role(
            "https://api.deepseek.com",
            "deepseek-flash",
            true,
            Some(ReasoningEffort::Max),
            "角色A",
        );
        let mut harness = Harness::new(initial.clone()).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": "角色A"},
                {"role": "user", "content": "hi"}
            ])
        );
        assert_eq!(value["stream"], true);
        assert_eq!(value["reasoning_effort"], "max");
        assert_eq!(value.as_object().unwrap().len(), 4);
        harness.controller.on_result(1, &error_result("rejected"));
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.save_calls(), 0);
        assert_eq!(harness.controller.snapshot().settings, initial);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);

        // 组合保存失败：保留全部旧设置与失败轮次，不触发请求。
        harness.set_save_override(Some(Err(SaveSettingsError::Storage)));
        assert_eq!(
            harness
                .controller
                .save_settings_with_stream_and_effort_and_role(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    "sk-role-combo",
                    Some(false),
                    ReasoningEffortUpdate::Clear,
                    RolePromptUpdate::explicit("  角色B  "),
                ),
            SaveSettingsOutcome::Storage
        );
        assert_eq!(harness.controller.snapshot().settings, initial);
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );
        harness.set_save_override(None);

        // 组合保存成功：角色裁剪、显式清空档位、显式提交流式开关。
        let saved = ok_settings_with_stream_and_effort_and_role(
            "https://api.deepseek.com",
            "deepseek-flash",
            false,
            None,
            "角色B",
        );
        assert_eq!(
            harness
                .controller
                .save_settings_with_stream_and_effort_and_role(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    "sk-role-combo",
                    Some(false),
                    ReasoningEffortUpdate::Clear,
                    RolePromptUpdate::explicit("  角色B  "),
                ),
            SaveSettingsOutcome::Saved(saved.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "角色B");
        assert_eq!(request["streamEnabled"], false);
        assert!(request["reasoningEffort"].is_null());
        assert_eq!(request["apiKey"], "sk-role-combo");
        assert_eq!(harness.controller.snapshot().settings, saved);
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );

        // 手动重试使用当前角色、流式开关与默认档位；复用用户消息。
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": "角色B"},
                {"role": "user", "content": "hi"}
            ])
        );
        assert_eq!(value["stream"], false);
        assert!(!value.as_object().unwrap().contains_key("reasoning_effort"));
        assert_eq!(value.as_object().unwrap().len(), 3);
        assert_eq!(harness.sends().len(), 2);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains("角色A"));
        assert!(!disk.contains("角色B"));
        assert!(!disk.contains("\"system\""));
    }

    #[test]
    fn switch_source_or_model_keeps_role_and_stream_but_clears_effort() {
        let role = "角色A";
        let initial = ok_settings_with_stream_and_effort_and_role(
            "https://api.deepseek.com",
            "deepseek-flash",
            false,
            Some(ReasoningEffort::Max),
            role,
        );
        let mut harness = Harness::new(initial).load();
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["reasoning_effort"], "max");
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": role})
        );
        harness.controller.on_result(1, &success_result("a1"));
        let bytes_before = harness.on_disk_bytes().unwrap();
        let messages_before = harness.controller.snapshot().messages().len();

        // 换模型到非目标：旧保存入口缺省 stream/reasoning/role 保留 stream 与角色、清除档位。
        let model_changed = ok_settings_with_stream_and_effort_and_role(
            "https://api.deepseek.com",
            "deepseek-v4-flash",
            false,
            None,
            role,
        );
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.deepseek.com", "deepseek-v4-flash", ""),
            SaveSettingsOutcome::Saved(model_changed.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("rolePrompt").is_none());
        assert!(request.get("streamEnabled").is_none());
        assert!(request.get("reasoningEffort").is_none());
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.controller.snapshot().settings, model_changed);
        assert_eq!(harness.controller.snapshot().settings.role_prompt(), role);
        assert_eq!(
            harness.controller.snapshot().settings.reasoning_effort(),
            None
        );
        assert_eq!(
            harness.controller.snapshot().settings.stream_enabled(),
            false
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["model"], "deepseek-v4-flash");
        assert_eq!(value["stream"], false);
        assert!(!value.as_object().unwrap().contains_key("reasoning_effort"));
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": role})
        );
        harness.controller.on_result(2, &success_result("a2"));
        assert_eq!(harness.sends().len(), 2);
        let messages_before = harness.controller.snapshot().messages().len();
        let bytes_before = harness.on_disk_bytes().unwrap();

        // 换源留空密钥仍被拒绝；角色与 stream 保持不变。
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.example.com/v1", "deepseek-flash", "",),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(harness.controller.snapshot().settings.role_prompt(), role);
        assert_eq!(
            harness.controller.snapshot().settings.stream_enabled(),
            false
        );
        assert_eq!(harness.sends().len(), 2);

        // 换源填写新密钥：角色与 stream 保留，档位保持默认。
        let other = ok_settings_with_stream_and_effort_and_role(
            "https://api.example.com/v1",
            "deepseek-flash",
            false,
            None,
            role,
        );
        assert_eq!(
            harness.controller.save_settings(
                "https://api.example.com/v1",
                "deepseek-flash",
                "key-x",
            ),
            SaveSettingsOutcome::Saved(other.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("rolePrompt").is_none());
        assert!(request.get("streamEnabled").is_none());
        assert!(request.get("reasoningEffort").is_none());
        assert_eq!(request["apiKey"], "key-x");
        assert_eq!(harness.controller.snapshot().settings, other);
        assert_eq!(harness.controller.snapshot().settings.role_prompt(), role);
        assert_eq!(
            harness.controller.snapshot().settings.stream_enabled(),
            false
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        // 切回目标：角色/stream 保留，已清除档位不恢复，不自动请求。
        let target = ok_settings_with_stream_and_effort_and_role(
            "https://api.deepseek.com",
            "deepseek-flash",
            false,
            None,
            role,
        );
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.deepseek.com", "deepseek-flash", "key-y",),
            SaveSettingsOutcome::Saved(target.clone())
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.controller.snapshot().settings, target);
        assert_eq!(harness.controller.snapshot().settings.role_prompt(), role);
        assert_eq!(
            harness.controller.snapshot().settings.reasoning_effort(),
            None
        );
        assert_eq!(
            harness.controller.snapshot().settings.stream_enabled(),
            false
        );

        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        assert_eq!(
            send.endpoint_url,
            "https://api.deepseek.com/chat/completions"
        );
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "deepseek-flash");
        assert_eq!(value["stream"], false);
        assert!(!value.as_object().unwrap().contains_key("reasoning_effort"));
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": role})
        );
        harness.controller.on_result(3, &success_result("a3"));
        assert_eq!(harness.controller.snapshot().messages().len(), 6);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(role));
        assert!(!disk.contains("\"system\""));
    }

    #[test]
    fn request_record_tracks_final_body_context_stages_and_retry_sequence() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(
            harness.controller.send_message("first"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let first_send = harness.last_send();
        let first_id = RequestId::new(first_send.request_id);
        let first = harness.controller.request_detail(first_id.get()).unwrap();
        assert_eq!(
            first.body.as_deref(),
            Some(first_send.request_body.as_str())
        );
        let content = first.content.as_ref().unwrap();
        assert_eq!(content.system, None);
        assert_eq!(content.current_input.content, "first");
        assert!(content.history.is_empty());
        assert!(content.unselected.is_empty());
        assert_eq!(first.sequence, AttemptSequence::First);
        assert_eq!(first.send_stage(), SendStage::Sending);
        assert!(harness.controller.snapshot().request_revision > 0);
        assert!(harness.controller.on_request_stage(first_id, "written"));
        assert_eq!(
            harness
                .controller
                .request_detail(first_id.get())
                .unwrap()
                .send_stage(),
            SendStage::Written
        );
        assert!(harness.controller.on_request_stage(first_id, "response"));
        assert_eq!(
            harness
                .controller
                .request_detail(first_id.get())
                .unwrap()
                .send_stage(),
            SendStage::ResponseReceived
        );

        harness.controller.on_result(1, &error_result("rejected"));
        let first = harness.controller.request_detail(first_id.get()).unwrap();
        assert_eq!(
            first.result,
            Some(RequestResult::Failed(ErrorCode::Rejected))
        );
        assert_eq!(first.send_stage(), SendStage::ResponseReceived);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let second_send = harness.last_send();
        let second_id = RequestId::new(second_send.request_id);
        let second = harness.controller.request_detail(second_id.get()).unwrap();
        assert_eq!(second.sequence, AttemptSequence::Retry(1));
        assert_eq!(second.turn_number, 1);
        assert_eq!(
            second.content.as_ref().unwrap().current_input.content,
            "first"
        );
        assert_eq!(harness.controller.request_list().entries.len(), 2);
    }

    #[test]
    fn request_records_keep_the_role_used_by_each_attempt() {
        let mut harness = Harness::new(ok_settings_with_role(
            "https://api.deepseek.com",
            "deepseek-flash",
            "role-a",
        ))
        .load();
        harness.controller.send_message("first");
        let first_id = RequestId::new(harness.last_send().request_id);
        harness.controller.on_result(1, &error_result("rejected"));
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "key",
                RolePromptUpdate::explicit("role-b"),
            ),
            SaveSettingsOutcome::Saved(ok_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "role-b",
            ))
        );
        harness.controller.retry();
        let second_id = RequestId::new(harness.last_send().request_id);
        assert_eq!(
            harness
                .controller
                .request_detail(first_id.get())
                .unwrap()
                .content
                .as_ref()
                .unwrap()
                .system
                .as_deref(),
            Some("role-a")
        );
        assert_eq!(
            harness
                .controller
                .request_detail(second_id.get())
                .unwrap()
                .content
                .as_ref()
                .unwrap()
                .system
                .as_deref(),
            Some("role-b")
        );
    }

    #[test]
    fn stale_request_events_cannot_end_a_new_attempt() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("first");
        let first_id = RequestId::new(harness.last_send().request_id);
        harness.controller.on_result(1, &error_result("rejected"));
        harness.controller.retry();
        harness
            .controller
            .on_request_result(first_id, &success_result("late"));
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert!(harness.controller.snapshot().is_pending());
        assert!(!harness.controller.expire_request(first_id));
        assert!(harness.controller.snapshot().is_pending());
    }

    #[test]
    fn request_log_evicts_oldest_and_keeps_retry_labels_stable() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("first");
        let mut attempt = 1;
        for _ in 0..10 {
            harness
                .controller
                .on_result(attempt, &error_result("rejected"));
            harness.controller.retry();
            attempt += 1;
        }
        let list = harness.controller.request_list();
        assert_eq!(list.entries.len(), 10);
        assert!(list.has_evicted);
        assert_eq!(
            list.entries.first().unwrap().sequence,
            AttemptSequence::Retry(10)
        );
        assert_eq!(
            list.entries.last().unwrap().sequence,
            AttemptSequence::Retry(1)
        );
        assert_eq!(attempt, 11);
        harness
            .controller
            .on_result(attempt, &error_result("rejected"));
        harness.controller.retry();
        let list = harness.controller.request_list();
        assert_eq!(list.entries.len(), 10);
        assert_eq!(
            list.entries.first().unwrap().sequence,
            AttemptSequence::Retry(11)
        );
    }

    #[test]
    fn expire_request_marks_timeout_and_clears_current_request() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("first");
        let request_id = RequestId::new(harness.last_send().request_id);
        let before = harness.controller.snapshot().request_revision;
        assert!(harness.controller.expire_request(request_id));
        assert_eq!(
            harness
                .controller
                .request_detail(request_id.get())
                .unwrap()
                .result,
            Some(RequestResult::Failed(ErrorCode::Timeout))
        );
        assert!(harness.controller.current_request_id().is_none());
        assert!(!harness.controller.expire_request(request_id));
        assert!(harness.controller.snapshot().request_revision > before);
    }

    fn completed_conversation_bytes(user: &str, reply: &str) -> Vec<u8> {
        let mut conversation = Conversation::new();
        conversation.begin_new_turn(user).unwrap();
        conversation.complete_turn(1, reply.to_string()).unwrap();
        serde_json::to_vec(&conversation).unwrap()
    }

    #[test]
    fn clear_availability_matches_loading_empty_unconfigured_and_waiting() {
        let mut harness = Harness::new(SettingsState::Missing);
        let loading = harness.controller.snapshot();
        assert!(!loading.clear_available());
        assert_eq!(
            loading.clear_block_reason(),
            Some(ClearBlockReason::Loading)
        );
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1).result,
            ClearResult::Blocked
        );

        let loaded = harness.controller.load();
        assert!(loaded.clear_available());
        assert_eq!(loaded.clear_block_reason(), None);
        assert!(!loaded.clear_locks_chat());
        harness.controller.send_message("hi");
        assert!(harness.controller.snapshot().clear_available());
    }

    #[test]
    fn clear_start_hides_old_state_and_removes_only_known_files() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(
            harness.controller.send_message("old question"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        harness
            .controller
            .on_result(1, &success_result("old reply"));
        let old_request_id = harness.last_send().request_id;
        harness.write_raw("conversation.v1.json.tmp", b"tmp");
        harness.write_raw("conversation.v1.json.corrupt-1", b"corrupt");
        harness.write_raw("settings.bin", b"settings");
        harness.write_raw("notes.txt", b"keep");
        let revision_before = harness.controller.snapshot().request_revision;

        let step = harness.controller.clear_begin(ClearAction::Start, 1);
        assert_eq!(step, ClearStep::Started);
        let mid = harness.controller.snapshot();
        assert_eq!(mid.clear_state, ClearState::Clearing);
        assert_eq!(mid.clear_generation, 2);
        assert!(mid.messages().is_empty());
        assert!(mid.stream().is_none());
        assert!(mid.clear_locks_chat());
        assert!(!mid.clear_available());
        assert_eq!(mid.clear_block_reason(), Some(ClearBlockReason::InProgress));
        assert!(!mid.settings_enabled());

        let outcome = harness.controller.clear_continue();
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Cleared
            }
        );
        let after = harness.controller.snapshot();
        assert_eq!(after.clear_state, ClearState::Ready);
        assert_eq!(after.clear_generation, 2);
        assert!(after.messages().is_empty());
        assert!(after.clear_available());
        assert_eq!(after.settings, default_settings());
        assert!(after.request_revision > revision_before);
        assert_eq!(harness.revoke_calls(), vec![(1, 5_000)]);
        assert!(!harness.store_dir.join("conversation.v1.json").exists());
        assert!(!harness.store_dir.join("conversation.v1.json.tmp").exists());
        assert!(!harness
            .store_dir
            .join("conversation.v1.json.corrupt-1")
            .exists());
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert_eq!(
            fs::read(harness.store_dir.join("settings.bin")).unwrap(),
            b"settings"
        );
        assert_eq!(
            fs::read(harness.store_dir.join("notes.txt")).unwrap(),
            b"keep"
        );
        assert!(harness.controller.request_list().entries.is_empty());
        assert!(harness.controller.request_detail(old_request_id).is_none());
    }

    #[test]
    fn clear_not_started_restores_conversation_and_keeps_old_request() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("old");
        let old_request = harness.controller.current_request_id().unwrap();
        harness.store().set_faults(StoreFaults {
            fail_marker_create: true,
            ..StoreFaults::default()
        });

        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::NotStarted
            }
        );
        assert_eq!(harness.controller.snapshot().clear_state, ClearState::Ready);
        assert_eq!(harness.controller.snapshot().clear_generation, 2);
        assert!(harness.controller.snapshot().is_pending());
        assert_eq!(harness.controller.current_request_id(), Some(old_request));
        assert!(harness.revoke_calls().is_empty());
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert_eq!(
            harness.controller.send_message_with_generation("stale", 1),
            SendOutcome::Rejected(SendRejection::Stale)
        );
        assert_eq!(
            harness.controller.retry_with_generation(1),
            RetryOutcome::Rejected(RetryRejection::Stale)
        );

        // 确认未开始：已受理的旧请求仍可按请求标识完成。
        harness.controller.on_result(1, &success_result("reply"));
        let snapshot = harness.controller.snapshot();
        assert!(!snapshot.is_pending());
        assert_eq!(snapshot.messages().len(), 2);
        let accepted = harness.controller.send_message_with_generation("new", 2);
        assert!(matches!(accepted, SendOutcome::Accepted { .. }));
        assert_eq!(harness.last_send().clear_generation, 2);
        assert!(harness.controller.request_list().entries.len() >= 2);
    }

    #[test]
    fn clear_marker_unknown_rechecks_to_cleared_or_not_started() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("old");
        harness.controller.on_result(1, &success_result("reply"));
        harness.store().set_faults(StoreFaults {
            fail_marker_write_dir_sync: true,
            ..StoreFaults::default()
        });
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::PendingVerification
            }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::PendingVerification);
        assert!(snapshot.messages().is_empty());
        assert!(harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert_eq!(
            harness.controller.send_message_with_generation("x", 2),
            SendOutcome::Rejected(SendRejection::ClearInProgress)
        );
        assert_eq!(
            harness.controller.send_message_with_generation("x", 1),
            SendOutcome::Rejected(SendRejection::Stale)
        );
        assert!(harness.controller.request_list().entries.is_empty());

        harness.store().clear_faults();
        let outcome = harness.controller.clear(ClearAction::Recheck, 2);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Cleared
            }
        );
        assert_eq!(harness.revoke_calls(), vec![(1, 5_000)]);
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert!(!harness.store_dir.join("conversation.v1.json").exists());

        // 标记写入结果未定，而重查时确认标记不存在：恢复原对话且不删除。
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("old");
        harness.controller.on_result(1, &success_result("reply"));
        harness.store().set_faults(StoreFaults {
            fail_marker_write_dir_sync: true,
            ..StoreFaults::default()
        });
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(outcome.result, ClearResult::PendingVerification);
        harness.store().clear_faults();
        fs::remove_file(harness.store_dir.join(CLEAR_MARKER_FILE_NAME)).unwrap();
        let outcome = harness.controller.clear(ClearAction::Recheck, 2);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::NotStarted
            }
        );
        assert_eq!(harness.controller.snapshot().clear_state, ClearState::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert!(harness.store_dir.join("conversation.v1.json").exists());
        assert!(harness.revoke_calls().is_empty());
    }

    #[test]
    fn clear_incomplete_locks_chat_and_retry_only_continues_confirmed_scope() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("old");
        harness.controller.on_result(1, &success_result("reply"));
        let old_request_id = harness.last_send().request_id;
        harness.set_revoke_results(vec![false]);
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Incomplete
            }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Incomplete);
        assert_eq!(snapshot.clear_generation, 2);
        assert!(snapshot.messages().is_empty());
        assert!(harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert_eq!(harness.revoke_calls(), vec![(1, 5_000)]);
        assert_eq!(
            harness.controller.send_message_with_generation("x", 2),
            SendOutcome::Rejected(SendRejection::ClearInProgress)
        );
        assert_eq!(
            harness.controller.send_message_with_generation("x", 1),
            SendOutcome::Rejected(SendRejection::Stale)
        );
        assert_eq!(
            harness.controller.retry_with_generation(2),
            RetryOutcome::Rejected(RetryRejection::ClearInProgress)
        );
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 2).result,
            ClearResult::Blocked
        );
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1).result,
            ClearResult::Stale
        );
        assert_eq!(
            harness.controller.clear(ClearAction::Recheck, 2).result,
            ClearResult::Blocked
        );
        assert_eq!(
            harness
                .controller
                .save_settings_with_stream_and_effort_and_role(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    "",
                    None,
                    ReasoningEffortUpdate::Omitted,
                    RolePromptUpdate::Omitted,
                ),
            SaveSettingsOutcome::Busy
        );
        assert!(harness.controller.request_list().entries.is_empty());
        assert!(harness.controller.request_detail(old_request_id).is_none());

        let outcome = harness.controller.clear(ClearAction::Retry, 2);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Cleared
            }
        );
        assert_eq!(harness.revoke_calls(), vec![(1, 5_000), (1, 5_000)]);
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert!(!harness.store_dir.join("conversation.v1.json").exists());
        assert!(harness.controller.snapshot().clear_available());
    }

    #[test]
    fn clear_file_removal_failure_keeps_marker_and_retries() {
        let mut harness = Harness::new(default_settings()).load();
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("old", "reply"),
        );
        harness.write_raw("conversation.v1.json.corrupt-1", b"corrupt");
        harness.store().set_faults(StoreFaults {
            fail_clear_remove: Some("conversation.v1.json.corrupt-1".to_string()),
            ..StoreFaults::default()
        });
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(outcome.result, ClearResult::Incomplete);
        assert!(harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert!(harness
            .store_dir
            .join("conversation.v1.json.corrupt-1")
            .exists());
        harness.store().clear_faults();
        let outcome = harness.controller.clear(ClearAction::Retry, 2);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Cleared
            }
        );
        assert!(!harness.store_dir.join("conversation.v1.json").exists());
        assert!(!harness
            .store_dir
            .join("conversation.v1.json.corrupt-1")
            .exists());
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
    }

    #[test]
    fn marker_removed_sync_failure_is_pending_and_never_deletes_new_history() {
        let mut harness = Harness::new(default_settings()).load();
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("old", "reply"),
        );
        harness.store().set_faults(StoreFaults {
            fail_marker_remove_dir_sync: true,
            ..StoreFaults::default()
        });
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(outcome.result, ClearResult::PendingVerification);
        assert_eq!(
            harness.controller.snapshot().clear_state,
            ClearState::PendingVerification
        );
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert!(!harness.store_dir.join("conversation.v1.json").exists());
        assert_eq!(
            harness.controller.send_message_with_generation("x", 2),
            SendOutcome::Rejected(SendRejection::ClearInProgress)
        );
        harness.store().clear_faults();
        let outcome = harness.controller.clear(ClearAction::Recheck, 2);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Cleared
            }
        );

        // 标记已不可见后出现新的对话文件：重新检查只加载现状，绝不按旧意图删除。
        let mut harness = Harness::new(default_settings()).load();
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("old", "reply"),
        );
        harness.store().set_faults(StoreFaults {
            fail_marker_remove_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1).result,
            ClearResult::PendingVerification
        );
        harness.store().clear_faults();
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("new", "fresh"),
        );
        let outcome = harness.controller.clear(ClearAction::Recheck, 2);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Restored
            }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].text, "new");
        assert!(harness.store_dir.join("conversation.v1.json").exists());
    }

    #[test]
    fn startup_marker_recovery_clears_and_keeps_settings() {
        let mut harness = Harness::new(default_settings());
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("old", "reply"),
        );
        harness.write_raw("conversation.v1.json.tmp", b"tmp");
        harness.write_raw("conversation.v1.json.corrupt-1", b"corrupt");
        harness.write_raw("settings.bin", b"settings");
        assert_eq!(
            harness.store().write_clear_marker(),
            MarkerWriteOutcome::Written
        );
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert_eq!(snapshot.clear_generation, 2);
        assert!(snapshot.messages().is_empty());
        assert!(snapshot.clear_available());
        assert_eq!(snapshot.settings, default_settings());
        assert_eq!(harness.revoke_calls(), vec![(1, 5_000)]);
        assert!(!harness.store_dir.join("conversation.v1.json").exists());
        assert!(!harness.store_dir.join("conversation.v1.json.tmp").exists());
        assert!(!harness
            .store_dir
            .join("conversation.v1.json.corrupt-1")
            .exists());
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert_eq!(
            fs::read(harness.store_dir.join("settings.bin")).unwrap(),
            b"settings"
        );

        // 重启恢复时撤销失败：保持未完成并可重试。
        let mut harness = Harness::new(default_settings());
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("old", "reply"),
        );
        assert_eq!(
            harness.store().write_clear_marker(),
            MarkerWriteOutcome::Written
        );
        harness.set_revoke_results(vec![false]);
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::Incomplete);
        assert_eq!(snapshot.clear_generation, 2);
        assert!(harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert!(harness.store_dir.join("conversation.v1.json").exists());
        let outcome = harness.controller.clear(ClearAction::Retry, 2);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Cleared
            }
        );
        assert!(!harness.store_dir.join("conversation.v1.json").exists());
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());

        // 标记优先：即使主文件是不可读的未来版，已确认的清除继续完成。
        let mut harness = Harness::new(default_settings());
        harness.write_raw(
            "conversation.v1.json",
            br#"{"version":2,"last_attempt_id":1,"messages":[],"future":true}"#,
        );
        assert_eq!(
            harness.store().write_clear_marker(),
            MarkerWriteOutcome::Written
        );
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert!(snapshot.messages().is_empty());
        assert!(!harness.store_dir.join("conversation.v1.json").exists());
    }

    #[test]
    fn startup_absent_marker_sync_failure_rechecks_to_restored() {
        let mut harness = Harness::new(default_settings());
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("old", "reply"),
        );
        harness.store().set_faults(StoreFaults {
            fail_marker_absent_dir_sync: true,
            ..StoreFaults::default()
        });
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::PendingVerification);
        assert_eq!(snapshot.clear_generation, 1);
        assert!(snapshot.messages().is_empty());
        assert!(!snapshot.clear_available());
        assert_eq!(
            snapshot.clear_block_reason(),
            Some(ClearBlockReason::InProgress)
        );
        harness.store().clear_faults();
        let outcome = harness.controller.clear(ClearAction::Recheck, 1);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 1,
                result: ClearResult::Restored
            }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert!(snapshot.clear_available());
        assert!(harness.store_dir.join("conversation.v1.json").exists());
        assert!(harness.revoke_calls().is_empty());
    }

    #[test]
    fn future_version_storage_failure_and_corruption_gate_clear() {
        let future = br#"{"version":2,"last_attempt_id":9,"messages":[],"future":true}"#;
        let mut harness = Harness::new(default_settings());
        harness.write_raw("conversation.v1.json", future);
        let snapshot = harness.controller.load();
        assert!(matches!(
            &snapshot.conversation,
            ConversationView::Unavailable(UnavailableReason::UnsupportedVersion)
        ));
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert!(!snapshot.clear_available());
        assert_eq!(
            snapshot.clear_block_reason(),
            Some(ClearBlockReason::UnsupportedVersion)
        );
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1).result,
            ClearResult::Blocked
        );
        assert_eq!(harness.controller.snapshot().clear_generation, 1);
        assert_eq!(
            fs::read(harness.store_dir.join("conversation.v1.json")).unwrap(),
            future
        );
        assert!(harness.revoke_calls().is_empty());

        let mut harness = Harness::new(default_settings());
        fs::create_dir_all(harness.store_dir.join("conversation.v1.json")).unwrap();
        let snapshot = harness.controller.load();
        assert!(matches!(
            &snapshot.conversation,
            ConversationView::Unavailable(UnavailableReason::Storage)
        ));
        assert!(!snapshot.clear_available());
        assert_eq!(
            snapshot.clear_block_reason(),
            Some(ClearBlockReason::Storage)
        );
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1).result,
            ClearResult::Blocked
        );
        assert!(harness.store_dir.join("conversation.v1.json").is_dir());

        let mut harness = Harness::new(default_settings());
        harness.write_raw("conversation.v1.json", b"broken");
        let snapshot = harness.controller.load();
        assert!(snapshot.corrupted());
        assert!(snapshot.clear_available());
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(outcome.result, ClearResult::Cleared);
        let names: Vec<String> = fs::read_dir(&harness.store_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names
            .iter()
            .all(|name| !name.starts_with("conversation.v1.json")));
    }

    #[test]
    fn clear_while_pending_invalidates_old_callbacks_and_allows_new_attempt() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(
            harness.controller.send_message("old"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let old_request = harness.controller.current_request_id().unwrap();
        harness
            .controller
            .on_request_stream_data(old_request, &stream_content("part"));
        assert!(harness.controller.snapshot().stream().is_some());

        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(harness.revoke_calls(), vec![(1, 5_000)]);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert_eq!(snapshot.clear_generation, 2);
        assert!(snapshot.messages().is_empty());
        assert!(snapshot.stream().is_none());
        assert!(harness.controller.current_request_id().is_none());
        assert!(harness.controller.request_list().entries.is_empty());
        assert!(harness
            .controller
            .request_detail(old_request.get())
            .is_none());

        assert!(!harness.controller.on_request_stage(old_request, "written"));
        harness
            .controller
            .on_request_result(old_request, &success_result("late"));
        harness
            .controller
            .on_request_stream_data(old_request, &stream_content("late"));
        assert!(!harness.controller.expire_request(old_request));
        assert_eq!(harness.controller.snapshot().messages().len(), 0);
        assert_eq!(
            harness.controller.send_message_with_generation("stale", 1),
            SendOutcome::Rejected(SendRejection::Stale)
        );

        let accepted = harness.controller.send_message_with_generation("new", 2);
        assert_eq!(accepted, SendOutcome::Accepted { attempt_id: 1 });
        let new_request = harness.controller.current_request_id().unwrap();
        assert_ne!(new_request, old_request);
        let send = harness.last_send();
        assert_eq!(send.clear_generation, 2);
        assert_eq!(send.request_id, new_request.get());
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "new".to_string())]
        );
        harness
            .controller
            .on_request_result(old_request, &success_result("late again"));
        assert!(harness.controller.snapshot().is_pending());
        harness
            .controller
            .on_result(1, &success_result("new reply"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert!(harness
            .controller
            .request_detail(old_request.get())
            .is_none());
    }

    #[test]
    fn clear_can_restart_after_success_and_rejects_stale_generation() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1),
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Cleared
            }
        );
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1),
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Stale
            }
        );
        assert_eq!(harness.controller.snapshot().clear_generation, 2);
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 2),
            ClearOutcome {
                clear_generation: 3,
                result: ClearResult::Cleared
            }
        );
        assert_eq!(harness.controller.snapshot().clear_generation, 3);
        assert_eq!(
            harness.controller.clear(ClearAction::Retry, 3).result,
            ClearResult::Blocked
        );
        assert_eq!(
            harness.controller.clear(ClearAction::Recheck, 3).result,
            ClearResult::Blocked
        );
        assert_eq!(harness.revoke_calls(), vec![(1, 5_000), (2, 5_000)]);
    }

    #[test]
    fn clear_preserves_role_settings_and_next_request_has_no_old_history() {
        let settings =
            ok_settings_with_role("https://api.deepseek.com", "deepseek-flash", "保留设定");
        let mut harness = Harness::new(settings.clone()).load();
        harness.controller.send_message("old");
        harness
            .controller
            .on_result(1, &success_result("old reply"));
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(harness.controller.snapshot().settings, settings);
        let accepted = harness.controller.send_message_with_generation("new", 2);
        assert!(matches!(accepted, SendOutcome::Accepted { .. }));
        let send = harness.last_send();
        assert_eq!(send.clear_generation, 2);
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "保留设定".to_string()),
                ("user".to_string(), "new".to_string())
            ]
        );
    }

    #[test]
    fn restart_after_marker_invisible_sync_failure_stays_locked_until_sync() {
        let mut harness = Harness::new(default_settings()).load();
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("old", "reply"),
        );
        harness.store().set_faults(StoreFaults {
            fail_marker_remove_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1).result,
            ClearResult::PendingVerification
        );
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert!(!harness.store_dir.join("conversation.v1.json").exists());

        let (mut restarted, _settings, transport) = harness.reopen(default_settings());
        restarted.store.set_faults(StoreFaults {
            fail_marker_absent_dir_sync: true,
            ..StoreFaults::default()
        });
        let snapshot = restarted.load();
        assert_eq!(snapshot.clear_state, ClearState::PendingVerification);
        assert_eq!(snapshot.clear_generation, 1);
        assert!(snapshot.messages().is_empty());
        assert!(!snapshot.clear_available());
        assert_eq!(
            restarted.send_message_with_generation("blocked", 1),
            SendOutcome::Rejected(SendRejection::ClearInProgress)
        );
        restarted.store.clear_faults();
        let outcome = restarted.clear(ClearAction::Recheck, 1);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 1,
                result: ClearResult::Restored
            }
        );
        let snapshot = restarted.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert!(snapshot.clear_available());
        assert!(snapshot.messages().is_empty());
        let accepted = restarted.send_message_with_generation("new", 1);
        assert!(matches!(accepted, SendOutcome::Accepted { .. }));
        let sends = transport.0.lock().unwrap().sends.clone();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].clear_generation, 1);
    }

    #[test]
    fn startup_marker_present_sync_failure_rechecks_with_new_generation() {
        let mut harness = Harness::new(default_settings());
        harness.write_raw(
            "conversation.v1.json",
            &completed_conversation_bytes("old", "reply"),
        );
        assert_eq!(
            harness.store().write_clear_marker(),
            MarkerWriteOutcome::Written
        );
        harness.store().set_faults(StoreFaults {
            fail_marker_present_dir_sync: true,
            ..StoreFaults::default()
        });
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::PendingVerification);
        assert_eq!(snapshot.clear_generation, 1);
        assert!(snapshot.messages().is_empty());
        harness.store().clear_faults();
        let outcome = harness.controller.clear(ClearAction::Recheck, 1);
        assert_eq!(
            outcome,
            ClearOutcome {
                clear_generation: 2,
                result: ClearResult::Cleared
            }
        );
        assert_eq!(harness.revoke_calls(), vec![(1, 5_000)]);
        assert!(!harness.store_dir.join(CLEAR_MARKER_FILE_NAME).exists());
        assert!(!harness.store_dir.join("conversation.v1.json").exists());
    }

    #[test]
    fn unreadable_chat_directory_is_pending_not_absent() {
        let mut harness = Harness::new(default_settings());
        fs::write(&harness.store_dir, b"not a directory").unwrap();
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::PendingVerification);
        assert!(!snapshot.clear_available());
        assert!(snapshot.messages().is_empty());
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1).result,
            ClearResult::Blocked
        );
        let outcome = harness.controller.clear(ClearAction::Recheck, 1);
        assert_eq!(outcome.result, ClearResult::PendingVerification);
        assert_eq!(fs::read(&harness.store_dir).unwrap(), b"not a directory");
    }
}
