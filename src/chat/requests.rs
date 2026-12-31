//! 进程内请求记录：按角色时间线保留最近尝试的参数、组成、最终请求体、阶段证据与结果。
//! 仅内存，不持久化、不记录密钥/请求头/地址/响应正文；查询只读。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use super::context_selection::{Omitted, Reason, Selection, Status};
use super::conversation::{ErrorCode, PlannedMessage, MAX_CONTEXT_CHARS};
use super::protocol::{self, ReasoningEffort};

/// 每个角色时间线保留的最近尝试上限（含进行中与失败）。
pub const MAX_REQUESTS_PER_TIMELINE: usize = 10;

/// 进程内请求标识分配器；失效、淘汰或新建日志都不复用旧标识。
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(0);

/// 进程内单调递增且不复用的请求标识；对话尝试与记忆整理共用同一分配器。
pub fn allocate_request_id() -> RequestId {
    RequestId(NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed) + 1)
}

/// 角色时间线标识；当前单角色固定为 0。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TimelineId(u64);

impl TimelineId {
    pub const DEFAULT: TimelineId = TimelineId(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl Default for TimelineId {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// 最近请求查询/响应携带的角色时间线与清除代次令牌。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestScopeToken {
    pub role_id: u64,
    pub timeline_generation: u64,
    pub clear_generation: u64,
}

/// 请求记录标识，同时作为原生回调的唯一匹配键；由 `RequestLog` 分配且不复用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(u64);

impl RequestId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// 当次请求的服务类别；只记录类别，不记录基础地址或主机。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceCategory {
    Official,
    Custom,
}

impl ServiceCategory {
    /// 按现有规范化规则判断：仅官方默认地址为 Official。
    pub fn from_base_url(base_url: &str) -> Self {
        match protocol::normalize_base_url(base_url) {
            Ok(base) if base == protocol::DEFAULT_BASE_URL => ServiceCategory::Official,
            _ => ServiceCategory::Custom,
        }
    }
}

/// 当次请求的模型与参数；`reasoning_effort` 为最终请求体实际携带的档位（省略为 None）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestParams {
    pub model: String,
    pub service: ServiceCategory,
    pub stream: bool,
    pub reasoning_effort: Option<ReasoningEffort>,
}

impl RequestParams {
    /// 思考强度仅适用于官方服务 + deepseek-flash；非目标配置不传参数。
    pub fn reasoning_applicable(&self) -> bool {
        self.service == ServiceCategory::Official
            && matches!(
                protocol::normalize_model(&self.model),
                Ok(model) if model == protocol::DEFAULT_MODEL
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    pub limit: usize,
    pub used: usize,
    pub remaining: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedHistory {
    pub turn_number: u64,
    pub quote: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnselectedItem {
    pub source: Omitted,
    pub reason: Reason,
}

/// 请求正文的六来源组成、状态与未选入原因；正文均来自同一次选取的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContent {
    pub system: Option<String>,
    pub profile: Option<String>,
    pub profile_excluded: bool,
    pub memory: Vec<String>,
    pub memory_status: Status,
    pub related_history: Vec<RelatedHistory>,
    pub history_status: Status,
    pub recent: Vec<PlannedMessage>,
    pub current_input: PlannedMessage,
    pub unselected: Vec<UnselectedItem>,
    pub budget: ContextBudget,
    pub over_budget: bool,
}

impl RequestContent {
    /// 由同一次 Selection 与当时角色设定生成；只保存实际选入文本与状态，不保留未选入正文。
    pub fn from_selection(role_prompt: &str, selection: &Selection) -> Option<Self> {
        let (current_input, recent) = selection.selected.split_last()?;
        let role_prompt = role_prompt.trim();
        let profile_excluded = selection.omitted.iter().any(|(source, reason)| {
            matches!(source, Omitted::Profile) && *reason == Reason::Budget
        });
        Some(Self {
            system: if role_prompt.is_empty() {
                None
            } else {
                Some(role_prompt.to_string())
            },
            profile: selection.profile.clone(),
            profile_excluded,
            memory: selection.memory.clone(),
            memory_status: selection.memory_status,
            related_history: selection
                .history
                .iter()
                .map(|(turn_number, quote)| RelatedHistory {
                    turn_number: *turn_number,
                    quote: quote.clone(),
                })
                .collect(),
            history_status: selection.history_status,
            recent: recent.to_vec(),
            current_input: current_input.clone(),
            unselected: selection
                .omitted
                .iter()
                .map(|(source, reason)| UnselectedItem {
                    source: *source,
                    reason: *reason,
                })
                .collect(),
            budget: ContextBudget {
                limit: MAX_CONTEXT_CHARS,
                used: selection.used,
                remaining: MAX_CONTEXT_CHARS.saturating_sub(selection.used),
            },
            over_budget: selection.over_budget(),
        })
    }
}

/// 轮内尝试序号；受理时固定，淘汰不重排。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptSequence {
    /// 首次发送。
    First,
    /// 第 N 次重试（N 从 1 计）。
    Retry(u64),
    /// 重启后对旧轮次的手动重试，原轮内序号无法确认。
    RetryUnknown,
}

/// 是否已把最终请求体交给传输层。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoverState {
    /// 尚未交接（组装中或组装失败）。
    NotHanded,
    /// 已交给传输层。
    Handed,
}

/// 尝试终态结果；只记录成功或固定错误码，不含响应正文。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestResult {
    Succeeded,
    Failed(ErrorCode),
}

impl RequestResult {
    /// 终态可佐证收到响应，但不能补写「已写出」。
    fn proves_response(self) -> bool {
        match self {
            RequestResult::Succeeded => true,
            RequestResult::Failed(code) => matches!(
                code,
                ErrorCode::Auth
                    | ErrorCode::NotFound
                    | ErrorCode::RateLimited
                    | ErrorCode::Rejected
                    | ErrorCode::Server
                    | ErrorCode::Redirect
                    | ErrorCode::InvalidResponse
                    | ErrorCode::Truncated
                    | ErrorCode::Filtered
                    | ErrorCode::Storage
            ),
        }
    }

    /// 终态可佐证请求体未写出。
    fn proves_not_sent(self) -> bool {
        matches!(
            self,
            RequestResult::Failed(ErrorCode::Busy | ErrorCode::Config | ErrorCode::NotConfigured)
        )
    }
}

/// 按最强可证实证据归并后的发送阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendStage {
    /// 尚未交接，尝试仍在进行。
    Preparing,
    /// 已交接，尚无阶段证据且尝试仍在进行。
    Sending,
    /// 可确认未发出。
    NotSent,
    /// 已写出，未确认收到响应。
    Written,
    /// 已收到响应（已写出证据独立保留）。
    ResponseReceived,
    /// 尝试已结束但无法判定是否发出、写出或收到响应。
    Unknown,
}

/// 单次已受理尝试的完整内存记录；字段只由 `RequestLog` 的变更接口更新。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRecord {
    pub id: RequestId,
    pub turn_number: u64,
    pub attempt_id: u64,
    pub sequence: AttemptSequence,
    /// 同一时间线内的受理顺序（从 1 递增），用于淘汰与排序。
    pub accepted_order: u64,
    pub params: RequestParams,
    pub content: Option<RequestContent>,
    pub body: Option<String>,
    pub handover: HandoverState,
    pub pre_write_rejected: bool,
    pub written: bool,
    pub response_received: bool,
    pub result: Option<RequestResult>,
    /// 记录内容、证据、交接状态或结果每次实际变化时递增。
    pub version: u64,
}

impl RequestRecord {
    /// 按「收到响应 > 已写出 > 写前负确认 > 无法确认」归并终态与阶段证据。
    pub fn send_stage(&self) -> SendStage {
        if self.response_received || self.result.is_some_and(|result| result.proves_response()) {
            return SendStage::ResponseReceived;
        }
        if self.written {
            return SendStage::Written;
        }
        if self.pre_write_rejected || self.result.is_some_and(|result| result.proves_not_sent()) {
            return SendStage::NotSent;
        }
        match self.result {
            None => {
                if self.handover == HandoverState::Handed {
                    SendStage::Sending
                } else {
                    SendStage::Preparing
                }
            }
            Some(_) => {
                if self.handover == HandoverState::NotHanded {
                    // 受理后、交接前失败（如请求体构造失败）：可确认未发出。
                    SendStage::NotSent
                } else {
                    SendStage::Unknown
                }
            }
        }
    }
}

/// 列表摘要：不含完整请求正文、角色设定或历史正文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestSummary {
    pub id: RequestId,
    pub version: u64,
    pub turn_number: u64,
    pub sequence: AttemptSequence,
    /// 当前输入原文；界面按宽度截断显示。内容尚未附上时为 None。
    pub snippet: Option<String>,
    pub stage: SendStage,
    pub result: Option<RequestResult>,
    /// 本次尝试存在预算未选入内容；仅由受理时记录的组成派生，不进入快照正文。
    pub over_budget: bool,
}

impl RequestSummary {
    fn from_record(record: &RequestRecord) -> Self {
        Self {
            id: record.id,
            version: record.version,
            turn_number: record.turn_number,
            sequence: record.sequence,
            snippet: record
                .content
                .as_ref()
                .map(|content| content.current_input.content.clone()),
            stage: record.send_stage(),
            result: record.result,
            over_budget: record
                .content
                .as_ref()
                .is_some_and(|content| content.over_budget),
        }
    }
}

/// 当前角色时间线的列表查询结果；`entries` 按最近受理在前排列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestList {
    /// 自上次失效以来是否有较早尝试被淘汰。
    pub has_evicted: bool,
    pub entries: Vec<RequestSummary>,
}

#[derive(Debug)]
struct TimelineState {
    records: VecDeque<RequestRecord>,
    next_order: u64,
    revision: u64,
    has_evicted: bool,
}

impl TimelineState {
    fn new() -> Self {
        Self {
            records: VecDeque::new(),
            next_order: 0,
            revision: 0,
            has_evicted: false,
        }
    }
}

/// 进程内请求记录集：按角色时间线隔离，每个时间线最多保留最近 10 次尝试。
/// 请求标识在进程内单调递增且不复用；失效/淘汰后的旧标识不会命中新记录。
#[derive(Debug)]
pub struct RequestLog {
    timelines: HashMap<TimelineId, TimelineState>,
}

impl RequestLog {
    pub fn new() -> Self {
        Self {
            timelines: HashMap::new(),
        }
    }

    /// 受理一次尝试并建立记录；返回新的请求标识。超过上限时按受理顺序淘汰最早一次。
    pub fn accept(
        &mut self,
        timeline: TimelineId,
        turn_number: u64,
        attempt_id: u64,
        sequence: AttemptSequence,
        mut params: RequestParams,
    ) -> RequestId {
        if !params.reasoning_applicable() {
            params.reasoning_effort = None;
        }
        let id = allocate_request_id();
        let state = self
            .timelines
            .entry(timeline)
            .or_insert_with(TimelineState::new);
        state.next_order += 1;
        let accepted_order = state.next_order;
        state.records.push_back(RequestRecord {
            id,
            turn_number,
            attempt_id,
            sequence,
            accepted_order,
            params,
            content: None,
            body: None,
            handover: HandoverState::NotHanded,
            pre_write_rejected: false,
            written: false,
            response_received: false,
            result: None,
            version: 1,
        });
        if state.records.len() > MAX_REQUESTS_PER_TIMELINE {
            state.records.pop_front();
            state.has_evicted = true;
        }
        state.revision += 1;
        id
    }

    /// 附上同一次上下文选取的组成；每条记录只接受一次。
    pub fn attach_content(&mut self, id: RequestId, content: RequestContent) -> bool {
        self.update(id, |record| {
            if record.content.is_some() {
                return false;
            }
            record.content = Some(content);
            true
        })
    }

    /// 附上交给传输层的最终请求体；每条记录只接受一次，构造失败时保持 None。
    pub fn attach_body(&mut self, id: RequestId, body: String) -> bool {
        self.update(id, |record| {
            if record.body.is_some() {
                return false;
            }
            record.body = Some(body);
            true
        })
    }

    /// 标记最终请求体已交给传输层；重复调用忽略。
    pub fn mark_handed(&mut self, id: RequestId) -> bool {
        self.update(id, |record| {
            if record.handover == HandoverState::Handed {
                return false;
            }
            record.handover = HandoverState::Handed;
            true
        })
    }

    /// 原生写前负确认；重复或已失效的请求标识忽略。
    pub fn mark_pre_write_rejected(&mut self, id: RequestId) -> bool {
        self.update(id, |record| {
            if record.pre_write_rejected {
                return false;
            }
            record.pre_write_rejected = true;
            true
        })
    }

    /// 原生确认请求体完整写出且输出流正常关闭；重复或已失效的请求标识忽略。
    pub fn mark_written(&mut self, id: RequestId) -> bool {
        self.update(id, |record| {
            if record.written {
                return false;
            }
            record.written = true;
            true
        })
    }

    /// 原生确认收到响应；重复或已失效的请求标识忽略，不补写「已写出」。
    pub fn mark_response(&mut self, id: RequestId) -> bool {
        self.update(id, |record| {
            if record.response_received {
                return false;
            }
            record.response_received = true;
            true
        })
    }

    /// 记录一次终态结果；终态只接受一次，重复或已失效的请求标识忽略。
    pub fn mark_result(&mut self, id: RequestId, result: RequestResult) -> bool {
        self.update(id, |record| {
            if record.result.is_some() {
                return false;
            }
            record.result = Some(result);
            true
        })
    }

    /// 当前角色时间线的列表摘要，最近受理在前；其他时间线的记录不可见。
    pub fn list(&self, timeline: TimelineId) -> RequestList {
        let Some(state) = self.timelines.get(&timeline) else {
            return RequestList {
                has_evicted: false,
                entries: Vec::new(),
            };
        };
        RequestList {
            has_evicted: state.has_evicted,
            entries: state
                .records
                .iter()
                .rev()
                .map(RequestSummary::from_record)
                .collect(),
        }
    }

    /// 按记录标识读取详情；不属于该时间线、已淘汰或已失效时返回 None。
    pub fn detail(&self, timeline: TimelineId, id: RequestId) -> Option<&RequestRecord> {
        self.timelines
            .get(&timeline)?
            .records
            .iter()
            .find(|record| record.id == id)
    }

    /// 失效整个角色时间线的记录与待回传关联；旧请求标识之后不再命中，也不被复用。
    pub fn invalidate_timeline(&mut self, timeline: TimelineId) -> bool {
        let Some(state) = self.timelines.get_mut(&timeline) else {
            return false;
        };
        if state.records.is_empty() && !state.has_evicted {
            return false;
        }
        state.records.clear();
        state.has_evicted = false;
        state.revision += 1;
        true
    }

    /// 当前角色时间线的记录集修订号；受理、阶段证据、结果、淘汰或失效时递增。
    pub fn revision(&self, timeline: TimelineId) -> u64 {
        self.timelines
            .get(&timeline)
            .map_or(0, |state| state.revision)
    }

    fn update(&mut self, id: RequestId, change: impl FnOnce(&mut RequestRecord) -> bool) -> bool {
        for state in self.timelines.values_mut() {
            let Some(index) = state.records.iter().position(|record| record.id == id) else {
                continue;
            };
            if !change(&mut state.records[index]) {
                return false;
            }
            state.records[index].version += 1;
            state.revision += 1;
            return true;
        }
        false
    }
}

impl Default for RequestLog {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::context_selection::{Omitted, Reason, Selection, Status};
    use crate::chat::conversation::{Conversation, Role};

    fn params(
        model: &str,
        service: ServiceCategory,
        stream: bool,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> RequestParams {
        RequestParams {
            model: model.to_string(),
            service,
            stream,
            reasoning_effort,
        }
    }

    fn default_params() -> RequestParams {
        params(
            protocol::DEFAULT_MODEL,
            ServiceCategory::Official,
            true,
            None,
        )
    }

    fn sample_content() -> RequestContent {
        RequestContent {
            system: Some("角色设定".to_string()),
            profile: None,
            profile_excluded: false,
            memory: Vec::new(),
            memory_status: Status::Empty,
            related_history: Vec::new(),
            history_status: Status::Empty,
            recent: vec![PlannedMessage {
                role: Role::User,
                content: "u1".to_string(),
                turn_number: 1,
            }],
            current_input: PlannedMessage {
                role: Role::User,
                content: "now".to_string(),
                turn_number: 3,
            },
            unselected: vec![UnselectedItem {
                source: Omitted::Recent { first: 2, last: 2 },
                reason: Reason::IncompleteReply,
            }],
            budget: ContextBudget {
                limit: MAX_CONTEXT_CHARS,
                used: 0,
                remaining: MAX_CONTEXT_CHARS,
            },
            over_budget: false,
        }
    }

    fn accept(log: &mut RequestLog, turn_number: u64) -> RequestId {
        log.accept(
            TimelineId::DEFAULT,
            turn_number,
            turn_number,
            AttemptSequence::First,
            default_params(),
        )
    }

    #[test]
    fn accept_records_metadata_and_allocates_unique_ids() {
        let mut log = RequestLog::new();
        let first = log.accept(
            TimelineId::DEFAULT,
            1,
            10,
            AttemptSequence::First,
            params(
                "deepseek-flash",
                ServiceCategory::Official,
                true,
                Some(ReasoningEffort::High),
            ),
        );
        let second = log.accept(
            TimelineId::DEFAULT,
            1,
            11,
            AttemptSequence::Retry(1),
            params(
                "custom-model",
                ServiceCategory::Custom,
                false,
                Some(ReasoningEffort::High),
            ),
        );
        assert_ne!(first, second);
        assert!(second.get() > first.get());

        let record = log.detail(TimelineId::DEFAULT, first).unwrap();
        assert_eq!(record.turn_number, 1);
        assert_eq!(record.attempt_id, 10);
        assert_eq!(record.sequence, AttemptSequence::First);
        assert_eq!(record.accepted_order, 1);
        assert_eq!(record.params.model, "deepseek-flash");
        assert_eq!(record.params.service, ServiceCategory::Official);
        assert!(record.params.stream);
        assert_eq!(record.params.reasoning_effort, Some(ReasoningEffort::High));
        assert!(record.params.reasoning_applicable());
        assert_eq!(record.content, None);
        assert_eq!(record.body, None);
        assert_eq!(record.handover, HandoverState::NotHanded);
        assert!(!record.pre_write_rejected);
        assert!(!record.written);
        assert!(!record.response_received);
        assert_eq!(record.result, None);
        assert_eq!(record.send_stage(), SendStage::Preparing);
        assert_eq!(record.version, 1);

        let second_record = log.detail(TimelineId::DEFAULT, second).unwrap();
        assert_eq!(second_record.sequence, AttemptSequence::Retry(1));
        assert_eq!(second_record.accepted_order, 2);
        assert_eq!(second_record.params.service, ServiceCategory::Custom);
        assert!(!second_record.params.stream);
        // 非目标配置即使传入档位也不记录为实际携带参数。
        assert_eq!(second_record.params.reasoning_effort, None);
        assert!(!second_record.params.reasoning_applicable());

        let list = log.list(TimelineId::DEFAULT);
        assert!(!list.has_evicted);
        assert_eq!(
            list.entries
                .iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            vec![second, first]
        );
        assert_eq!(list.entries[0].snippet, None);
        assert_eq!(list.entries[0].stage, SendStage::Preparing);
        assert_eq!(log.revision(TimelineId::DEFAULT), 2);
    }

    #[test]
    fn service_category_uses_normalized_official_base_url() {
        assert_eq!(
            ServiceCategory::from_base_url("https://api.deepseek.com"),
            ServiceCategory::Official
        );
        assert_eq!(
            ServiceCategory::from_base_url("https://api.deepseek.com/"),
            ServiceCategory::Official
        );
        assert_eq!(
            ServiceCategory::from_base_url("https://example.test/v1"),
            ServiceCategory::Custom
        );
        assert_eq!(
            ServiceCategory::from_base_url("not a url"),
            ServiceCategory::Custom
        );
    }

    #[test]
    fn attach_content_and_body_are_set_once_and_bump_version() {
        let mut log = RequestLog::new();
        let id = accept(&mut log, 3);
        let content = sample_content();
        assert!(log.attach_content(id, content.clone()));
        assert!(!log.attach_content(id, content.clone()));
        assert!(log.attach_body(id, "{\"model\":\"deepseek-flash\"}".to_string()));
        assert!(!log.attach_body(id, "{}".to_string()));

        let record = log.detail(TimelineId::DEFAULT, id).unwrap();
        assert_eq!(record.content, Some(content));
        assert_eq!(
            record.body.as_deref(),
            Some("{\"model\":\"deepseek-flash\"}")
        );
        assert_eq!(record.version, 3);
        assert_eq!(log.revision(TimelineId::DEFAULT), 3);

        let list = log.list(TimelineId::DEFAULT);
        let summary = &list.entries[0];
        assert_eq!(summary.id, id);
        assert_eq!(summary.version, 3);
        assert_eq!(summary.turn_number, 3);
        assert_eq!(summary.snippet.as_deref(), Some("now"));
        assert_eq!(summary.stage, SendStage::Preparing);
        assert_eq!(summary.result, None);
    }

    #[test]
    fn request_content_uses_same_plan_and_role_rules() {
        let mut conversation = Conversation::new();
        assert_eq!(conversation.begin_new_turn("u1"), Ok(1));
        conversation.complete_turn(1, "a1".to_string()).unwrap();
        assert_eq!(conversation.begin_new_turn("failed"), Ok(2));
        conversation.fail_turn(2, ErrorCode::Timeout).unwrap();
        assert_eq!(conversation.begin_new_turn("now"), Ok(3));
        let selection = crate::chat::context_selection::select(&conversation, "", None, &[])
            .expect("selection");
        let content = RequestContent::from_selection("  角色设定  ", &selection).unwrap();
        assert_eq!(content.system.as_deref(), Some("角色设定"));
        assert_eq!(content.profile, None);
        assert!(!content.profile_excluded);
        assert_eq!(content.memory_status, Status::MemoryUnavailable);
        assert_eq!(content.history_status, Status::MemoryUnavailable);
        assert_eq!(content.recent.len(), 2);
        assert_eq!(content.recent[0].content, "u1");
        assert_eq!(content.recent[0].turn_number, 1);
        assert_eq!(content.recent[1].role, Role::Assistant);
        assert_eq!(content.recent[1].turn_number, 1);
        assert_eq!(content.current_input.content, "now");
        assert_eq!(content.current_input.turn_number, 3);
        assert_eq!(
            content.unselected,
            vec![UnselectedItem {
                source: Omitted::Recent { first: 2, last: 2 },
                reason: Reason::IncompleteReply,
            }]
        );
        assert_eq!(content.budget.limit, MAX_CONTEXT_CHARS);
        assert_eq!(content.budget.used, selection.used);
        assert_eq!(
            content.budget.remaining,
            MAX_CONTEXT_CHARS.saturating_sub(selection.used)
        );
        assert!(!content.over_budget);

        let no_role = RequestContent::from_selection("  \n ", &selection).unwrap();
        assert_eq!(no_role.system, None);
        assert_eq!(no_role.profile, None);
        assert!(!no_role.profile_excluded);
        assert_eq!(no_role.recent, content.recent);
        assert_eq!(no_role.current_input, content.current_input);
        assert_eq!(no_role.unselected, content.unselected);
    }

    #[test]
    fn request_content_profile_included_excluded_and_not_set_sources() {
        let selected = vec![
            PlannedMessage {
                role: Role::User,
                content: "u1".to_string(),
                turn_number: 1,
            },
            PlannedMessage {
                role: Role::Assistant,
                content: "a1".to_string(),
                turn_number: 1,
            },
            PlannedMessage {
                role: Role::User,
                content: "now".to_string(),
                turn_number: 2,
            },
        ];
        let base = Selection {
            profile: None,
            memory: Vec::new(),
            memory_status: Status::Empty,
            history: Vec::new(),
            history_status: Status::Empty,
            selected: selected.clone(),
            used: 10,
            omitted: Vec::new(),
        };
        let profile = "档案原文".to_string();
        let included = Selection {
            profile: Some(profile.clone()),
            used: 30,
            ..base.clone()
        };
        let content = RequestContent::from_selection("  角色  ", &included).unwrap();
        assert_eq!(content.system.as_deref(), Some("角色"));
        assert_eq!(content.profile.as_deref(), Some(profile.as_str()));
        assert!(!content.profile_excluded);
        assert_eq!(content.recent.len(), 2);
        assert_eq!(content.current_input.content, "now");
        assert_eq!(content.budget.used, 30);
        assert_eq!(content.budget.remaining, MAX_CONTEXT_CHARS - 30);
        assert!(content.unselected.is_empty());
        assert!(!content.over_budget);

        let excluded = Selection {
            omitted: vec![(Omitted::Profile, Reason::Budget)],
            ..base.clone()
        };
        let content = RequestContent::from_selection("角色", &excluded).unwrap();
        assert_eq!(content.profile, None);
        assert!(content.profile_excluded);
        assert!(content.over_budget);
        assert!(!format!("{content:?}").contains("档案原文"));
        assert_eq!(content.recent.len(), 2);

        let content = RequestContent::from_selection("角色", &base).unwrap();
        assert_eq!(content.profile, None);
        assert!(!content.profile_excluded);
        assert_eq!(content.system.as_deref(), Some("角色"));
        assert!(!content.over_budget);

        let trimmed = Selection {
            profile: Some(profile.clone()),
            ..base
        };
        let content = RequestContent::from_selection("  \n", &trimmed).unwrap();
        assert_eq!(content.system, None);
        assert_eq!(content.profile.as_deref(), Some(profile.as_str()));
        assert!(!content.profile_excluded);
    }

    #[test]
    fn request_content_from_selection_maps_six_sources_statuses_and_budget() {
        let selection = Selection {
            profile: Some("共享档案".to_string()),
            memory: vec!["记忆块一".to_string(), "记忆块二".to_string()],
            memory_status: Status::Included,
            history: vec![
                (2, "第 2 轮旧原文".to_string()),
                (4, "第 4 轮旧原文".to_string()),
            ],
            history_status: Status::Included,
            selected: vec![
                PlannedMessage {
                    role: Role::User,
                    content: "u4".to_string(),
                    turn_number: 4,
                },
                PlannedMessage {
                    role: Role::Assistant,
                    content: "a4".to_string(),
                    turn_number: 4,
                },
                PlannedMessage {
                    role: Role::User,
                    content: "now".to_string(),
                    turn_number: 5,
                },
            ],
            used: 2500,
            omitted: vec![
                (Omitted::Memory { count: 2 }, Reason::Budget),
                (Omitted::History { turn: 3 }, Reason::Corrected),
                (
                    Omitted::Recent { first: 1, last: 2 },
                    Reason::IncompleteReply,
                ),
            ],
        };
        let content = RequestContent::from_selection("角色设定", &selection).unwrap();
        assert_eq!(content.system.as_deref(), Some("角色设定"));
        assert_eq!(content.profile.as_deref(), Some("共享档案"));
        assert!(!content.profile_excluded);
        assert_eq!(content.memory, vec!["记忆块一", "记忆块二"]);
        assert_eq!(content.memory_status, Status::Included);
        assert_eq!(
            content.related_history,
            vec![
                RelatedHistory {
                    turn_number: 2,
                    quote: "第 2 轮旧原文".to_string(),
                },
                RelatedHistory {
                    turn_number: 4,
                    quote: "第 4 轮旧原文".to_string(),
                }
            ]
        );
        assert_eq!(content.history_status, Status::Included);
        assert_eq!(content.recent.len(), 2);
        assert_eq!(content.current_input.content, "now");
        assert_eq!(
            content.unselected,
            vec![
                UnselectedItem {
                    source: Omitted::Memory { count: 2 },
                    reason: Reason::Budget,
                },
                UnselectedItem {
                    source: Omitted::History { turn: 3 },
                    reason: Reason::Corrected,
                },
                UnselectedItem {
                    source: Omitted::Recent { first: 1, last: 2 },
                    reason: Reason::IncompleteReply,
                }
            ]
        );
        assert_eq!(
            content.budget,
            ContextBudget {
                limit: MAX_CONTEXT_CHARS,
                used: 2500,
                remaining: MAX_CONTEXT_CHARS - 2500,
            }
        );
        assert!(content.over_budget);
        assert_eq!(
            crate::chat::recent::memory_source_status(&content),
            "已选入 2 条"
        );
        assert_eq!(
            crate::chat::recent::history_source_status(&content),
            "第 2 轮、第 4 轮"
        );
        assert_eq!(
            crate::chat::recent::recent_source_status(&content),
            "第 4 轮"
        );
        assert_eq!(
            crate::chat::recent::budget_summary(&content),
            "上限 6000 字 · 已用 2500 字 · 剩余 3500 字 · 角色设定另计"
        );
        assert!(crate::chat::recent::has_budget_omission(&content));
    }

    #[test]
    fn request_content_over_budget_only_for_budget_reasons_and_summary_flag() {
        let mut content = sample_content();
        content.unselected = vec![
            UnselectedItem {
                source: Omitted::History { turn: 1 },
                reason: Reason::Corrected,
            },
            UnselectedItem {
                source: Omitted::Memory { count: 1 },
                reason: Reason::Removed,
            },
        ];
        content.over_budget = false;
        assert!(!crate::chat::recent::has_budget_omission(&content));
        content.unselected.push(UnselectedItem {
            source: Omitted::Recent { first: 1, last: 1 },
            reason: Reason::BudgetStop,
        });
        content.over_budget = true;
        assert!(crate::chat::recent::has_budget_omission(&content));

        let mut log = RequestLog::new();
        let first = accept(&mut log, 1);
        assert!(log.attach_content(first, sample_content()));
        let second = accept(&mut log, 2);
        let mut over = sample_content();
        over.over_budget = true;
        over.unselected = vec![UnselectedItem {
            source: Omitted::Profile,
            reason: Reason::Budget,
        }];
        assert!(log.attach_content(second, over));
        let list = log.list(TimelineId::DEFAULT);
        assert_eq!(list.entries.len(), 2);
        assert_eq!(list.entries[0].id, second);
        assert!(list.entries[0].over_budget);
        assert_eq!(list.entries[1].id, first);
        assert!(!list.entries[1].over_budget);
        // 列表摘要不携带正文/未选入文本。
        assert!(!format!("{list:?}").contains("共享档案"));
        assert!(!format!("{list:?}").contains("角色设定"));
    }

    #[test]
    fn handover_and_stage_evidence_are_idempotent_and_keep_strongest_stage() {
        let mut log = RequestLog::new();
        let id = accept(&mut log, 1);
        assert!(log.mark_handed(id));
        assert!(!log.mark_handed(id));
        let record = log.detail(TimelineId::DEFAULT, id).unwrap();
        assert_eq!(record.handover, HandoverState::Handed);
        assert_eq!(record.send_stage(), SendStage::Sending);
        assert_eq!(record.version, 2);

        assert!(log.mark_pre_write_rejected(id));
        assert!(!log.mark_pre_write_rejected(id));
        assert_eq!(
            log.detail(TimelineId::DEFAULT, id).unwrap().send_stage(),
            SendStage::NotSent
        );

        // 较弱的写前负确认之后到达更强的已写出证据：保留证据并显示更强阶段。
        assert!(log.mark_written(id));
        assert!(!log.mark_written(id));
        let record = log.detail(TimelineId::DEFAULT, id).unwrap();
        assert!(record.pre_write_rejected);
        assert!(record.written);
        assert_eq!(record.send_stage(), SendStage::Written);
        assert_eq!(record.version, 4);

        assert!(log.mark_response(id));
        assert!(!log.mark_response(id));
        let record = log.detail(TimelineId::DEFAULT, id).unwrap();
        assert!(record.response_received);
        assert!(record.written);
        assert_eq!(record.send_stage(), SendStage::ResponseReceived);
        assert_eq!(record.version, 5);
        assert_eq!(log.revision(TimelineId::DEFAULT), 5);
    }

    #[test]
    fn late_weaker_evidence_is_recorded_without_downgrading_stage() {
        let mut log = RequestLog::new();
        let id = accept(&mut log, 1);
        assert!(log.mark_handed(id));
        assert!(log.mark_response(id));
        assert_eq!(
            log.detail(TimelineId::DEFAULT, id).unwrap().send_stage(),
            SendStage::ResponseReceived
        );

        assert!(log.mark_pre_write_rejected(id));
        let record = log.detail(TimelineId::DEFAULT, id).unwrap();
        assert!(record.pre_write_rejected);
        assert_eq!(record.send_stage(), SendStage::ResponseReceived);
        assert_eq!(record.version, 4);
    }

    #[test]
    fn response_evidence_does_not_imply_written() {
        let mut log = RequestLog::new();
        let id = accept(&mut log, 1);
        assert!(log.mark_handed(id));
        assert!(log.mark_response(id));
        let record = log.detail(TimelineId::DEFAULT, id).unwrap();
        assert!(record.response_received);
        assert!(!record.written);
        assert_eq!(record.send_stage(), SendStage::ResponseReceived);
    }

    #[test]
    fn result_classification_uses_strongest_evidence_and_is_terminal_once() {
        let mut log = RequestLog::new();
        let id = accept(&mut log, 1);
        assert!(log.mark_handed(id));
        assert!(log.mark_result(id, RequestResult::Succeeded));
        assert!(!log.mark_result(id, RequestResult::Failed(ErrorCode::Network)));
        let record = log.detail(TimelineId::DEFAULT, id).unwrap();
        assert_eq!(record.result, Some(RequestResult::Succeeded));
        assert!(!record.written);
        assert_eq!(record.send_stage(), SendStage::ResponseReceived);

        let response_codes = [
            ErrorCode::Auth,
            ErrorCode::NotFound,
            ErrorCode::RateLimited,
            ErrorCode::Rejected,
            ErrorCode::Server,
            ErrorCode::Redirect,
            ErrorCode::InvalidResponse,
            ErrorCode::Truncated,
            ErrorCode::Filtered,
            ErrorCode::Storage,
        ];
        for code in response_codes {
            let mut log = RequestLog::new();
            let id = accept(&mut log, 1);
            assert!(log.mark_handed(id));
            assert!(log.mark_result(id, RequestResult::Failed(code)));
            let record = log.detail(TimelineId::DEFAULT, id).unwrap();
            assert_eq!(record.send_stage(), SendStage::ResponseReceived, "{code:?}");
            assert!(!record.written, "{code:?}");
        }

        for code in [ErrorCode::Busy, ErrorCode::Config, ErrorCode::NotConfigured] {
            let mut log = RequestLog::new();
            let id = accept(&mut log, 1);
            assert!(log.mark_handed(id));
            assert!(log.mark_result(id, RequestResult::Failed(code)));
            assert_eq!(
                log.detail(TimelineId::DEFAULT, id).unwrap().send_stage(),
                SendStage::NotSent,
                "{code:?}"
            );
        }

        for code in [
            ErrorCode::TooLarge,
            ErrorCode::Network,
            ErrorCode::Timeout,
            ErrorCode::Internal,
            ErrorCode::Interrupted,
        ] {
            let mut log = RequestLog::new();
            let id = accept(&mut log, 1);
            assert!(log.mark_handed(id));
            assert!(log.mark_result(id, RequestResult::Failed(code)));
            assert_eq!(
                log.detail(TimelineId::DEFAULT, id).unwrap().send_stage(),
                SendStage::Unknown,
                "{code:?}"
            );
        }

        // 受理后、交接前构造失败：可确认未发出；有预览内容时仍保留内容。
        let mut log = RequestLog::new();
        let id = accept(&mut log, 1);
        let content = sample_content();
        assert!(log.attach_content(id, content.clone()));
        assert!(log.mark_result(id, RequestResult::Failed(ErrorCode::TooLarge)));
        let record = log.detail(TimelineId::DEFAULT, id).unwrap();
        assert_eq!(record.handover, HandoverState::NotHanded);
        assert!(record.body.is_none());
        assert_eq!(record.content, Some(content));
        assert_eq!(record.send_stage(), SendStage::NotSent);
        assert!(!record.written);

        let mut log = RequestLog::new();
        let id = accept(&mut log, 1);
        assert!(log.mark_result(id, RequestResult::Failed(ErrorCode::Internal)));
        assert_eq!(
            log.detail(TimelineId::DEFAULT, id).unwrap().send_stage(),
            SendStage::NotSent
        );
    }

    #[test]
    fn each_timeline_keeps_ten_newest_attempts_and_isolates_timelines() {
        let mut log = RequestLog::new();
        let mut ids = Vec::new();
        for turn in 1..=11 {
            let sequence = if turn == 1 {
                AttemptSequence::First
            } else {
                AttemptSequence::Retry(turn - 1)
            };
            ids.push(log.accept(TimelineId::DEFAULT, turn, turn, sequence, default_params()));
        }
        let other = log.accept(
            TimelineId::new(7),
            1,
            100,
            AttemptSequence::RetryUnknown,
            default_params(),
        );

        let list = log.list(TimelineId::DEFAULT);
        assert!(list.has_evicted);
        assert_eq!(list.entries.len(), MAX_REQUESTS_PER_TIMELINE);
        assert_eq!(list.entries.first().unwrap().id, ids[10]);
        assert_eq!(list.entries.last().unwrap().id, ids[1]);
        assert_eq!(
            list.entries
                .iter()
                .map(|entry| entry.turn_number)
                .collect::<Vec<_>>(),
            (2..=11).rev().collect::<Vec<_>>()
        );
        assert_eq!(
            list.entries
                .iter()
                .map(|entry| entry.sequence)
                .collect::<Vec<_>>(),
            (2..=11)
                .rev()
                .map(|turn| AttemptSequence::Retry(turn - 1))
                .collect::<Vec<_>>()
        );
        assert!(log.detail(TimelineId::DEFAULT, ids[0]).is_none());
        assert!(!log.mark_response(ids[0]));
        assert_eq!(log.revision(TimelineId::DEFAULT), 11);

        let other_list = log.list(TimelineId::new(7));
        assert!(!other_list.has_evicted);
        assert_eq!(other_list.entries.len(), 1);
        assert_eq!(other_list.entries[0].id, other);
        assert_eq!(
            other_list.entries[0].sequence,
            AttemptSequence::RetryUnknown
        );
        assert!(log.detail(TimelineId::DEFAULT, other).is_none());
        assert!(log.detail(TimelineId::new(7), ids[10]).is_none());
        assert_eq!(log.revision(TimelineId::new(7)), 1);
        assert_eq!(log.revision(TimelineId::DEFAULT), 11);

        assert!(log.mark_response(other));
        assert_eq!(log.revision(TimelineId::new(7)), 2);
        assert_eq!(log.revision(TimelineId::DEFAULT), 11);

        assert!(log.invalidate_timeline(TimelineId::DEFAULT));
        assert!(!log.list(TimelineId::DEFAULT).has_evicted);
        assert!(log.list(TimelineId::DEFAULT).entries.is_empty());
        assert_eq!(log.revision(TimelineId::DEFAULT), 12);
    }

    #[test]
    fn invalidate_timeline_drops_records_and_late_callbacks_without_reusing_ids() {
        let mut log = RequestLog::new();
        let old = accept(&mut log, 1);
        accept(&mut log, 2);
        let revision_before = log.revision(TimelineId::DEFAULT);
        assert!(log.invalidate_timeline(TimelineId::DEFAULT));
        assert_eq!(log.revision(TimelineId::DEFAULT), revision_before + 1);
        assert!(log.list(TimelineId::DEFAULT).entries.is_empty());
        assert!(log.detail(TimelineId::DEFAULT, old).is_none());
        assert!(!log.mark_handed(old));
        assert!(!log.mark_pre_write_rejected(old));
        assert!(!log.mark_written(old));
        assert!(!log.mark_response(old));
        assert!(!log.mark_result(old, RequestResult::Succeeded));
        assert!(!log.attach_body(old, "{}".to_string()));
        assert!(!log.invalidate_timeline(TimelineId::DEFAULT));
        assert_eq!(log.revision(TimelineId::DEFAULT), revision_before + 1);
        assert!(!log.invalidate_timeline(TimelineId::new(9)));

        let new = accept(&mut log, 1);
        assert_ne!(new, old);
        assert!(new.get() > old.get());
        assert_eq!(log.revision(TimelineId::DEFAULT), revision_before + 2);
        assert!(!log.mark_handed(old));
        assert!(log.detail(TimelineId::DEFAULT, old).is_none());
        assert!(log.detail(TimelineId::DEFAULT, new).is_some());
        assert!(log.mark_handed(new));
    }
}
