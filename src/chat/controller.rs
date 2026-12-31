//! 多角色对话控制器：角色设置保存/切换/重查、全局单在途请求、按角色历史与请求记录、
//! 按范围清除与恢复。同步、无界面依赖；设置与传输由最小网关注入，方便主机测试。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use super::clear::{
    ClearAction, ClearBlockReason, ClearOutcome, ClearResult, ClearScope, ClearScopeKind,
    ClearState, ClearStep, CLEAR_GENERATION_INITIAL, CLEAR_REVOKE_TIMEOUT_MS,
};
use super::context_selection::{self, TransferProjection};
use super::conversation::{self, Conversation, ErrorCode, InputError, Message, Turn, TurnState};
use super::memory::{
    self, MemoryEntryView, MemoryKind, MemoryProposalDraft, MemorySnapshot, MemoryTopicView,
    SourceRef, UserCorrectionAction,
};
use super::memory_extract::{
    MemoryExtractionDetailView, MemoryExtractionListView, MemoryExtractionLog,
    MemoryExtractionResult, MemoryExtractionSource,
};
use super::memory_organize::{self, OrganizeComposition, OrganizeTurn};
use super::memory_store::{
    MemoryClearOutcome, MemoryCommit, MemoryLoad, MemoryStore, MemoryUnavailableReason,
};
use super::protocol::{
    self, ProfileError, ProfileRead, RequestConfig, RoleSaveDraft, SaveProfileError,
    SaveSettingsError, SettingsState, SettingsSummary, StreamAccumulator, TransportTerminal,
};
use super::requests::{
    AttemptSequence, RequestContent, RequestId, RequestList, RequestLog, RequestParams,
    RequestRecord, RequestResult, RequestScopeToken, ServiceCategory, TimelineId,
};
use super::store::{
    ClearFilesOutcome, ClearMarkerState, LoadOutcome, MarkerRemovalOutcome, MarkerWriteOutcome,
    Store, UnavailableReason,
};
use super::{RequestDetailView, RequestListView};

/// 设置读取/保存/选中/重查网关。实现方负责把 JNI 失败映射为固定状态/错误。
pub trait SettingsGateway: Send {
    fn summary(&mut self) -> SettingsState;
    fn save(&mut self, request_json: &str) -> Result<SettingsState, SaveSettingsError>;
    fn select_role(
        &mut self,
        role_id: u64,
        settings_version: u64,
    ) -> Result<SettingsState, SaveSettingsError>;
    fn recheck(&mut self) -> SettingsState;
    fn read_profile(&mut self) -> ProfileRead;
    fn save_profile(&mut self, profile: &str) -> Result<SettingsState, SaveProfileError>;
}

/// 传输网关。正常路径异步回调 `on_result`；返回 `Err` 表示调用本身失败（按 internal）。
pub trait TransportGateway: Send {
    fn send(
        &mut self,
        request_id: u64,
        attempt_id: u64,
        clear_generation: u64,
        role_id: u64,
        service_id: u64,
        credential_version: u64,
        endpoint_url: &str,
        request_body: &str,
    ) -> Result<(), ()>;

    /// 只撤销/释放 `targets` 中且 `generation <= up_to_generation` 的写出与活动槽。
    /// true 仅当所列角色旧代次均零写/已结束或放弃/旧槽已按身份释放；超时或不可确认 false。
    fn revoke_writes(&mut self, up_to_generation: u64, targets: &[u64], timeout_ms: u64) -> bool;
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

/// 仅内存的流式临时投影；不写入对话文件、不参与上下文。每个角色各存一份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamProjection {
    pub attempt_id: u64,
    pub text: String,
    pub state: StreamProjectionState,
}

/// 选中角色的记忆可用性；不携带任何记忆正文。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryAvailability {
    Ready,
    Unavailable,
    Unverified,
}

/// 界面渲染所需的完整投影；规则与存档才是真源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSnapshot {
    pub loading: bool,
    pub settings: SettingsState,
    pub selected_role_id: u64,
    /// 选中角色实际变化/创建选中/成功重查时递增。
    pub timeline_generation: u64,
    pub conversation: ConversationView,
    /// 只包含当前选中角色的进行中流或失败残文。
    pub stream: Option<StreamProjection>,
    pub request_revision: u64,
    pub clear_state: ClearState,
    pub clear_generation: u64,
    pub clear_current_block_reason: Option<ClearBlockReason>,
    pub clear_all_block_reason: Option<ClearBlockReason>,
    pub role_loading: bool,
    /// 全局唯一在途请求所属角色。
    pub in_flight_role_id: Option<u64>,
    pub memory_availability: MemoryAvailability,
    pub memory_revision: u64,
    pub native_revision: u64,
    pub memory_extraction_revision: u64,
    pub organizing_role_id: Option<u64>,
    pub memory_proposal_pending: bool,
}

impl ChatSnapshot {
    pub fn loading() -> Self {
        Self {
            loading: true,
            settings: SettingsState::Missing(SettingsSummary::missing_default()),
            selected_role_id: 0,
            timeline_generation: 1,
            conversation: ConversationView::Loading,
            stream: None,
            request_revision: 0,
            clear_state: ClearState::Ready,
            clear_generation: CLEAR_GENERATION_INITIAL,
            clear_current_block_reason: Some(ClearBlockReason::Loading),
            clear_all_block_reason: Some(ClearBlockReason::Loading),
            role_loading: false,
            in_flight_role_id: None,
            memory_availability: MemoryAvailability::Unavailable,
            memory_revision: 0,
            native_revision: 0,
            memory_extraction_revision: 0,
            organizing_role_id: None,
            memory_proposal_pending: false,
        }
    }

    pub fn phase(&self) -> ChatPhase {
        if self.loading
            || self.role_loading
            || matches!(self.conversation, ConversationView::Loading)
        {
            return ChatPhase::Loading;
        }
        if matches!(
            &self.settings,
            SettingsState::Unreadable | SettingsState::Newer
        ) {
            return ChatPhase::ConfigUnreadable;
        }
        if matches!(self.conversation, ConversationView::Unavailable(_)) {
            return ChatPhase::Unavailable;
        }
        if !self.settings.is_configured() {
            return ChatPhase::Unconfigured;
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

    /// 当前角色范围是否可开始清除。
    pub fn clear_available(&self) -> bool {
        self.clear_current_block_reason.is_none()
    }

    pub fn clear_block_reason(&self) -> Option<ClearBlockReason> {
        self.clear_current_block_reason
    }

    /// 非 loading/role_loading、无全局在途、非清除锁定、设置 Ok/Missing 时可用。
    pub fn settings_enabled(&self) -> bool {
        !self.loading
            && !self.role_loading
            && self.in_flight_role_id.is_none()
            && self.organizing_role_id.is_none()
            && !self.clear_state.locks_chat()
            && matches!(
                &self.settings,
                SettingsState::Ok(_) | SettingsState::Missing(_)
            )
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchRejection {
    Stale,
    Busy,
    ClearInProgress,
    UnknownRole,
    NotSaved,
    RolesUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchOutcome {
    Switched { role_id: u64 },
    Unchanged,
    Rejected(SwitchRejection),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchStep {
    Started,
    Finished(SwitchOutcome),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleSaveRejection {
    Invalid,
    Stale,
    RoleNotFound,
    NameInvalid,
    NameDuplicate,
    ServiceRequired,
    ServiceNotFound,
    ServiceDuplicate,
    KeyRequired,
    RoleTooLong,
    RoleInvalid,
    Storage,
    Busy,
    ClearInProgress,
    RolesUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleSaveOutcome {
    Saved,
    Rejected(RoleSaveRejection),
    Unverifiable,
    Newer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecheckRolesOutcome {
    Reloaded,
    Unreadable,
    Newer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileReadOutcome {
    Loaded { text: String },
    Busy,
    ClearInProgress,
    Unavailable,
    Unverifiable,
    Newer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileSaveRejection {
    TooLong,
    Invalid,
    Storage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileSaveOutcome {
    Saved,
    Rejected(ProfileSaveRejection),
    Busy,
    ClearInProgress,
    Unverifiable,
    Newer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryScopeToken {
    pub role_id: u64,
    pub timeline_generation: u64,
    pub clear_generation: u64,
    pub memory_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryOrganizeFailure {
    Invalid,
    Error(ErrorCode),
}

impl MemoryOrganizeFailure {
    pub fn message_key(self) -> &'static str {
        match self {
            MemoryOrganizeFailure::Invalid => "invalid",
            MemoryOrganizeFailure::Error(code) => code.as_wire(),
        }
    }

    pub fn reason_text(self) -> &'static str {
        match self {
            MemoryOrganizeFailure::Invalid => "整理结果无效",
            MemoryOrganizeFailure::Error(code) => code.user_message(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryView {
    pub token: MemoryScopeToken,
    pub memory_availability: MemoryAvailability,
    pub memory_revision: u64,
    pub native_revision: u64,
    pub now: String,
    pub unavailable_reason: Option<MemoryUnavailableReason>,
    pub core: Vec<MemoryEntryView>,
    pub topics: Vec<MemoryTopicView>,
    pub corrected: Vec<MemoryEntryView>,
    pub organized_turn_count: usize,
    pub remaining_turns: u32,
    pub can_organize: bool,
    pub proposal_pending: bool,
    pub organize_failure: Option<MemoryOrganizeFailure>,
    pub no_proposals_notice: bool,
    pub organizing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryViewOutcome {
    View(MemoryView),
    Stale,
    ClearInProgress,
    Busy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryDetailOutcome {
    Detail {
        token: MemoryScopeToken,
        memory_revision: u64,
        entries: Vec<MemoryEntryView>,
    },
    Stale,
    ClearInProgress,
    Busy,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryWriteRejection {
    EntryNotFound,
    EntryNotEditable,
    TextTooLong,
    EndTimeInvalid,
    Storage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryWriteOutcome {
    Updated { memory_revision: u64 },
    Rejected(MemoryWriteRejection),
    Stale,
    ClearInProgress,
    Busy,
    ProposalPending,
    Unavailable,
    Unverified,
    PendingVerification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryResolution {
    Saved,
    NotSaved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryRecheckOutcome {
    Rechecked {
        memory_availability: MemoryAvailability,
        memory_revision: u64,
        native_revision: u64,
        resolution: Option<MemoryResolution>,
    },
    Stale,
    ClearInProgress,
    Busy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryOrganizePreview {
    pub preview_id: u64,
    pub role_id: u64,
    pub timeline_generation: u64,
    pub clear_generation: u64,
    pub memory_revision: u64,
    pub service_category: ServiceCategory,
    pub model: String,
    pub base_url: String,
    pub turns: Vec<u64>,
    pub first_turn: u64,
    pub last_turn: u64,
    pub turn_count: u32,
    pub remaining_turns: u32,
    pub request_body: String,
    pub composition: OrganizeComposition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryOrganizePreviewOutcome {
    Preview(MemoryOrganizePreview),
    NoTurns,
    TooLarge,
    NotConfigured,
    Unavailable,
    Unverified,
    ProposalPending,
    Stale,
    ClearInProgress,
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryOrganizeStartRejection {
    Stale,
    Busy,
    ClearInProgress,
    ProposalPending,
    NotConfigured,
    Unavailable,
    Unverified,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryOrganizeStartOutcome {
    Started { request_id: u64 },
    Rejected(MemoryOrganizeStartRejection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryProposalItemOp {
    Add,
    Change,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryProposalOldEntry {
    pub id: String,
    pub title: String,
    pub time: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryProposalEntryView {
    pub title: String,
    pub body: String,
    pub kind: MemoryKind,
    pub time: String,
    pub participants: Vec<String>,
    pub tags: Vec<String>,
    pub source_turns: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryProposalItemView {
    pub index: usize,
    pub op: MemoryProposalItemOp,
    pub old_entry: Option<MemoryProposalOldEntry>,
    pub entry: MemoryProposalEntryView,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryProposalView {
    pub token: MemoryScopeToken,
    pub role_id: u64,
    pub timeline_generation: u64,
    pub clear_generation: u64,
    pub memory_revision: u64,
    pub base_memory_revision: u64,
    pub request_id: u64,
    pub turns: Vec<u64>,
    pub first_turn: u64,
    pub last_turn: u64,
    pub count: u32,
    pub remaining_turns: u32,
    pub service_category: ServiceCategory,
    pub model: String,
    pub request_body: String,
    pub composition: OrganizeComposition,
    pub items: Vec<MemoryProposalItemView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryProposalOutcome {
    Proposal(MemoryProposalView),
    None,
    Stale,
    ClearInProgress,
    Busy,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryProposalSaveRejection {
    NothingSelected,
    Stale,
    Storage,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryProposalSaveOutcome {
    Saved { memory_revision: u64 },
    Rejected(MemoryProposalSaveRejection),
    Stale,
    ClearInProgress,
    Busy,
    ProposalMissing,
    Unavailable,
    Unverified,
    PendingVerification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryProposalDiscardOutcome {
    Discarded,
    Stale,
    ClearInProgress,
    Busy,
    None,
}

#[derive(Debug, Clone)]
struct RoleState {
    loaded: bool,
    conversation: Option<Conversation>,
    unavailable: Option<UnavailableReason>,
    corrupted: bool,
    stream: Option<StreamProjection>,
    memory: MemoryRoleState,
}

#[derive(Debug, Clone)]
struct MemoryRoleState {
    availability: MemoryAvailability,
    snapshot: Option<MemorySnapshot>,
    reason: Option<MemoryUnavailableReason>,
    memory_revision: u64,
    native_revision: u64,
}

impl MemoryRoleState {
    fn ready(snapshot: MemorySnapshot) -> Self {
        Self {
            availability: MemoryAvailability::Ready,
            memory_revision: snapshot.memory_revision,
            native_revision: snapshot.native_revision,
            snapshot: Some(snapshot),
            reason: None,
        }
    }

    fn unavailable(reason: MemoryUnavailableReason) -> Self {
        Self {
            availability: MemoryAvailability::Unavailable,
            snapshot: None,
            reason: Some(reason),
            memory_revision: 0,
            native_revision: 0,
        }
    }

    fn unverified(memory_revision: u64, native_revision: u64) -> Self {
        Self {
            availability: MemoryAvailability::Unverified,
            snapshot: None,
            reason: None,
            memory_revision,
            native_revision,
        }
    }
}

impl RoleState {
    fn empty() -> Self {
        Self {
            loaded: true,
            conversation: Some(Conversation::new()),
            unavailable: None,
            corrupted: false,
            stream: None,
            memory: MemoryRoleState::ready(MemorySnapshot::empty()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveRequest {
    request_id: RequestId,
    role_id: u64,
    attempt_id: u64,
}

#[derive(Debug, Clone)]
struct LockedRequest {
    config: RequestConfig,
    reasoning_effort: Option<protocol::ReasoningEffort>,
    stream_enabled: bool,
    role_prompt: String,
    profile: String,
}

/// #33 接入 seam：当前角色已确认的原生记忆快照与转交投影。
/// #32 只读取这里给出的投影；转交存储与校验由 #33 在后续扩展，
/// 扩展时保持 select/protocol/RequestContent 语义不变。
struct SelectionMemory<'a> {
    native: Option<&'a MemorySnapshot>,
    transfers: Vec<TransferProjection<'a>>,
}

#[derive(Debug, Clone)]
struct PreviewCache {
    preview: MemoryOrganizePreview,
    service_id: u64,
    credential_version: u64,
    endpoint_url: String,
    role_name: String,
    batch: Vec<OrganizeTurn>,
    now: String,
}

#[derive(Debug, Clone)]
struct ActiveOrganize {
    request_id: RequestId,
    role_id: u64,
    role_name: String,
    preview: MemoryOrganizePreview,
    batch: Vec<OrganizeTurn>,
}

#[derive(Debug, Clone)]
struct PendingProposal {
    base_memory_revision: u64,
    request_id: u64,
    turns: Vec<u64>,
    remaining_turns: u32,
    request_body: String,
    composition: OrganizeComposition,
    proposals: Vec<MemoryProposalDraft>,
    anchors: BTreeMap<u64, Vec<SourceRef>>,
    service_category: ServiceCategory,
    model: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemoryResolutionOperation {
    Correction,
    ProposalSave,
}

#[derive(Debug, Clone, Copy)]
struct PendingMemoryResolution {
    role_id: u64,
    base_revision: u64,
    expected_revision: u64,
    operation: MemoryResolutionOperation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemoryAccessError {
    Stale,
    ClearInProgress,
    Busy,
}

#[derive(Debug, Clone)]
struct OrganizeTarget {
    role_id: u64,
    role_name: String,
    model: String,
    service_id: u64,
    credential_version: u64,
    base_url: String,
    endpoint_url: String,
    service_category: ServiceCategory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrganizeTargetError {
    NotConfigured,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemoryCommitOutcome {
    Committed { memory_revision: u64 },
    RejectedStorage,
    PendingVerification,
}

pub struct ChatController {
    store: Store,
    memory_store: MemoryStore,
    settings: Box<dyn SettingsGateway>,
    transport: Box<dyn TransportGateway>,
    settings_state: SettingsState,
    loaded: bool,
    selected_role_id: u64,
    timeline_generation: u64,
    roles: HashMap<u64, RoleState>,
    role_loading: bool,
    pending_switch_target: Option<u64>,
    requests: RequestLog,
    active_request: Option<ActiveRequest>,
    stream_parser: Option<StreamAccumulator>,
    attempt_stream: bool,
    clear_state: ClearState,
    clear_generation: u64,
    clear_committed: bool,
    clear_start_uncertain: bool,
    clear_epoch_counted: bool,
    pending_clear_action: Option<ClearAction>,
    clear_scope: Option<ClearScope>,
    clear_files_confirmed: bool,
    role_clear_blocks: HashMap<u64, Option<ClearBlockReason>>,
    memory_extractions: MemoryExtractionLog,
    active_organize: Option<ActiveOrganize>,
    pending_organize_preview: HashMap<u64, PreviewCache>,
    proposals: HashMap<u64, PendingProposal>,
    organize_failure: HashMap<u64, MemoryOrganizeFailure>,
    organize_no_proposals: HashSet<u64>,
    pending_memory_resolution: Option<PendingMemoryResolution>,
    next_preview_id: u64,
}

impl ChatController {
    pub fn new(
        store: Store,
        memory_store: MemoryStore,
        settings: Box<dyn SettingsGateway>,
        transport: Box<dyn TransportGateway>,
    ) -> Self {
        Self {
            store,
            memory_store,
            settings,
            transport,
            settings_state: SettingsState::Missing(SettingsSummary::missing_default()),
            loaded: false,
            selected_role_id: 0,
            timeline_generation: 1,
            roles: HashMap::new(),
            role_loading: false,
            pending_switch_target: None,
            requests: RequestLog::new(),
            active_request: None,
            stream_parser: None,
            attempt_stream: false,
            clear_state: ClearState::Ready,
            clear_generation: CLEAR_GENERATION_INITIAL,
            clear_committed: false,
            clear_start_uncertain: false,
            clear_epoch_counted: false,
            pending_clear_action: None,
            clear_scope: None,
            clear_files_confirmed: false,
            role_clear_blocks: HashMap::new(),
            memory_extractions: MemoryExtractionLog::new(),
            active_organize: None,
            pending_organize_preview: HashMap::new(),
            proposals: HashMap::new(),
            organize_failure: HashMap::new(),
            organize_no_proposals: HashSet::new(),
            pending_memory_resolution: None,
            next_preview_id: 0,
        }
    }

    /// 启动：先检查清除标记（不读设置）→ 标记恢复或读取设置与校验目录 → 只加载选中角色历史。
    pub fn load(&mut self) -> ChatSnapshot {
        if self.loaded {
            return self.snapshot();
        }
        self.loaded = true;
        match self.store.check_clear_marker() {
            ClearMarkerState::Present(scope) => {
                self.settings_state = SettingsState::Unreadable;
                self.roles.clear();
                self.role_clear_blocks.clear();
                self.clear_generation += 1;
                self.clear_epoch_counted = true;
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.clear_state = ClearState::Clearing;
                self.clear_scope = Some(scope.clone());
                self.clear_files_confirmed = false;
                let _ = self.run_committed_clear(&scope);
            }
            ClearMarkerState::Unknown => {
                self.settings_state = SettingsState::Unreadable;
                self.roles.clear();
                self.role_clear_blocks.clear();
                self.clear_state = ClearState::PendingVerification;
                self.clear_scope = None;
                self.clear_committed = false;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = false;
            }
            ClearMarkerState::Absent => {
                self.clear_state = ClearState::Ready;
                self.reload_settings_and_selected_role(false);
            }
        }
        self.loaded = true;
        self.snapshot()
    }

    pub fn snapshot(&self) -> ChatSnapshot {
        let loading = !self.loaded;
        let role_loading = self.role_loading;
        let clear_locks = self.clear_state.locks_chat();
        let settings_anomaly = matches!(
            self.settings_state,
            SettingsState::Unreadable | SettingsState::Newer
        );
        let selected = self.roles.get(&self.selected_role_id);
        let conversation = if loading || role_loading {
            ConversationView::Loading
        } else if clear_locks {
            ConversationView::Ready {
                conversation: Conversation::new(),
                corrupted: false,
            }
        } else if matches!(self.settings_state, SettingsState::Unreadable) {
            ConversationView::Unavailable(UnavailableReason::Storage)
        } else if self.settings_state.is_newer() {
            ConversationView::Unavailable(UnavailableReason::UnsupportedVersion)
        } else if let Some(state) = selected {
            if let Some(conversation) = &state.conversation {
                ConversationView::Ready {
                    conversation: conversation.clone(),
                    corrupted: state.corrupted,
                }
            } else {
                ConversationView::Unavailable(
                    state.unavailable.unwrap_or(UnavailableReason::Storage),
                )
            }
        } else {
            ConversationView::Unavailable(UnavailableReason::Storage)
        };
        let stream = if loading || role_loading || clear_locks || settings_anomaly {
            None
        } else {
            selected.and_then(|state| state.stream.clone())
        };
        let memory = selected.map(|state| &state.memory);
        let memory_availability = memory
            .map(|memory| memory.availability)
            .unwrap_or(MemoryAvailability::Unavailable);
        let memory_revision = memory.map_or(0, |memory| memory.memory_revision);
        let native_revision = memory.map_or(0, |memory| memory.native_revision);
        let memory_proposal_pending =
            self.proposals
                .get(&self.selected_role_id)
                .is_some_and(|proposal| {
                    memory
                        .and_then(|memory| memory.snapshot.as_ref())
                        .is_some_and(|snapshot| {
                            snapshot.memory_revision == proposal.base_memory_revision
                        })
                });
        ChatSnapshot {
            loading,
            settings: self.settings_state.clone(),
            selected_role_id: self.selected_role_id,
            timeline_generation: self.timeline_generation,
            conversation,
            stream,
            request_revision: self
                .requests
                .revision(TimelineId::new(self.selected_role_id)),
            clear_state: self.clear_state,
            clear_generation: self.clear_generation,
            clear_current_block_reason: self.compute_clear_current_block_reason(),
            clear_all_block_reason: self.compute_clear_all_block_reason(),
            role_loading,
            in_flight_role_id: self.active_request.as_ref().map(|active| active.role_id),
            memory_availability,
            memory_revision,
            native_revision,
            memory_extraction_revision: self.memory_extractions.revision(self.selected_role_id),
            organizing_role_id: self.active_organize.as_ref().map(|active| active.role_id),
            memory_proposal_pending,
        }
    }

    pub fn timeline_generation(&self) -> u64 {
        self.timeline_generation
    }

    pub fn request_revision(&self) -> u64 {
        self.requests
            .revision(TimelineId::new(self.selected_role_id))
    }

    pub fn clear_generation(&self) -> u64 {
        self.clear_generation
    }

    pub fn clear_state(&self) -> ClearState {
        self.clear_state
    }

    pub fn current_request_id(&self) -> Option<RequestId> {
        self.active_request.map(|active| active.request_id)
    }

    pub fn request_scope_token(&self) -> RequestScopeToken {
        RequestScopeToken {
            role_id: self.selected_role_id,
            timeline_generation: self.timeline_generation,
            clear_generation: self.clear_generation,
        }
    }

    fn selected_query_ready(&self) -> bool {
        if !self.loaded || self.role_loading || self.clear_state.locks_chat() {
            return false;
        }
        if !matches!(
            self.settings_state,
            SettingsState::Ok(_) | SettingsState::Missing(_)
        ) {
            return false;
        }
        self.roles.get(&self.selected_role_id).is_some_and(|state| {
            state.loaded && state.conversation.is_some() && state.unavailable.is_none()
        })
    }

    /// 兼容旧查询：当前选中角色的最近请求摘要。
    pub fn request_list(&self) -> RequestList {
        if !self.selected_query_ready() {
            return RequestList {
                has_evicted: false,
                entries: Vec::new(),
            };
        }
        self.requests.list(TimelineId::new(self.selected_role_id))
    }

    /// 兼容旧查询：当前选中角色某条请求详情。
    pub fn request_detail(&self, id: u64) -> Option<&RequestRecord> {
        if !self.selected_query_ready() {
            return None;
        }
        self.requests
            .detail(TimelineId::new(self.selected_role_id), RequestId::new(id))
    }

    pub fn request_list_view(&self, token: RequestScopeToken) -> RequestListView {
        let current = self.request_scope_token();
        let list = if token == current {
            self.request_list()
        } else {
            RequestList {
                has_evicted: false,
                entries: Vec::new(),
            }
        };
        RequestListView {
            token: current,
            list,
        }
    }

    pub fn request_detail_view(&self, id: u64, token: RequestScopeToken) -> RequestDetailView {
        let current = self.request_scope_token();
        let record = if token == current {
            self.request_detail(id).cloned()
        } else {
            None
        };
        RequestDetailView {
            token: current,
            id,
            record,
        }
    }

    fn validate_role_dirs_for(&self, summary: &SettingsSummary) -> Result<(), ()> {
        let dirs = self.store.list_role_dirs()?;
        if dirs
            .iter()
            .any(|id| !summary.roles.iter().any(|role| role.id == *id))
        {
            return Err(());
        }
        Ok(())
    }

    fn apply_settings_state(&mut self, state: SettingsState) -> bool {
        self.pending_organize_preview.clear();
        match state {
            SettingsState::Ok(_) | SettingsState::Missing(_) => {
                let valid = state
                    .summary()
                    .is_some_and(|summary| self.validate_role_dirs_for(summary).is_ok());
                if !valid {
                    self.settings_state = SettingsState::Unreadable;
                    self.role_clear_blocks.clear();
                    return false;
                }
                self.settings_state = state;
                self.refresh_clear_blocks();
                true
            }
            SettingsState::Unreadable => {
                self.settings_state = SettingsState::Unreadable;
                self.role_clear_blocks.clear();
                false
            }
            SettingsState::Newer => {
                self.settings_state = SettingsState::Newer;
                self.role_clear_blocks.clear();
                false
            }
        }
    }

    fn set_settings_anomaly(&mut self, state: SettingsState) {
        self.pending_organize_preview.clear();
        self.settings_state = state;
        self.role_clear_blocks.clear();
        self.role_loading = false;
    }

    fn refresh_clear_blocks(&mut self) {
        let ids: Vec<u64> = self
            .settings_state
            .summary()
            .map(|summary| summary.roles.iter().map(|role| role.id).collect())
            .unwrap_or_default();
        let mut blocks = HashMap::new();
        for id in ids {
            let chat_block = self.store.role_clear_block(id);
            let mut memory_block = self.memory_store.role_clear_block(id);
            if self
                .roles
                .get(&id)
                .is_some_and(|state| state.memory.availability == MemoryAvailability::Unverified)
            {
                memory_block = Some(ClearBlockReason::Storage);
            }
            blocks.insert(id, merge_clear_blocks(chat_block, memory_block));
        }
        self.role_clear_blocks = blocks;
    }

    fn load_memory_state(&self, role_id: u64) -> MemoryRoleState {
        match self.memory_store.load(role_id) {
            MemoryLoad::Ready(snapshot) => MemoryRoleState::ready(snapshot),
            MemoryLoad::Unavailable(reason) => MemoryRoleState::unavailable(reason),
        }
    }

    fn reload_memory_state(&mut self, role_id: u64) {
        let state = self.load_memory_state(role_id);
        if let Some(role) = self.roles.get_mut(&role_id) {
            role.memory = state;
        }
    }

    fn invalidate_role_ephemera(&mut self, role_id: u64) {
        self.memory_extractions.invalidate_timeline(role_id);
        self.proposals.remove(&role_id);
        self.organize_failure.remove(&role_id);
        self.organize_no_proposals.remove(&role_id);
        self.pending_organize_preview.remove(&role_id);
        if self
            .pending_memory_resolution
            .is_some_and(|pending| pending.role_id == role_id)
        {
            self.pending_memory_resolution = None;
        }
        if self
            .active_organize
            .as_ref()
            .is_some_and(|active| active.role_id == role_id)
        {
            self.active_organize = None;
        }
    }

    fn load_role_state(&mut self, role_id: u64) {
        let memory = self.load_memory_state(role_id);
        match self.store.load_role(role_id) {
            LoadOutcome::Loaded {
                conversation,
                corrupted,
            } => {
                if corrupted {
                    self.requests.invalidate_timeline(TimelineId::new(role_id));
                    self.invalidate_role_ephemera(role_id);
                }
                self.roles.insert(
                    role_id,
                    RoleState {
                        loaded: true,
                        conversation: Some(conversation),
                        unavailable: None,
                        corrupted,
                        stream: None,
                        memory,
                    },
                );
            }
            LoadOutcome::Unavailable(reason) => {
                if matches!(reason, UnavailableReason::CorruptNotPreserved) {
                    self.requests.invalidate_timeline(TimelineId::new(role_id));
                    self.invalidate_role_ephemera(role_id);
                }
                self.roles.insert(
                    role_id,
                    RoleState {
                        loaded: true,
                        conversation: None,
                        unavailable: Some(reason),
                        corrupted: false,
                        stream: None,
                        memory,
                    },
                );
            }
        }
    }

    fn reload_settings_and_selected_role(&mut self, bump_timeline: bool) -> bool {
        let state = self.settings.summary();
        if !self.apply_settings_state(state) {
            self.role_loading = false;
            return false;
        }
        let selected = self.settings_state.selected_role_id();
        let active_role = self.active_request.as_ref().map(|active| active.role_id);
        let organize_role = self.active_organize.as_ref().map(|active| active.role_id);
        let mut preserved: HashMap<u64, RoleState> = HashMap::new();
        for role in [active_role, organize_role].into_iter().flatten() {
            if let Some(state) = self.roles.remove(&role) {
                preserved.insert(role, state);
            }
        }
        self.roles.clear();
        for (role, state) in preserved {
            self.roles.insert(role, state);
        }
        self.selected_role_id = selected;
        if self.roles.contains_key(&selected) {
            // 保留在途/已载入角色的 live 状态，不用磁盘覆盖。
        } else {
            self.roles.remove(&selected);
            self.load_role_state(selected);
        }
        self.pending_organize_preview.clear();
        if bump_timeline {
            self.timeline_generation += 1;
        }
        self.refresh_clear_blocks();
        true
    }

    fn adopt_selected_from_settings(&mut self) {
        let selected = self.settings_state.selected_role_id();
        if selected != self.selected_role_id {
            self.selected_role_id = selected;
            self.timeline_generation += 1;
            if !self.roles.get(&selected).is_some_and(|state| state.loaded) {
                self.roles.remove(&selected);
                self.load_role_state(selected);
            } else {
                self.reload_memory_state(selected);
            }
            self.pending_organize_preview.clear();
        }
    }

    fn compute_clear_current_block_reason(&self) -> Option<ClearBlockReason> {
        if !self.loaded || self.role_loading {
            return Some(ClearBlockReason::Loading);
        }
        if self.clear_state.locks_chat() {
            return Some(ClearBlockReason::InProgress);
        }
        match self.settings_state {
            SettingsState::Unreadable => return Some(ClearBlockReason::Storage),
            SettingsState::Newer => return Some(ClearBlockReason::UnsupportedVersion),
            _ => {}
        }
        self.role_clear_blocks
            .get(&self.selected_role_id)
            .copied()
            .flatten()
    }

    fn compute_clear_all_block_reason(&self) -> Option<ClearBlockReason> {
        if !self.loaded || self.role_loading {
            return Some(ClearBlockReason::Loading);
        }
        if self.clear_state.locks_chat() {
            return Some(ClearBlockReason::InProgress);
        }
        match self.settings_state {
            SettingsState::Unreadable => return Some(ClearBlockReason::Storage),
            SettingsState::Newer => return Some(ClearBlockReason::UnsupportedVersion),
            _ => {}
        }
        let mut unsupported = false;
        let mut storage = false;
        for block in self.role_clear_blocks.values().flatten() {
            match block {
                ClearBlockReason::UnsupportedVersion => unsupported = true,
                ClearBlockReason::Storage => storage = true,
                ClearBlockReason::Loading | ClearBlockReason::InProgress => {}
            }
        }
        if unsupported {
            Some(ClearBlockReason::UnsupportedVersion)
        } else if storage {
            Some(ClearBlockReason::Storage)
        } else {
            None
        }
    }

    fn role_save_rejection(error: SaveSettingsError) -> Option<RoleSaveRejection> {
        Some(match error {
            SaveSettingsError::Invalid => RoleSaveRejection::Invalid,
            SaveSettingsError::Stale => RoleSaveRejection::Stale,
            SaveSettingsError::RoleNotFound => RoleSaveRejection::RoleNotFound,
            SaveSettingsError::NameInvalid => RoleSaveRejection::NameInvalid,
            SaveSettingsError::NameDuplicate => RoleSaveRejection::NameDuplicate,
            SaveSettingsError::ServiceRequired => RoleSaveRejection::ServiceRequired,
            SaveSettingsError::ServiceNotFound => RoleSaveRejection::ServiceNotFound,
            SaveSettingsError::ServiceDuplicate => RoleSaveRejection::ServiceDuplicate,
            SaveSettingsError::KeyRequired => RoleSaveRejection::KeyRequired,
            SaveSettingsError::RoleTooLong => RoleSaveRejection::RoleTooLong,
            SaveSettingsError::RoleInvalid => RoleSaveRejection::RoleInvalid,
            SaveSettingsError::Storage => RoleSaveRejection::Storage,
            SaveSettingsError::Unknown
            | SaveSettingsError::Unreadable
            | SaveSettingsError::Newer => return None,
        })
    }

    pub fn request_save_role(&mut self, draft: RoleSaveDraft) -> RoleSaveOutcome {
        if !self.loaded {
            return RoleSaveOutcome::Rejected(RoleSaveRejection::Busy);
        }
        if self.clear_state.locks_chat() {
            return RoleSaveOutcome::Rejected(RoleSaveRejection::ClearInProgress);
        }
        if self.role_loading || self.active_request.is_some() || self.active_organize.is_some() {
            return RoleSaveOutcome::Rejected(RoleSaveRejection::Busy);
        }
        if matches!(
            self.settings_state,
            SettingsState::Unreadable | SettingsState::Newer
        ) {
            return RoleSaveOutcome::Rejected(RoleSaveRejection::RolesUnavailable);
        }
        let json = match protocol::save_role_request_json(&self.settings_state, &draft) {
            Ok(json) => json,
            Err(error) => return self.handle_save_error(error, &draft),
        };
        match self.settings.save(&json) {
            Ok(state) => self.finish_save_success(state, &draft),
            Err(error) => self.handle_save_error(error, &draft),
        }
    }

    fn finish_save_success(
        &mut self,
        state: SettingsState,
        draft: &RoleSaveDraft,
    ) -> RoleSaveOutcome {
        let was_create = draft.role_id.is_none();
        if !self.apply_settings_state(state) {
            return if self.settings_state.is_newer() {
                RoleSaveOutcome::Newer
            } else {
                RoleSaveOutcome::Unverifiable
            };
        }
        if was_create {
            let selected = self.settings_state.selected_role_id();
            self.selected_role_id = selected;
            self.timeline_generation += 1;
            self.roles.insert(selected, RoleState::empty());
            self.reload_memory_state(selected);
            self.requests.invalidate_timeline(TimelineId::new(selected));
        } else {
            self.adopt_selected_from_settings();
        }
        self.refresh_clear_blocks();
        RoleSaveOutcome::Saved
    }

    fn handle_save_error(
        &mut self,
        error: SaveSettingsError,
        draft: &RoleSaveDraft,
    ) -> RoleSaveOutcome {
        match error {
            SaveSettingsError::Unknown => {
                let state = self.settings.recheck();
                match state {
                    SettingsState::Ok(_) | SettingsState::Missing(_) => {
                        let version = state
                            .summary()
                            .map(|summary| summary.settings_version)
                            .unwrap_or(0);
                        if version > draft.expected_settings_version {
                            self.finish_save_success(state, draft)
                        } else {
                            if !self.apply_settings_state(state) {
                                return if self.settings_state.is_newer() {
                                    RoleSaveOutcome::Newer
                                } else {
                                    RoleSaveOutcome::Unverifiable
                                };
                            }
                            self.adopt_selected_from_settings();
                            RoleSaveOutcome::Rejected(RoleSaveRejection::Storage)
                        }
                    }
                    SettingsState::Unreadable => {
                        self.set_settings_anomaly(SettingsState::Unreadable);
                        RoleSaveOutcome::Unverifiable
                    }
                    SettingsState::Newer => {
                        self.set_settings_anomaly(SettingsState::Newer);
                        RoleSaveOutcome::Newer
                    }
                }
            }
            SaveSettingsError::Unreadable => {
                self.set_settings_anomaly(SettingsState::Unreadable);
                RoleSaveOutcome::Unverifiable
            }
            SaveSettingsError::Newer => {
                self.set_settings_anomaly(SettingsState::Newer);
                RoleSaveOutcome::Newer
            }
            other => RoleSaveOutcome::Rejected(
                Self::role_save_rejection(other).unwrap_or(RoleSaveRejection::Storage),
            ),
        }
    }

    pub fn switch_begin(
        &mut self,
        target: u64,
        timeline_generation: u64,
        clear_generation: u64,
    ) -> SwitchStep {
        if !self.loaded {
            return SwitchStep::Finished(SwitchOutcome::Rejected(SwitchRejection::Busy));
        }
        if matches!(
            self.settings_state,
            SettingsState::Unreadable | SettingsState::Newer
        ) {
            return SwitchStep::Finished(SwitchOutcome::Rejected(
                SwitchRejection::RolesUnavailable,
            ));
        }
        if self.settings_state.role(target).is_none() {
            return SwitchStep::Finished(SwitchOutcome::Rejected(SwitchRejection::UnknownRole));
        }
        if timeline_generation != self.timeline_generation
            || clear_generation != self.clear_generation
        {
            return SwitchStep::Finished(SwitchOutcome::Rejected(SwitchRejection::Stale));
        }
        if self.clear_state.locks_chat() {
            return SwitchStep::Finished(SwitchOutcome::Rejected(SwitchRejection::ClearInProgress));
        }
        if self.role_loading {
            return SwitchStep::Finished(SwitchOutcome::Rejected(SwitchRejection::Busy));
        }
        if target == self.selected_role_id {
            return SwitchStep::Finished(SwitchOutcome::Unchanged);
        }
        self.role_loading = true;
        self.pending_switch_target = Some(target);
        SwitchStep::Started
    }

    pub fn switch_continue(&mut self) -> SwitchOutcome {
        let Some(target) = self.pending_switch_target.take() else {
            self.role_loading = false;
            return SwitchOutcome::Rejected(SwitchRejection::Busy);
        };
        let version = self
            .settings_state
            .summary()
            .map(|summary| summary.settings_version)
            .unwrap_or(0);
        let previous = self.selected_role_id;
        match self.settings.select_role(target, version) {
            Ok(state) => self.finish_switch_success(state, target),
            Err(error) => self.handle_switch_error(error, target, previous),
        }
    }

    pub fn switch_role(
        &mut self,
        target: u64,
        timeline_generation: u64,
        clear_generation: u64,
    ) -> SwitchOutcome {
        match self.switch_begin(target, timeline_generation, clear_generation) {
            SwitchStep::Finished(outcome) => outcome,
            SwitchStep::Started => self.switch_continue(),
        }
    }

    fn finish_switch_success(&mut self, state: SettingsState, target: u64) -> SwitchOutcome {
        if !self.apply_settings_state(state) {
            self.role_loading = false;
            return SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable);
        }
        if self.settings_state.selected_role_id() != target {
            self.role_loading = false;
            return SwitchOutcome::Rejected(SwitchRejection::NotSaved);
        }
        self.selected_role_id = target;
        if !self.roles.get(&target).is_some_and(|state| state.loaded) {
            self.roles.remove(&target);
            self.load_role_state(target);
        } else {
            self.reload_memory_state(target);
        }
        self.timeline_generation += 1;
        self.role_loading = false;
        self.pending_organize_preview.clear();
        self.refresh_clear_blocks();
        SwitchOutcome::Switched { role_id: target }
    }

    fn handle_switch_error(
        &mut self,
        error: SaveSettingsError,
        target: u64,
        previous: u64,
    ) -> SwitchOutcome {
        self.role_loading = false;
        match error {
            SaveSettingsError::Stale => SwitchOutcome::Rejected(SwitchRejection::Stale),
            SaveSettingsError::RoleNotFound => {
                SwitchOutcome::Rejected(SwitchRejection::UnknownRole)
            }
            SaveSettingsError::Storage => SwitchOutcome::Rejected(SwitchRejection::NotSaved),
            SaveSettingsError::Unknown => {
                let state = self.settings.recheck();
                match state {
                    SettingsState::Ok(_) | SettingsState::Missing(_) => {
                        let selected = state
                            .summary()
                            .map(|summary| summary.selected_role_id)
                            .unwrap_or(0);
                        if selected == target {
                            self.finish_switch_success(state, target)
                        } else {
                            if !self.apply_settings_state(state) {
                                return SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable);
                            }
                            if selected == previous {
                                SwitchOutcome::Rejected(SwitchRejection::NotSaved)
                            } else {
                                self.adopt_selected_from_settings();
                                SwitchOutcome::Rejected(SwitchRejection::Stale)
                            }
                        }
                    }
                    SettingsState::Unreadable => {
                        self.set_settings_anomaly(SettingsState::Unreadable);
                        SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable)
                    }
                    SettingsState::Newer => {
                        self.set_settings_anomaly(SettingsState::Newer);
                        SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable)
                    }
                }
            }
            SaveSettingsError::Unreadable => {
                self.set_settings_anomaly(SettingsState::Unreadable);
                SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable)
            }
            SaveSettingsError::Newer => {
                self.set_settings_anomaly(SettingsState::Newer);
                SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable)
            }
            _ => SwitchOutcome::Rejected(SwitchRejection::NotSaved),
        }
    }

    pub fn request_recheck_roles(&mut self) -> RecheckRolesOutcome {
        if !self.loaded || self.role_loading || self.clear_state.locks_chat() {
            return if self.settings_state.is_newer() {
                RecheckRolesOutcome::Newer
            } else {
                RecheckRolesOutcome::Unreadable
            };
        }
        let state = self.settings.recheck();
        match &state {
            SettingsState::Newer => {
                self.set_settings_anomaly(SettingsState::Newer);
                RecheckRolesOutcome::Newer
            }
            SettingsState::Unreadable => {
                self.set_settings_anomaly(SettingsState::Unreadable);
                RecheckRolesOutcome::Unreadable
            }
            SettingsState::Ok(_) | SettingsState::Missing(_) => {
                if !self.apply_settings_state(state) {
                    return if self.settings_state.is_newer() {
                        RecheckRolesOutcome::Newer
                    } else {
                        RecheckRolesOutcome::Unreadable
                    };
                }
                let selected = self.settings_state.selected_role_id();
                let active_role = self.active_request.as_ref().map(|active| active.role_id);
                let organize_role = self.active_organize.as_ref().map(|active| active.role_id);
                let mut preserved: HashMap<u64, RoleState> = HashMap::new();
                for role in [active_role, organize_role].into_iter().flatten() {
                    if let Some(state) = self.roles.remove(&role) {
                        preserved.insert(role, state);
                    }
                }
                self.roles.clear();
                for (role, mut state) in preserved {
                    state.memory = self.load_memory_state(role);
                    self.roles.insert(role, state);
                }
                self.selected_role_id = selected;
                if self.roles.contains_key(&selected) {
                    // 目标即在途角色：保留 live 状态，不重读覆盖。
                } else {
                    self.roles.remove(&selected);
                    self.load_role_state(selected);
                }
                self.timeline_generation += 1;
                self.pending_organize_preview.clear();
                self.refresh_clear_blocks();
                RecheckRolesOutcome::Reloaded
            }
        }
    }

    pub fn request_profile(&mut self) -> ProfileReadOutcome {
        if !self.loaded {
            return ProfileReadOutcome::Unavailable;
        }
        if self.role_loading {
            return ProfileReadOutcome::Busy;
        }
        if self.clear_state.locks_chat() {
            return ProfileReadOutcome::ClearInProgress;
        }
        if self.active_request.is_some() {
            return ProfileReadOutcome::Busy;
        }
        if self.active_organize.is_some() {
            return ProfileReadOutcome::Busy;
        }
        match self.settings_state {
            SettingsState::Unreadable => return ProfileReadOutcome::Unverifiable,
            SettingsState::Newer => return ProfileReadOutcome::Newer,
            SettingsState::Ok(_) | SettingsState::Missing(_) => {}
        }
        match self.settings.read_profile() {
            ProfileRead::Text(text) => ProfileReadOutcome::Loaded { text },
            ProfileRead::Unreadable | ProfileRead::Newer => {
                let state = self.settings.recheck();
                match state {
                    SettingsState::Ok(_) | SettingsState::Missing(_) => {
                        if !self.apply_settings_state(state) {
                            return if self.settings_state.is_newer() {
                                ProfileReadOutcome::Newer
                            } else {
                                ProfileReadOutcome::Unverifiable
                            };
                        }
                        match self.settings.read_profile() {
                            ProfileRead::Text(text) => ProfileReadOutcome::Loaded { text },
                            ProfileRead::Unreadable => {
                                self.set_settings_anomaly(SettingsState::Unreadable);
                                ProfileReadOutcome::Unverifiable
                            }
                            ProfileRead::Newer => {
                                self.set_settings_anomaly(SettingsState::Newer);
                                ProfileReadOutcome::Newer
                            }
                        }
                    }
                    SettingsState::Unreadable => {
                        self.set_settings_anomaly(SettingsState::Unreadable);
                        ProfileReadOutcome::Unverifiable
                    }
                    SettingsState::Newer => {
                        self.set_settings_anomaly(SettingsState::Newer);
                        ProfileReadOutcome::Newer
                    }
                }
            }
        }
    }

    pub fn request_save_profile(&mut self, text: String) -> ProfileSaveOutcome {
        if !self.loaded {
            return ProfileSaveOutcome::Busy;
        }
        if self.role_loading {
            return ProfileSaveOutcome::Busy;
        }
        if self.clear_state.locks_chat() {
            return ProfileSaveOutcome::ClearInProgress;
        }
        if self.active_request.is_some() {
            return ProfileSaveOutcome::Busy;
        }
        if self.active_organize.is_some() {
            return ProfileSaveOutcome::Busy;
        }
        match self.settings_state {
            SettingsState::Unreadable => return ProfileSaveOutcome::Unverifiable,
            SettingsState::Newer => return ProfileSaveOutcome::Newer,
            SettingsState::Ok(_) | SettingsState::Missing(_) => {}
        }
        let normalized = match protocol::normalize_profile(&text) {
            Ok(normalized) => normalized,
            Err(ProfileError::TooLong) => {
                return ProfileSaveOutcome::Rejected(ProfileSaveRejection::TooLong)
            }
            Err(ProfileError::Invalid) => {
                return ProfileSaveOutcome::Rejected(ProfileSaveRejection::Invalid)
            }
        };
        match self.settings.save_profile(&normalized) {
            Ok(state) => {
                if !self.apply_settings_state(state) {
                    return if self.settings_state.is_newer() {
                        ProfileSaveOutcome::Newer
                    } else {
                        ProfileSaveOutcome::Unverifiable
                    };
                }
                ProfileSaveOutcome::Saved
            }
            Err(SaveProfileError::TooLong) => {
                ProfileSaveOutcome::Rejected(ProfileSaveRejection::TooLong)
            }
            Err(SaveProfileError::Invalid) => {
                ProfileSaveOutcome::Rejected(ProfileSaveRejection::Invalid)
            }
            Err(SaveProfileError::Storage) => {
                ProfileSaveOutcome::Rejected(ProfileSaveRejection::Storage)
            }
            Err(SaveProfileError::Unknown) => self.finish_unknown_profile_save(&normalized),
            Err(SaveProfileError::Unreadable) => {
                self.set_settings_anomaly(SettingsState::Unreadable);
                ProfileSaveOutcome::Unverifiable
            }
            Err(SaveProfileError::Newer) => {
                self.set_settings_anomaly(SettingsState::Newer);
                ProfileSaveOutcome::Newer
            }
        }
    }

    fn finish_unknown_profile_save(&mut self, normalized: &str) -> ProfileSaveOutcome {
        let state = self.settings.recheck();
        match state {
            SettingsState::Ok(_) | SettingsState::Missing(_) => {
                if !self.apply_settings_state(state) {
                    return if self.settings_state.is_newer() {
                        ProfileSaveOutcome::Newer
                    } else {
                        ProfileSaveOutcome::Unverifiable
                    };
                }
                match self.settings.read_profile() {
                    ProfileRead::Text(text) => {
                        if text == normalized {
                            ProfileSaveOutcome::Saved
                        } else {
                            ProfileSaveOutcome::Rejected(ProfileSaveRejection::Storage)
                        }
                    }
                    ProfileRead::Unreadable => {
                        self.set_settings_anomaly(SettingsState::Unreadable);
                        ProfileSaveOutcome::Unverifiable
                    }
                    ProfileRead::Newer => {
                        self.set_settings_anomaly(SettingsState::Newer);
                        ProfileSaveOutcome::Newer
                    }
                }
            }
            SettingsState::Unreadable => {
                self.set_settings_anomaly(SettingsState::Unreadable);
                ProfileSaveOutcome::Unverifiable
            }
            SettingsState::Newer => {
                self.set_settings_anomaly(SettingsState::Newer);
                ProfileSaveOutcome::Newer
            }
        }
    }

    pub fn memory_scope_token(&self) -> MemoryScopeToken {
        MemoryScopeToken {
            role_id: self.selected_role_id,
            timeline_generation: self.timeline_generation,
            clear_generation: self.clear_generation,
            memory_revision: self
                .roles
                .get(&self.selected_role_id)
                .map_or(0, |state| state.memory.memory_revision),
        }
    }

    /// #33 接入 seam：只有 Ready 才提供原生快照；Unavailable/Unverified 传 None。
    /// 当前没有转交区存储，transfers 恒为空；#33 扩展时须逐条保留 Option
    /// （`copies.iter().map(|c| c.projection(role_id)).collect::<Vec<_>>()`），
    /// 不得 filter_map：None 表示该条来源无法确认，由 context_selection 记入
    /// `Omitted::Memory { count } / Reason::Unverified`，供 #26 显示来源无法确认。
    /// memory 整体不可用（native=None）时 #32 不读转交区、不选相关历史、
    /// 不记 Memory 未选入；#33 接入必须保持该行为与 select/protocol/RequestContent 语义不变。
    fn selection_memory(&self, role_id: u64) -> SelectionMemory<'_> {
        let native = self.roles.get(&role_id).and_then(|state| {
            (state.memory.availability == MemoryAvailability::Ready)
                .then(|| state.memory.snapshot.as_ref())
                .flatten()
        });
        SelectionMemory {
            native,
            transfers: Vec::new(),
        }
    }

    fn has_valid_proposal(&self, role_id: u64) -> bool {
        self.proposals.get(&role_id).is_some_and(|proposal| {
            self.roles
                .get(&role_id)
                .and_then(|state| state.memory.snapshot.as_ref())
                .is_some_and(|snapshot| snapshot.memory_revision == proposal.base_memory_revision)
        })
    }

    fn check_memory_access(&self, token: &MemoryScopeToken) -> Result<(), MemoryAccessError> {
        if !self.loaded || self.role_loading {
            return Err(MemoryAccessError::Busy);
        }
        if self.clear_state.locks_chat() {
            return Err(MemoryAccessError::ClearInProgress);
        }
        if *token != self.memory_scope_token() {
            return Err(MemoryAccessError::Stale);
        }
        Ok(())
    }

    fn organize_target(&self) -> Result<OrganizeTarget, OrganizeTargetError> {
        let summary = match &self.settings_state {
            SettingsState::Ok(summary) | SettingsState::Missing(summary) => summary,
            SettingsState::Unreadable | SettingsState::Newer => {
                return Err(OrganizeTargetError::Unavailable)
            }
        };
        let role = summary
            .roles
            .iter()
            .find(|role| role.id == self.selected_role_id)
            .ok_or(OrganizeTargetError::NotConfigured)?;
        if role.id != self.selected_role_id || !role.configured {
            return Err(OrganizeTargetError::NotConfigured);
        }
        let service_id = role.service_id.ok_or(OrganizeTargetError::NotConfigured)?;
        let service = summary
            .services
            .iter()
            .find(|service| service.id == service_id)
            .ok_or(OrganizeTargetError::NotConfigured)?;
        if !service.has_key {
            return Err(OrganizeTargetError::NotConfigured);
        }
        let config = protocol::prepare_request_config(
            role.id,
            service.id,
            service.credential_version,
            &service.base_url,
            &role.model,
        )
        .map_err(|_| OrganizeTargetError::NotConfigured)?;
        Ok(OrganizeTarget {
            role_id: role.id,
            role_name: role.name.clone(),
            model: role.model.clone(),
            service_id: service.id,
            credential_version: service.credential_version,
            base_url: config.base_url.clone(),
            endpoint_url: config.endpoint_url.clone(),
            service_category: ServiceCategory::from_base_url(&service.base_url),
        })
    }

    fn set_role_memory_ready(&mut self, role_id: u64, snapshot: MemorySnapshot) {
        if let Some(state) = self.roles.get_mut(&role_id) {
            state.memory = MemoryRoleState::ready(snapshot);
        }
    }

    fn set_role_memory_unavailable(&mut self, role_id: u64, reason: MemoryUnavailableReason) {
        if let Some(state) = self.roles.get_mut(&role_id) {
            state.memory = MemoryRoleState::unavailable(reason);
        }
    }

    fn set_role_memory_unverified(
        &mut self,
        role_id: u64,
        memory_revision: u64,
        native_revision: u64,
    ) {
        if let Some(state) = self.roles.get_mut(&role_id) {
            state.memory = MemoryRoleState::unverified(memory_revision, native_revision);
        }
    }

    fn finish_memory_committed(&mut self, role_id: u64, snapshot: MemorySnapshot) {
        self.set_role_memory_ready(role_id, snapshot);
        self.proposals.remove(&role_id);
        self.organize_failure.remove(&role_id);
        self.organize_no_proposals.remove(&role_id);
        self.pending_organize_preview.clear();
        if self
            .pending_memory_resolution
            .is_some_and(|pending| pending.role_id == role_id)
        {
            self.pending_memory_resolution = None;
        }
        self.refresh_clear_blocks();
    }

    fn commit_memory_operation(
        &mut self,
        role_id: u64,
        base_revision: u64,
        expected_revision: u64,
        snapshot: MemorySnapshot,
        operation: MemoryResolutionOperation,
    ) -> MemoryCommitOutcome {
        let base_native = self
            .roles
            .get(&role_id)
            .map_or(0, |state| state.memory.native_revision);
        match self.memory_store.commit(role_id, &snapshot) {
            MemoryCommit::Committed { memory_revision } => {
                self.finish_memory_committed(role_id, snapshot);
                MemoryCommitOutcome::Committed { memory_revision }
            }
            MemoryCommit::NotCommitted => MemoryCommitOutcome::RejectedStorage,
            MemoryCommit::Unknown => match self.memory_store.recheck(role_id) {
                MemoryLoad::Ready(actual) if actual.memory_revision == expected_revision => {
                    let memory_revision = actual.memory_revision;
                    self.finish_memory_committed(role_id, actual);
                    MemoryCommitOutcome::Committed { memory_revision }
                }
                MemoryLoad::Ready(actual) if actual.memory_revision == base_revision => {
                    self.set_role_memory_ready(role_id, actual);
                    self.refresh_clear_blocks();
                    MemoryCommitOutcome::RejectedStorage
                }
                MemoryLoad::Ready(_) | MemoryLoad::Unavailable(_) => {
                    self.set_role_memory_unverified(role_id, base_revision, base_native);
                    self.pending_memory_resolution = Some(PendingMemoryResolution {
                        role_id,
                        base_revision,
                        expected_revision,
                        operation,
                    });
                    self.refresh_clear_blocks();
                    MemoryCommitOutcome::PendingVerification
                }
            },
        }
    }

    pub fn request_memory_view(&mut self, token: MemoryScopeToken) -> MemoryViewOutcome {
        if let Err(error) = self.check_memory_access(&token) {
            return match error {
                MemoryAccessError::Stale => MemoryViewOutcome::Stale,
                MemoryAccessError::ClearInProgress => MemoryViewOutcome::ClearInProgress,
                MemoryAccessError::Busy => MemoryViewOutcome::Busy,
            };
        }
        let role_id = self.selected_role_id;
        let current_token = self.memory_scope_token();
        let Some(state) = self.roles.get(&role_id) else {
            return MemoryViewOutcome::View(MemoryView {
                token: current_token,
                memory_availability: MemoryAvailability::Unavailable,
                memory_revision: 0,
                native_revision: 0,
                now: now_utc_iso8601(),
                unavailable_reason: None,
                core: Vec::new(),
                topics: Vec::new(),
                corrected: Vec::new(),
                organized_turn_count: 0,
                remaining_turns: 0,
                can_organize: false,
                proposal_pending: false,
                organize_failure: None,
                no_proposals_notice: false,
                organizing: self.active_organize.is_some(),
            });
        };
        let memory = state.memory.clone();
        let (core, topics, corrected, organized_turn_count) = match &memory.snapshot {
            Some(snapshot) => (
                snapshot.core_view(),
                snapshot.detail_topics(),
                snapshot.corrected_view(),
                snapshot.organized_turns.len(),
            ),
            None => (Vec::new(), Vec::new(), Vec::new(), 0),
        };
        let mut remaining_turns = 0u32;
        let mut can_organize = false;
        if let Some(snapshot) = &memory.snapshot {
            if let Some(conversation) = self
                .roles
                .get(&role_id)
                .and_then(|state| state.conversation.as_ref())
            {
                let eligible = memory_organize::eligible_turns(conversation, snapshot);
                remaining_turns = eligible.len() as u32;
                can_organize = !eligible.is_empty();
            }
        }
        MemoryViewOutcome::View(MemoryView {
            token: current_token,
            memory_availability: memory.availability,
            memory_revision: memory.memory_revision,
            native_revision: memory.native_revision,
            now: now_utc_iso8601(),
            unavailable_reason: memory.reason,
            core,
            topics,
            corrected,
            organized_turn_count,
            remaining_turns,
            can_organize,
            proposal_pending: self.has_valid_proposal(role_id),
            organize_failure: self.organize_failure.get(&role_id).copied(),
            no_proposals_notice: self.organize_no_proposals.contains(&role_id),
            organizing: self.active_organize.is_some(),
        })
    }

    pub fn request_memory_detail(
        &mut self,
        token: MemoryScopeToken,
        ids: Vec<String>,
    ) -> MemoryDetailOutcome {
        if let Err(error) = self.check_memory_access(&token) {
            return match error {
                MemoryAccessError::Stale => MemoryDetailOutcome::Stale,
                MemoryAccessError::ClearInProgress => MemoryDetailOutcome::ClearInProgress,
                MemoryAccessError::Busy => MemoryDetailOutcome::Busy,
            };
        }
        let current_token = self.memory_scope_token();
        let role_id = self.selected_role_id;
        let Some(memory) = self.roles.get(&role_id).map(|state| &state.memory) else {
            return MemoryDetailOutcome::Unavailable;
        };
        let Some(snapshot) = &memory.snapshot else {
            return MemoryDetailOutcome::Unavailable;
        };
        let mut entries = Vec::new();
        for id in &ids {
            if let Some(mut found) = snapshot.detail_views(std::slice::from_ref(id)) {
                entries.append(&mut found);
            }
        }
        MemoryDetailOutcome::Detail {
            token: current_token,
            memory_revision: memory.memory_revision,
            entries,
        }
    }

    pub fn request_memory_correct(
        &mut self,
        token: MemoryScopeToken,
        entry_id: String,
        action: UserCorrectionAction,
        new_text: Option<String>,
        end_time: Option<String>,
    ) -> MemoryWriteOutcome {
        if let Err(error) = self.check_memory_access(&token) {
            return match error {
                MemoryAccessError::Stale => MemoryWriteOutcome::Stale,
                MemoryAccessError::ClearInProgress => MemoryWriteOutcome::ClearInProgress,
                MemoryAccessError::Busy => MemoryWriteOutcome::Busy,
            };
        }
        if self.active_organize.is_some() {
            return MemoryWriteOutcome::Busy;
        }
        let role_id = self.selected_role_id;
        if self.has_valid_proposal(role_id) {
            return MemoryWriteOutcome::ProposalPending;
        }
        let Some(memory) = self.roles.get(&role_id).map(|state| state.memory.clone()) else {
            return MemoryWriteOutcome::Unavailable;
        };
        match memory.availability {
            MemoryAvailability::Unavailable => return MemoryWriteOutcome::Unavailable,
            MemoryAvailability::Unverified => return MemoryWriteOutcome::Unverified,
            MemoryAvailability::Ready => {}
        }
        let Some(base) = memory.snapshot else {
            return MemoryWriteOutcome::Unavailable;
        };
        let now = now_utc_iso8601();
        let next = match memory::apply_user_correction(
            &base,
            &entry_id,
            action,
            new_text.as_deref(),
            end_time.as_deref(),
            &now,
        ) {
            Ok(next) => next,
            Err(error) => return MemoryWriteOutcome::Rejected(correction_rejection(error)),
        };
        let base_revision = base.memory_revision;
        let expected_revision = next.memory_revision;
        match self.commit_memory_operation(
            role_id,
            base_revision,
            expected_revision,
            next,
            MemoryResolutionOperation::Correction,
        ) {
            MemoryCommitOutcome::Committed { memory_revision } => {
                MemoryWriteOutcome::Updated { memory_revision }
            }
            MemoryCommitOutcome::RejectedStorage => {
                MemoryWriteOutcome::Rejected(MemoryWriteRejection::Storage)
            }
            MemoryCommitOutcome::PendingVerification => MemoryWriteOutcome::PendingVerification,
        }
    }

    pub fn request_memory_recheck(&mut self, token: MemoryScopeToken) -> MemoryRecheckOutcome {
        if !self.loaded || self.role_loading {
            return MemoryRecheckOutcome::Busy;
        }
        if self.clear_state.locks_chat() {
            return MemoryRecheckOutcome::ClearInProgress;
        }
        if token != self.memory_scope_token() {
            return MemoryRecheckOutcome::Stale;
        }
        let role_id = self.selected_role_id;
        let mut resolution = None;
        match self.memory_store.recheck(role_id) {
            MemoryLoad::Ready(snapshot) => {
                if let Some(pending) = self
                    .pending_memory_resolution
                    .filter(|pending| pending.role_id == role_id)
                {
                    if snapshot.memory_revision == pending.expected_revision {
                        resolution = Some(MemoryResolution::Saved);
                        self.pending_memory_resolution = None;
                        if pending.operation == MemoryResolutionOperation::ProposalSave {
                            self.proposals.remove(&role_id);
                            self.organize_failure.remove(&role_id);
                            self.organize_no_proposals.remove(&role_id);
                            self.pending_organize_preview.clear();
                        }
                    } else if snapshot.memory_revision == pending.base_revision {
                        resolution = Some(MemoryResolution::NotSaved);
                        self.pending_memory_resolution = None;
                    }
                }
                self.set_role_memory_ready(role_id, snapshot);
            }
            MemoryLoad::Unavailable(reason) => {
                self.set_role_memory_unavailable(role_id, reason);
            }
        }
        self.refresh_clear_blocks();
        let (availability, memory_revision, native_revision) = self
            .roles
            .get(&role_id)
            .map(|state| {
                (
                    state.memory.availability,
                    state.memory.memory_revision,
                    state.memory.native_revision,
                )
            })
            .unwrap_or((MemoryAvailability::Unavailable, 0, 0));
        MemoryRecheckOutcome::Rechecked {
            memory_availability: availability,
            memory_revision,
            native_revision,
            resolution,
        }
    }

    pub fn request_memory_proposal(&mut self, token: MemoryScopeToken) -> MemoryProposalOutcome {
        if let Err(error) = self.check_memory_access(&token) {
            return match error {
                MemoryAccessError::Stale => MemoryProposalOutcome::Stale,
                MemoryAccessError::ClearInProgress => MemoryProposalOutcome::ClearInProgress,
                MemoryAccessError::Busy => MemoryProposalOutcome::Busy,
            };
        }
        let role_id = self.selected_role_id;
        let Some(memory) = self.roles.get(&role_id).map(|state| state.memory.clone()) else {
            return MemoryProposalOutcome::Unavailable;
        };
        let Some(snapshot) = memory.snapshot else {
            return MemoryProposalOutcome::Unavailable;
        };
        let Some(proposal) = self.proposals.get(&role_id).cloned() else {
            return MemoryProposalOutcome::None;
        };
        if proposal.base_memory_revision != snapshot.memory_revision {
            self.proposals.remove(&role_id);
            return MemoryProposalOutcome::None;
        }
        let current_token = self.memory_scope_token();
        let items = proposal
            .proposals
            .iter()
            .enumerate()
            .map(|(index, draft)| match draft {
                MemoryProposalDraft::Add { entry } => MemoryProposalItemView {
                    index,
                    op: MemoryProposalItemOp::Add,
                    old_entry: None,
                    entry: proposal_entry_view(entry),
                },
                MemoryProposalDraft::Change {
                    target_id,
                    new_entry,
                } => MemoryProposalItemView {
                    index,
                    op: MemoryProposalItemOp::Change,
                    old_entry: Some(match snapshot.entry(target_id) {
                        Some(entry) => MemoryProposalOldEntry {
                            id: entry.id.clone(),
                            title: entry.title.clone(),
                            time: entry.time.clone(),
                        },
                        None => MemoryProposalOldEntry {
                            id: target_id.clone(),
                            title: String::new(),
                            time: String::new(),
                        },
                    }),
                    entry: proposal_entry_view(new_entry),
                },
            })
            .collect();
        let first_turn = proposal.turns.first().copied().unwrap_or(0);
        let last_turn = proposal.turns.last().copied().unwrap_or(0);
        MemoryProposalOutcome::Proposal(MemoryProposalView {
            token: current_token,
            role_id,
            timeline_generation: self.timeline_generation,
            clear_generation: self.clear_generation,
            memory_revision: snapshot.memory_revision,
            base_memory_revision: proposal.base_memory_revision,
            request_id: proposal.request_id,
            turns: proposal.turns.clone(),
            first_turn,
            last_turn,
            count: proposal.turns.len() as u32,
            remaining_turns: proposal.remaining_turns,
            service_category: proposal.service_category,
            model: proposal.model.clone(),
            request_body: proposal.request_body.clone(),
            composition: proposal.composition.clone(),
            items,
        })
    }

    pub fn request_memory_proposal_save(
        &mut self,
        token: MemoryScopeToken,
        selected: Vec<usize>,
    ) -> MemoryProposalSaveOutcome {
        if let Err(error) = self.check_memory_access(&token) {
            return match error {
                MemoryAccessError::Stale => MemoryProposalSaveOutcome::Stale,
                MemoryAccessError::ClearInProgress => MemoryProposalSaveOutcome::ClearInProgress,
                MemoryAccessError::Busy => MemoryProposalSaveOutcome::Busy,
            };
        }
        if self.active_organize.is_some() {
            return MemoryProposalSaveOutcome::Busy;
        }
        let role_id = self.selected_role_id;
        let Some(memory) = self.roles.get(&role_id).map(|state| state.memory.clone()) else {
            return MemoryProposalSaveOutcome::Unavailable;
        };
        match memory.availability {
            MemoryAvailability::Unavailable => return MemoryProposalSaveOutcome::Unavailable,
            MemoryAvailability::Unverified => return MemoryProposalSaveOutcome::Unverified,
            MemoryAvailability::Ready => {}
        }
        let Some(snapshot) = memory.snapshot else {
            return MemoryProposalSaveOutcome::Unavailable;
        };
        let Some(proposal) = self.proposals.get(&role_id).cloned() else {
            return MemoryProposalSaveOutcome::ProposalMissing;
        };
        if proposal.base_memory_revision != snapshot.memory_revision {
            self.proposals.remove(&role_id);
            return MemoryProposalSaveOutcome::Rejected(MemoryProposalSaveRejection::Stale);
        }
        let mut indices = selected;
        indices.sort_unstable();
        indices.dedup();
        if indices.is_empty() {
            return MemoryProposalSaveOutcome::Rejected(
                MemoryProposalSaveRejection::NothingSelected,
            );
        }
        let now = now_utc_iso8601();
        let source_label = memory_organize::source_label(&proposal.turns);
        let next = match memory::apply_proposal_selection(
            &snapshot,
            &proposal.proposals,
            &indices,
            &proposal.turns,
            &proposal.anchors,
            &source_label,
            &now,
        ) {
            Ok(next) => next,
            Err(memory::MemoryError::EmptySelection) => {
                return MemoryProposalSaveOutcome::Rejected(
                    MemoryProposalSaveRejection::NothingSelected,
                )
            }
            Err(_) => {
                return MemoryProposalSaveOutcome::Rejected(MemoryProposalSaveRejection::Invalid)
            }
        };
        let base_revision = snapshot.memory_revision;
        let expected_revision = next.memory_revision;
        match self.commit_memory_operation(
            role_id,
            base_revision,
            expected_revision,
            next,
            MemoryResolutionOperation::ProposalSave,
        ) {
            MemoryCommitOutcome::Committed { memory_revision } => {
                MemoryProposalSaveOutcome::Saved { memory_revision }
            }
            MemoryCommitOutcome::RejectedStorage => {
                MemoryProposalSaveOutcome::Rejected(MemoryProposalSaveRejection::Storage)
            }
            MemoryCommitOutcome::PendingVerification => {
                MemoryProposalSaveOutcome::PendingVerification
            }
        }
    }

    pub fn request_memory_proposal_discard(
        &mut self,
        token: MemoryScopeToken,
    ) -> MemoryProposalDiscardOutcome {
        if let Err(error) = self.check_memory_access(&token) {
            return match error {
                MemoryAccessError::Stale => MemoryProposalDiscardOutcome::Stale,
                MemoryAccessError::ClearInProgress => MemoryProposalDiscardOutcome::ClearInProgress,
                MemoryAccessError::Busy => MemoryProposalDiscardOutcome::Busy,
            };
        }
        if self.active_organize.is_some() {
            return MemoryProposalDiscardOutcome::Busy;
        }
        if self.proposals.remove(&self.selected_role_id).is_some() {
            MemoryProposalDiscardOutcome::Discarded
        } else {
            MemoryProposalDiscardOutcome::None
        }
    }

    pub fn request_memory_organize_preview(
        &mut self,
        token: MemoryScopeToken,
    ) -> MemoryOrganizePreviewOutcome {
        if !self.loaded || self.role_loading {
            return MemoryOrganizePreviewOutcome::Busy;
        }
        if self.clear_state.locks_chat() {
            return MemoryOrganizePreviewOutcome::ClearInProgress;
        }
        if token != self.memory_scope_token() {
            return MemoryOrganizePreviewOutcome::Stale;
        }
        if self.active_request.is_some() || self.active_organize.is_some() {
            return MemoryOrganizePreviewOutcome::Busy;
        }
        let role_id = self.selected_role_id;
        if self.has_valid_proposal(role_id) {
            return MemoryOrganizePreviewOutcome::ProposalPending;
        }
        let Some(memory) = self.roles.get(&role_id).map(|state| state.memory.clone()) else {
            return MemoryOrganizePreviewOutcome::Unavailable;
        };
        match memory.availability {
            MemoryAvailability::Unavailable => return MemoryOrganizePreviewOutcome::Unavailable,
            MemoryAvailability::Unverified => return MemoryOrganizePreviewOutcome::Unverified,
            MemoryAvailability::Ready => {}
        }
        let Some(snapshot) = memory.snapshot else {
            return MemoryOrganizePreviewOutcome::Unavailable;
        };
        let target = match self.organize_target() {
            Ok(target) => target,
            Err(OrganizeTargetError::NotConfigured) => {
                return MemoryOrganizePreviewOutcome::NotConfigured
            }
            Err(OrganizeTargetError::Unavailable) => {
                return MemoryOrganizePreviewOutcome::Unavailable
            }
        };
        let Some(conversation) = self
            .roles
            .get(&role_id)
            .and_then(|state| state.conversation.as_ref())
        else {
            return MemoryOrganizePreviewOutcome::Unavailable;
        };
        self.organize_failure.remove(&role_id);
        self.organize_no_proposals.remove(&role_id);
        let now = now_utc_iso8601();
        let plan = match memory_organize::plan_organize(
            &target.model,
            &target.role_name,
            &snapshot,
            conversation,
            &now,
        ) {
            Ok(plan) => plan,
            Err(memory_organize::OrganizeError::NoTurns) => {
                return MemoryOrganizePreviewOutcome::NoTurns
            }
            Err(memory_organize::OrganizeError::TooLarge) => {
                return MemoryOrganizePreviewOutcome::TooLarge
            }
        };
        let turns: Vec<u64> = plan.turns.iter().map(|turn| turn.turn_number).collect();
        let (Some(first_turn), Some(last_turn)) = (turns.first().copied(), turns.last().copied())
        else {
            return MemoryOrganizePreviewOutcome::NoTurns;
        };
        self.next_preview_id = self.next_preview_id.saturating_add(1);
        let preview_id = self.next_preview_id;
        let preview = MemoryOrganizePreview {
            preview_id,
            role_id,
            timeline_generation: self.timeline_generation,
            clear_generation: self.clear_generation,
            memory_revision: snapshot.memory_revision,
            service_category: target.service_category,
            model: target.model.clone(),
            base_url: target.base_url.clone(),
            turns: turns.clone(),
            first_turn,
            last_turn,
            turn_count: turns.len() as u32,
            remaining_turns: plan.remaining as u32,
            request_body: plan.body.clone(),
            composition: plan.composition.clone(),
        };
        let cache = PreviewCache {
            preview: preview.clone(),
            service_id: target.service_id,
            credential_version: target.credential_version,
            endpoint_url: target.endpoint_url,
            role_name: target.role_name,
            batch: plan.turns,
            now,
        };
        self.pending_organize_preview.insert(role_id, cache);
        MemoryOrganizePreviewOutcome::Preview(preview)
    }

    pub fn request_memory_organize_start(
        &mut self,
        token: MemoryScopeToken,
        preview_id: u64,
    ) -> MemoryOrganizeStartOutcome {
        if !self.loaded || self.role_loading {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Busy);
        }
        if self.clear_state.locks_chat() {
            return MemoryOrganizeStartOutcome::Rejected(
                MemoryOrganizeStartRejection::ClearInProgress,
            );
        }
        if token != self.memory_scope_token() {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Stale);
        }
        if self.active_request.is_some() || self.active_organize.is_some() {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Busy);
        }
        let role_id = self.selected_role_id;
        if self.has_valid_proposal(role_id) {
            return MemoryOrganizeStartOutcome::Rejected(
                MemoryOrganizeStartRejection::ProposalPending,
            );
        }
        self.organize_failure.remove(&role_id);
        self.organize_no_proposals.remove(&role_id);
        let Some(cache) = self.pending_organize_preview.remove(&role_id) else {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Stale);
        };
        if cache.preview.preview_id != preview_id
            || cache.preview.role_id != token.role_id
            || cache.preview.timeline_generation != token.timeline_generation
            || cache.preview.clear_generation != token.clear_generation
            || cache.preview.memory_revision != token.memory_revision
        {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Stale);
        }
        let Some(memory) = self.roles.get(&role_id).map(|state| state.memory.clone()) else {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Unavailable);
        };
        match memory.availability {
            MemoryAvailability::Unavailable => {
                return MemoryOrganizeStartOutcome::Rejected(
                    MemoryOrganizeStartRejection::Unavailable,
                )
            }
            MemoryAvailability::Unverified => {
                return MemoryOrganizeStartOutcome::Rejected(
                    MemoryOrganizeStartRejection::Unverified,
                )
            }
            MemoryAvailability::Ready => {}
        }
        let Some(snapshot) = memory.snapshot else {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Unavailable);
        };
        let target = match self.organize_target() {
            Ok(target) => target,
            Err(OrganizeTargetError::NotConfigured) => {
                return MemoryOrganizeStartOutcome::Rejected(
                    MemoryOrganizeStartRejection::NotConfigured,
                )
            }
            Err(OrganizeTargetError::Unavailable) => {
                return MemoryOrganizeStartOutcome::Rejected(
                    MemoryOrganizeStartRejection::Unavailable,
                )
            }
        };
        if target.role_id != cache.preview.role_id
            || target.role_name != cache.role_name
            || target.model != cache.preview.model
            || target.service_id != cache.service_id
            || target.credential_version != cache.credential_version
            || target.base_url != cache.preview.base_url
            || target.service_category != cache.preview.service_category
        {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Stale);
        }
        let Some(conversation) = self
            .roles
            .get(&role_id)
            .and_then(|state| state.conversation.as_ref())
        else {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Unavailable);
        };
        let plan = match memory_organize::plan_organize(
            &target.model,
            &target.role_name,
            &snapshot,
            conversation,
            &cache.now,
        ) {
            Ok(plan) => plan,
            Err(_) => {
                return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Stale)
            }
        };
        let turns: Vec<u64> = plan.turns.iter().map(|turn| turn.turn_number).collect();
        if plan.body != cache.preview.request_body
            || turns != cache.preview.turns
            || snapshot.memory_revision != cache.preview.memory_revision
        {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Stale);
        }
        let Some(source) = MemoryExtractionSource::new(turns, plan.remaining as u32) else {
            return MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Stale);
        };
        let request_id = self.memory_extractions.accept(
            role_id,
            source,
            target.service_category,
            target.model.clone(),
            plan.body.clone(),
            Some(plan.composition.clone()),
        );
        let request_id_u64 = request_id.get();
        let preview = cache.preview.clone();
        self.active_organize = Some(ActiveOrganize {
            request_id,
            role_id,
            role_name: target.role_name.clone(),
            preview,
            batch: cache.batch.clone(),
        });
        if self
            .transport
            .send(
                request_id_u64,
                0,
                self.clear_generation,
                role_id,
                target.service_id,
                target.credential_version,
                &cache.endpoint_url,
                &plan.body,
            )
            .is_err()
        {
            self.memory_extractions.mark_result(
                request_id,
                MemoryExtractionResult::Failed(ErrorCode::Internal),
            );
            self.active_organize = None;
            self.organize_failure
                .insert(role_id, MemoryOrganizeFailure::Error(ErrorCode::Internal));
            return MemoryOrganizeStartOutcome::Started {
                request_id: request_id_u64,
            };
        }
        self.memory_extractions.mark_handed(request_id);
        MemoryOrganizeStartOutcome::Started {
            request_id: request_id_u64,
        }
    }

    pub fn request_memory_extraction_list(
        &mut self,
        token: RequestScopeToken,
    ) -> MemoryExtractionListView {
        let current = self.request_scope_token();
        let revision = self.memory_extractions.revision(current.role_id);
        let empty = || MemoryExtractionListView {
            role_id: current.role_id,
            timeline_generation: current.timeline_generation,
            clear_generation: current.clear_generation,
            memory_extraction_revision: revision,
            list: Vec::new(),
            has_evicted: false,
        };
        if !self.loaded || self.role_loading || self.clear_state.locks_chat() || token != current {
            return empty();
        }
        let Some(state) = self.roles.get(&current.role_id) else {
            return empty();
        };
        if !state.loaded || state.corrupted || state.unavailable.is_some() {
            return empty();
        }
        let list = self.memory_extractions.list(current.role_id);
        MemoryExtractionListView {
            role_id: current.role_id,
            timeline_generation: current.timeline_generation,
            clear_generation: current.clear_generation,
            memory_extraction_revision: revision,
            list: list.entries,
            has_evicted: list.has_evicted,
        }
    }

    pub fn request_memory_extraction_detail(
        &mut self,
        id: u64,
        token: RequestScopeToken,
    ) -> MemoryExtractionDetailView {
        let current = self.request_scope_token();
        let revision = self.memory_extractions.revision(current.role_id);
        let empty = || MemoryExtractionDetailView {
            role_id: current.role_id,
            timeline_generation: current.timeline_generation,
            clear_generation: current.clear_generation,
            memory_extraction_revision: revision,
            id,
            record: None,
        };
        if !self.loaded || self.role_loading || self.clear_state.locks_chat() || token != current {
            return empty();
        }
        let Some(state) = self.roles.get(&current.role_id) else {
            return empty();
        };
        if !state.loaded || state.corrupted || state.unavailable.is_some() {
            return empty();
        }
        MemoryExtractionDetailView {
            role_id: current.role_id,
            timeline_generation: current.timeline_generation,
            clear_generation: current.clear_generation,
            memory_extraction_revision: revision,
            id,
            record: self
                .memory_extractions
                .detail(current.role_id, RequestId::new(id)),
        }
    }

    fn locked_request(&mut self) -> Result<LockedRequest, SendRejection> {
        if matches!(
            self.settings_state,
            SettingsState::Unreadable | SettingsState::Newer
        ) {
            return Err(SendRejection::Unavailable);
        }
        let Some(role) = self.settings_state.selected_role() else {
            return Err(SendRejection::NotConfigured);
        };
        if role.id != self.selected_role_id || !role.configured {
            return Err(SendRejection::NotConfigured);
        }
        let Some(service) = self
            .settings_state
            .service(role.service_id.ok_or(SendRejection::NotConfigured)?)
        else {
            return Err(SendRejection::NotConfigured);
        };
        if !service.has_key {
            return Err(SendRejection::NotConfigured);
        }
        let config = protocol::prepare_request_config(
            role.id,
            service.id,
            service.credential_version,
            &service.base_url,
            &role.model,
        )
        .map_err(|_| SendRejection::Config)?;
        let mut locked = LockedRequest {
            config,
            reasoning_effort: self.settings_state.selected_effort(),
            stream_enabled: self.settings_state.stream_enabled(),
            role_prompt: self.settings_state.selected_role_prompt().to_string(),
            profile: String::new(),
        };
        locked.profile = match self.settings.read_profile() {
            ProfileRead::Text(text) => text,
            ProfileRead::Unreadable | ProfileRead::Newer => {
                let state = self.settings.recheck();
                match state {
                    SettingsState::Ok(_) | SettingsState::Missing(_) => {
                        if !self.apply_settings_state(state) {
                            return Err(SendRejection::Unavailable);
                        }
                        match self.settings.read_profile() {
                            ProfileRead::Text(text) => text,
                            ProfileRead::Unreadable => {
                                self.set_settings_anomaly(SettingsState::Unreadable);
                                return Err(SendRejection::Unavailable);
                            }
                            ProfileRead::Newer => {
                                self.set_settings_anomaly(SettingsState::Newer);
                                return Err(SendRejection::Unavailable);
                            }
                        }
                    }
                    SettingsState::Unreadable => {
                        self.set_settings_anomaly(SettingsState::Unreadable);
                        return Err(SendRejection::Unavailable);
                    }
                    SettingsState::Newer => {
                        self.set_settings_anomaly(SettingsState::Newer);
                        return Err(SendRejection::Unavailable);
                    }
                }
            }
        };
        Ok(locked)
    }

    fn token_matches(&self, role_id: u64, timeline_generation: u64, clear_generation: u64) -> bool {
        role_id == self.selected_role_id
            && timeline_generation == self.timeline_generation
            && clear_generation == self.clear_generation
    }

    pub fn send_message(&mut self, text: &str) -> SendOutcome {
        let token = self.request_scope_token();
        self.send_message_with_token(
            text,
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        )
    }

    pub fn send_message_with_generation(
        &mut self,
        text: &str,
        clear_generation: u64,
    ) -> SendOutcome {
        self.send_message_with_token(
            text,
            self.selected_role_id,
            self.timeline_generation,
            clear_generation,
        )
    }

    pub fn send_message_with_token(
        &mut self,
        text: &str,
        role_id: u64,
        timeline_generation: u64,
        clear_generation: u64,
    ) -> SendOutcome {
        if !self.loaded {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        }
        if !self.token_matches(role_id, timeline_generation, clear_generation) {
            return SendOutcome::Rejected(SendRejection::Stale);
        }
        if self.clear_state.locks_chat() {
            return SendOutcome::Rejected(SendRejection::ClearInProgress);
        }
        if self.active_request.is_some() {
            return SendOutcome::Rejected(SendRejection::Busy);
        }
        if self.active_organize.is_some() {
            return SendOutcome::Rejected(SendRejection::Busy);
        }
        if self.role_loading {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        }
        match conversation::validate_user_input(text) {
            Err(InputError::Empty) => return SendOutcome::Rejected(SendRejection::Empty),
            Err(InputError::TooLong) => return SendOutcome::Rejected(SendRejection::TooLong),
            Ok(()) => {}
        }
        if matches!(
            self.settings_state,
            SettingsState::Unreadable | SettingsState::Newer
        ) {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        }
        let Some(state) = self.roles.get(&role_id) else {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        };
        if state.unavailable.is_some() || state.conversation.is_none() {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        }
        let locked = match self.locked_request() {
            Ok(locked) => locked,
            Err(rejection) => return SendOutcome::Rejected(rejection),
        };
        let Some(current) = self
            .roles
            .get(&role_id)
            .and_then(|state| state.conversation.clone())
        else {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        };
        if current
            .turn
            .as_ref()
            .is_some_and(|turn| turn.state == TurnState::Pending)
        {
            return SendOutcome::Rejected(SendRejection::Busy);
        }
        let mut next = current;
        let attempt_id = match next.begin_new_turn(text) {
            Ok(attempt_id) => attempt_id,
            Err(_) => return SendOutcome::Rejected(SendRejection::Unavailable),
        };
        let turn_number = next.current_turn_number().unwrap_or(0);
        if self.store.save_role(role_id, &next).is_err() {
            return SendOutcome::Rejected(SendRejection::NotSaved);
        }
        if let Some(state) = self.roles.get_mut(&role_id) {
            state.conversation = Some(next);
            state.stream = None;
        }
        self.begin_stream_attempt(&locked);
        let request_id = self.accept_request(
            role_id,
            turn_number,
            attempt_id,
            AttemptSequence::First,
            &locked,
        );
        self.dispatch(role_id, attempt_id, request_id, &locked);
        SendOutcome::Accepted { attempt_id }
    }

    pub fn retry(&mut self) -> RetryOutcome {
        let token = self.request_scope_token();
        self.retry_with_token(
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        )
    }

    pub fn retry_with_generation(&mut self, clear_generation: u64) -> RetryOutcome {
        self.retry_with_token(
            self.selected_role_id,
            self.timeline_generation,
            clear_generation,
        )
    }

    pub fn retry_with_token(
        &mut self,
        role_id: u64,
        timeline_generation: u64,
        clear_generation: u64,
    ) -> RetryOutcome {
        if !self.loaded {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        }
        if !self.token_matches(role_id, timeline_generation, clear_generation) {
            return RetryOutcome::Rejected(RetryRejection::Stale);
        }
        if self.clear_state.locks_chat() {
            return RetryOutcome::Rejected(RetryRejection::ClearInProgress);
        }
        if self.active_request.is_some() {
            return RetryOutcome::Rejected(RetryRejection::Busy);
        }
        if self.active_organize.is_some() {
            return RetryOutcome::Rejected(RetryRejection::Busy);
        }
        if self.role_loading {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        }
        if matches!(
            self.settings_state,
            SettingsState::Unreadable | SettingsState::Newer
        ) {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        }
        let Some(state) = self.roles.get(&role_id) else {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        };
        if state.unavailable.is_some() || state.conversation.is_none() {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        }
        let Some(current) = self
            .roles
            .get(&role_id)
            .and_then(|state| state.conversation.clone())
        else {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        };
        match current.turn.as_ref() {
            Some(turn) if turn.state == TurnState::Pending => {
                return RetryOutcome::Rejected(RetryRejection::Busy)
            }
            Some(turn) if turn.state == TurnState::Failed => {}
            _ => return RetryOutcome::Rejected(RetryRejection::NothingToRetry),
        }
        let locked = match self.locked_request() {
            Ok(locked) => locked,
            Err(SendRejection::NotConfigured) => {
                return RetryOutcome::Rejected(RetryRejection::NotConfigured)
            }
            Err(SendRejection::Config) => return RetryOutcome::Rejected(RetryRejection::Config),
            Err(_) => return RetryOutcome::Rejected(RetryRejection::Unavailable),
        };
        let mut next = current;
        let attempt_id = match next.begin_retry() {
            Ok(attempt_id) => attempt_id,
            Err(_) => return RetryOutcome::Rejected(RetryRejection::NothingToRetry),
        };
        let turn_number = next.current_turn_number().unwrap_or(0);
        if self.store.save_role(role_id, &next).is_err() {
            return RetryOutcome::Rejected(RetryRejection::NotSaved);
        }
        if let Some(state) = self.roles.get_mut(&role_id) {
            state.conversation = Some(next);
            state.stream = None;
        }
        self.begin_stream_attempt(&locked);
        let sequence = self.next_retry_sequence(role_id, turn_number);
        let request_id = self.accept_request(role_id, turn_number, attempt_id, sequence, &locked);
        self.dispatch(role_id, attempt_id, request_id, &locked);
        RetryOutcome::Accepted { attempt_id }
    }

    fn begin_stream_attempt(&mut self, locked: &LockedRequest) {
        self.attempt_stream = locked.stream_enabled;
        self.stream_parser = if locked.stream_enabled {
            Some(StreamAccumulator::new())
        } else {
            None
        };
    }

    fn accept_request(
        &mut self,
        role_id: u64,
        turn_number: u64,
        attempt_id: u64,
        sequence: AttemptSequence,
        locked: &LockedRequest,
    ) -> RequestId {
        let params = RequestParams {
            model: locked.config.model.clone(),
            service: ServiceCategory::from_base_url(&locked.config.base_url),
            stream: locked.stream_enabled,
            reasoning_effort: locked.reasoning_effort,
        };
        let request_id = self.requests.accept(
            TimelineId::new(role_id),
            turn_number,
            attempt_id,
            sequence,
            params,
        );
        self.active_request = Some(ActiveRequest {
            request_id,
            role_id,
            attempt_id,
        });
        request_id
    }

    fn next_retry_sequence(&self, role_id: u64, turn_number: u64) -> AttemptSequence {
        for summary in self.requests.list(TimelineId::new(role_id)).entries {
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

    pub fn pending_stream_enabled(&self) -> bool {
        self.active_request.is_some() && self.attempt_stream
    }

    fn dispatch(
        &mut self,
        role_id: u64,
        attempt_id: u64,
        request_id: RequestId,
        locked: &LockedRequest,
    ) {
        let memory = self.selection_memory(role_id);
        let selection = self
            .roles
            .get(&role_id)
            .and_then(|state| state.conversation.as_ref())
            .and_then(|conversation| {
                context_selection::select(
                    conversation,
                    &locked.profile,
                    memory.native,
                    &memory.transfers,
                )
            });
        let Some(selection) = selection else {
            self.active_request = None;
            self.requests
                .mark_result(request_id, RequestResult::Failed(ErrorCode::Internal));
            self.fail_attempt_role(role_id, attempt_id, ErrorCode::Internal);
            return;
        };
        if let Some(content) = RequestContent::from_selection(&locked.role_prompt, &selection) {
            self.requests.attach_content(request_id, content);
        }
        let body = match protocol::build_request_body_with_references(
            &locked.config.base_url,
            &locked.config.model,
            &selection.selected,
            locked.stream_enabled,
            locked.reasoning_effort,
            &locked.role_prompt,
            selection.references(),
        ) {
            Ok(body) => body,
            Err(code) => {
                self.active_request = None;
                self.requests.mark_pre_write_rejected(request_id);
                self.requests
                    .mark_result(request_id, RequestResult::Failed(code));
                self.fail_attempt_role(role_id, attempt_id, code);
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
                role_id,
                locked.config.service_id,
                locked.config.credential_version,
                &locked.config.endpoint_url,
                &body,
            )
            .is_err()
        {
            self.active_request = None;
            self.requests
                .mark_result(request_id, RequestResult::Failed(ErrorCode::Internal));
            self.fail_attempt_role(role_id, attempt_id, ErrorCode::Internal);
        }
    }

    fn finish_terminal_error(
        &mut self,
        role_id: u64,
        attempt_id: u64,
        terminal_code: ErrorCode,
    ) -> ErrorCode {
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
        self.fail_attempt_with_partial_role(role_id, attempt_id, code, partial);
        if config_changed {
            let state = self.settings.summary();
            if self.apply_settings_state(state) {
                self.adopt_selected_from_settings();
            }
        }
        code
    }

    pub fn on_request_stream_data(&mut self, request_id: RequestId, data: &str) {
        let Some(active) = self.active_request else {
            return;
        };
        if active.request_id != request_id {
            return;
        }
        if !self.attempt_stream {
            return;
        }
        let Some(parser) = self.stream_parser.as_mut() else {
            return;
        };
        parser.on_data(data);
        let partial = parser.partial().map(|text| StreamProjection {
            attempt_id: active.attempt_id,
            text: text.to_string(),
            state: StreamProjectionState::Streaming,
        });
        if let Some(state) = self.roles.get_mut(&active.role_id) {
            state.stream = partial;
        }
    }

    fn handle_organize_result(&mut self, request_id: RequestId, result_json: &str) {
        let Some(active) = self.active_organize.take() else {
            return;
        };
        let role_id = active.role_id;
        if self.clear_state.locks_chat()
            && self
                .clear_scope
                .as_ref()
                .is_some_and(|scope| scope.contains(role_id))
        {
            self.memory_extractions.mark_result(
                active.request_id,
                MemoryExtractionResult::Failed(ErrorCode::Interrupted),
            );
            return;
        }
        let memory_snapshot = self
            .roles
            .get(&role_id)
            .and_then(|state| state.memory.snapshot.clone());
        match protocol::parse_transport_terminal(result_json) {
            Ok(TransportTerminal::Body(body)) => {
                self.memory_extractions.mark_response(request_id);
                let Some(snapshot) = memory_snapshot else {
                    self.memory_extractions
                        .mark_result(request_id, MemoryExtractionResult::Invalid);
                    self.organize_failure
                        .insert(role_id, MemoryOrganizeFailure::Invalid);
                    self.organize_no_proposals.remove(&role_id);
                    return;
                };
                let completion = protocol::parse_chat_completion(&body);
                let content = match completion.result {
                    Ok(content) => content,
                    Err(code) => {
                        self.memory_extractions
                            .mark_result(request_id, MemoryExtractionResult::Failed(code));
                        self.organize_failure
                            .insert(role_id, MemoryOrganizeFailure::Error(code));
                        self.organize_no_proposals.remove(&role_id);
                        return;
                    }
                };
                match memory_organize::parse_organize_response(
                    &content,
                    &snapshot,
                    &active.batch,
                    &active.role_name,
                ) {
                    Ok(proposals) => {
                        self.memory_extractions
                            .mark_result(request_id, MemoryExtractionResult::ProposalGenerated);
                        self.organize_failure.remove(&role_id);
                        if proposals.is_empty() {
                            self.proposals.remove(&role_id);
                            self.organize_no_proposals.insert(role_id);
                        } else {
                            let mut anchors = BTreeMap::new();
                            for turn in &active.batch {
                                anchors.insert(
                                    turn.turn_number,
                                    memory_organize::anchors_for_turn(turn),
                                );
                            }
                            let turns: Vec<u64> =
                                active.batch.iter().map(|turn| turn.turn_number).collect();
                            self.proposals.insert(
                                role_id,
                                PendingProposal {
                                    base_memory_revision: snapshot.memory_revision,
                                    request_id: request_id.get(),
                                    turns,
                                    remaining_turns: active.preview.remaining_turns,
                                    request_body: active.preview.request_body.clone(),
                                    composition: active.preview.composition.clone(),
                                    proposals,
                                    anchors,
                                    service_category: active.preview.service_category,
                                    model: active.preview.model.clone(),
                                },
                            );
                            self.organize_no_proposals.remove(&role_id);
                        }
                    }
                    Err(_) => {
                        self.memory_extractions
                            .mark_result(request_id, MemoryExtractionResult::Invalid);
                        self.organize_failure
                            .insert(role_id, MemoryOrganizeFailure::Invalid);
                        self.organize_no_proposals.remove(&role_id);
                        self.proposals.remove(&role_id);
                    }
                }
            }
            Ok(TransportTerminal::StreamEnd) => {
                let code = ErrorCode::InvalidResponse;
                self.memory_extractions
                    .mark_result(request_id, MemoryExtractionResult::Failed(code));
                self.organize_failure
                    .insert(role_id, MemoryOrganizeFailure::Error(code));
                self.organize_no_proposals.remove(&role_id);
            }
            Ok(TransportTerminal::Error(code)) => {
                self.memory_extractions
                    .mark_result(request_id, MemoryExtractionResult::Failed(code));
                self.organize_failure
                    .insert(role_id, MemoryOrganizeFailure::Error(code));
                self.organize_no_proposals.remove(&role_id);
            }
            Err(code) => {
                self.memory_extractions
                    .mark_result(request_id, MemoryExtractionResult::Failed(code));
                self.organize_failure
                    .insert(role_id, MemoryOrganizeFailure::Error(code));
                self.organize_no_proposals.remove(&role_id);
            }
        }
    }

    pub fn on_request_result(&mut self, request_id: RequestId, result_json: &str) {
        if self
            .active_organize
            .as_ref()
            .is_some_and(|active| active.request_id == request_id)
        {
            self.handle_organize_result(request_id, result_json);
            return;
        }
        let Some(active) = self.active_request else {
            return;
        };
        if active.request_id != request_id {
            return;
        }
        let role_id = active.role_id;
        let attempt_id = active.attempt_id;
        self.active_request = None;
        match protocol::parse_transport_terminal(result_json) {
            Ok(TransportTerminal::Error(code)) => {
                let code = self.finish_terminal_error(role_id, attempt_id, code);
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
                    let code =
                        self.finish_terminal_error(role_id, attempt_id, ErrorCode::InvalidResponse);
                    self.requests
                        .mark_result(request_id, RequestResult::Failed(code));
                    return;
                }
                self.stream_parser = None;
                self.attempt_stream = false;
                if let Some(state) = self.roles.get_mut(&role_id) {
                    state.stream = None;
                }
                let completion = protocol::parse_chat_completion(&body);
                match completion.result {
                    Ok(content) => {
                        let result = self.complete_attempt_role(role_id, attempt_id, content);
                        self.requests.mark_result(request_id, result);
                    }
                    Err(code) => {
                        self.fail_attempt_with_partial_role(
                            role_id,
                            attempt_id,
                            code,
                            completion.partial,
                        );
                        self.requests
                            .mark_result(request_id, RequestResult::Failed(code));
                    }
                }
            }
            Ok(TransportTerminal::StreamEnd) => {
                if !self.attempt_stream {
                    self.fail_attempt_role(role_id, attempt_id, ErrorCode::InvalidResponse);
                    self.requests.mark_result(
                        request_id,
                        RequestResult::Failed(ErrorCode::InvalidResponse),
                    );
                    return;
                }
                let Some(parser) = self.stream_parser.take() else {
                    self.fail_attempt_role(role_id, attempt_id, ErrorCode::InvalidResponse);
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
                        let result = self.complete_attempt_role(role_id, attempt_id, content);
                        self.requests.mark_result(request_id, result);
                    }
                    Err(code) => {
                        self.fail_attempt_with_partial_role(
                            role_id,
                            attempt_id,
                            code,
                            completion.partial,
                        );
                        self.requests
                            .mark_result(request_id, RequestResult::Failed(code));
                    }
                }
            }
            Err(code) => {
                let code = self.finish_terminal_error(role_id, attempt_id, code);
                self.requests
                    .mark_result(request_id, RequestResult::Failed(code));
            }
        }
    }

    /// 原生阶段证据只更新记录，不改变对话状态；未知或失效请求忽略。
    pub fn on_request_stage(&mut self, request_id: RequestId, stage: &str) -> bool {
        // 请求标识全局唯一；终态后 active_organize 已清空，仍须把迟到证据补到
        // 尚未淘汰/失效的整理记录（#26 最强证据归并）。命中整理记录即返回；
        // 否则按既有对话尝试记录处理。
        let memory_changed = match stage {
            "pre_write" => self.memory_extractions.mark_pre_write_rejected(request_id),
            "written" => self.memory_extractions.mark_written(request_id),
            "response" => self.memory_extractions.mark_response(request_id),
            _ => false,
        };
        if memory_changed {
            return true;
        }
        match stage {
            "pre_write" => self.requests.mark_pre_write_rejected(request_id),
            "written" => self.requests.mark_written(request_id),
            "response" => self.requests.mark_response(request_id),
            _ => false,
        }
    }

    fn complete_attempt_role(
        &mut self,
        role_id: u64,
        attempt_id: u64,
        content: String,
    ) -> RequestResult {
        let Some(current) = self
            .roles
            .get(&role_id)
            .and_then(|state| state.conversation.clone())
        else {
            return RequestResult::Failed(ErrorCode::Internal);
        };
        let mut next = current;
        if next.complete_turn(attempt_id, content).is_err() {
            return RequestResult::Failed(ErrorCode::Internal);
        }
        if self.store.save_role(role_id, &next).is_ok() {
            if let Some(state) = self.roles.get_mut(&role_id) {
                state.conversation = Some(next);
                state.stream = None;
            }
            RequestResult::Succeeded
        } else {
            self.fail_attempt_role(role_id, attempt_id, ErrorCode::Storage);
            RequestResult::Failed(ErrorCode::Storage)
        }
    }

    fn fail_attempt_role(&mut self, role_id: u64, attempt_id: u64, code: ErrorCode) {
        self.fail_attempt_with_partial_role(role_id, attempt_id, code, None);
    }

    fn fail_attempt_with_partial_role(
        &mut self,
        role_id: u64,
        attempt_id: u64,
        code: ErrorCode,
        partial: Option<String>,
    ) {
        let partial = if code == ErrorCode::Filtered {
            None
        } else {
            partial.filter(|text| !text.trim().is_empty())
        };
        self.stream_parser = None;
        self.attempt_stream = false;
        let failed = self.roles.get_mut(&role_id).and_then(|state| {
            state.stream = partial.map(|text| StreamProjection {
                attempt_id,
                text,
                state: StreamProjectionState::FailedPartial,
            });
            state.conversation.as_mut().and_then(|conversation| {
                if conversation.fail_turn(attempt_id, code).is_ok() {
                    Some(conversation.clone())
                } else {
                    None
                }
            })
        });
        if let Some(conversation) = failed {
            let _ = self.store.save_role(role_id, &conversation);
        }
    }

    pub fn expire_request(&mut self, request_id: RequestId) -> bool {
        if self
            .active_organize
            .as_ref()
            .is_some_and(|active| active.request_id == request_id)
        {
            let Some(active) = self.active_organize.take() else {
                return false;
            };
            self.memory_extractions.mark_result(
                request_id,
                MemoryExtractionResult::Failed(ErrorCode::Timeout),
            );
            self.organize_failure.insert(
                active.role_id,
                MemoryOrganizeFailure::Error(ErrorCode::Timeout),
            );
            self.organize_no_proposals.remove(&active.role_id);
            return true;
        }
        let Some(active) = self.active_request else {
            return false;
        };
        if active.request_id != request_id {
            return false;
        }
        let role_id = active.role_id;
        let attempt_id = active.attempt_id;
        let pending = self
            .roles
            .get(&role_id)
            .and_then(|state| state.conversation.as_ref())
            .and_then(|conversation| conversation.turn.as_ref())
            .is_some_and(|turn| turn.state == TurnState::Pending && turn.attempt_id == attempt_id);
        if !pending {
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
        self.active_request = None;
        self.fail_attempt_with_partial_role(role_id, attempt_id, code, partial);
        self.requests
            .mark_result(request_id, RequestResult::Failed(code));
        true
    }

    fn clear_outcome(&self, result: ClearResult, scope: Option<ClearScope>) -> ClearOutcome {
        let scope = if matches!(
            result,
            ClearResult::NotStarted | ClearResult::Stale | ClearResult::Blocked
        ) {
            None
        } else {
            scope
        };
        ClearOutcome {
            clear_generation: self.clear_generation,
            result,
            scope,
        }
    }

    /// 兼容旧单角色清除：以当前角色、当前时间线、Current 范围开始/继续。
    pub fn clear(&mut self, action: ClearAction, clear_generation: u64) -> ClearOutcome {
        self.clear_with_scope_kind(action, ClearScopeKind::Current, clear_generation)
    }

    pub fn clear_with_scope_kind(
        &mut self,
        action: ClearAction,
        scope_kind: ClearScopeKind,
        clear_generation: u64,
    ) -> ClearOutcome {
        match self.begin_clear(
            action,
            scope_kind,
            self.selected_role_id,
            self.timeline_generation,
            clear_generation,
        ) {
            ClearStep::Finished(outcome) => outcome,
            ClearStep::Started => self.clear_continue(),
        }
    }

    /// 兼容旧单角色清除 begin。
    pub fn clear_begin(&mut self, action: ClearAction, clear_generation: u64) -> ClearStep {
        self.begin_clear(
            action,
            ClearScopeKind::Current,
            self.selected_role_id,
            self.timeline_generation,
            clear_generation,
        )
    }

    pub fn begin_clear(
        &mut self,
        action: ClearAction,
        scope_kind: ClearScopeKind,
        role_id: u64,
        timeline_generation: u64,
        clear_generation: u64,
    ) -> ClearStep {
        if !self.loaded {
            return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked, None));
        }
        if !self.token_matches(role_id, timeline_generation, clear_generation) {
            return ClearStep::Finished(self.clear_outcome(ClearResult::Stale, None));
        }
        match action {
            ClearAction::Start => {
                if self.clear_state != ClearState::Ready || self.role_loading {
                    return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked, None));
                }
                let blocked = match scope_kind {
                    ClearScopeKind::Current => self.compute_clear_current_block_reason().is_some(),
                    ClearScopeKind::All => self.compute_clear_all_block_reason().is_some(),
                };
                if blocked {
                    return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked, None));
                }
                let scope = match scope_kind {
                    ClearScopeKind::Current => ClearScope::current(self.selected_role_id),
                    ClearScopeKind::All => {
                        let ids: Vec<u64> = self
                            .settings_state
                            .summary()
                            .map(|summary| summary.roles.iter().map(|role| role.id).collect())
                            .unwrap_or_else(|| vec![self.selected_role_id]);
                        ClearScope::all(ids)
                    }
                };
                self.clear_generation += 1;
                self.clear_state = ClearState::Clearing;
                self.clear_committed = false;
                self.clear_start_uncertain = true;
                self.clear_epoch_counted = true;
                self.clear_scope = Some(scope);
                self.clear_files_confirmed = false;
                self.pending_clear_action = Some(action);
                ClearStep::Started
            }
            ClearAction::Retry => {
                if self.clear_state != ClearState::Incomplete {
                    return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked, None));
                }
                self.clear_state = ClearState::Clearing;
                self.pending_clear_action = Some(action);
                ClearStep::Started
            }
            ClearAction::Recheck => {
                if self.clear_state != ClearState::PendingVerification {
                    return ClearStep::Finished(self.clear_outcome(ClearResult::Blocked, None));
                }
                self.clear_state = ClearState::Clearing;
                self.pending_clear_action = Some(action);
                ClearStep::Started
            }
        }
    }

    pub fn clear_continue(&mut self) -> ClearOutcome {
        let Some(action) = self.pending_clear_action.take() else {
            return self.clear_outcome(ClearResult::Blocked, None);
        };
        match action {
            ClearAction::Start => self.continue_start_clear(),
            ClearAction::Retry | ClearAction::Recheck => self.continue_pending_clear(),
        }
    }

    fn continue_start_clear(&mut self) -> ClearOutcome {
        let Some(scope) = self.clear_scope.clone() else {
            self.clear_state = ClearState::Ready;
            return self.clear_outcome(ClearResult::Blocked, None);
        };
        match self.store.write_clear_marker(&scope) {
            MarkerWriteOutcome::NotWritten => {
                self.clear_state = ClearState::Ready;
                self.clear_committed = false;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = false;
                self.clear_scope = None;
                self.clear_files_confirmed = false;
                self.clear_outcome(ClearResult::NotStarted, None)
            }
            MarkerWriteOutcome::Written => {
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = true;
                self.run_committed_clear(&scope)
            }
            MarkerWriteOutcome::Unknown => {
                self.clear_state = ClearState::PendingVerification;
                self.clear_committed = false;
                self.clear_start_uncertain = true;
                self.clear_epoch_counted = true;
                self.clear_outcome(ClearResult::PendingVerification, Some(scope))
            }
        }
    }

    fn continue_pending_clear(&mut self) -> ClearOutcome {
        match self.store.check_clear_marker() {
            ClearMarkerState::Present(scope) => {
                if !self.clear_epoch_counted {
                    self.clear_generation += 1;
                    self.clear_epoch_counted = true;
                }
                self.clear_scope = Some(scope.clone());
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.run_committed_clear(&scope)
            }
            ClearMarkerState::Unknown => {
                self.clear_state = ClearState::PendingVerification;
                let scope = self.clear_scope.clone();
                self.clear_outcome(ClearResult::PendingVerification, scope)
            }
            ClearMarkerState::Absent => {
                let known_scope = self.clear_scope.clone();
                let committed = self.clear_committed;
                let uncertain_start = self.clear_start_uncertain;
                if committed {
                    if let Some(scope) = &known_scope {
                        let mut all_absent = true;
                        let mut unknown = false;
                        for role in &scope.targets {
                            for check in [
                                self.store.has_role_conversation_files(*role),
                                self.memory_store.has_role_data(*role),
                            ] {
                                match check {
                                    Some(false) => {}
                                    Some(true) => all_absent = false,
                                    None => unknown = true,
                                }
                            }
                        }
                        if unknown {
                            self.clear_state = ClearState::PendingVerification;
                            return self.clear_outcome(
                                ClearResult::PendingVerification,
                                Some(scope.clone()),
                            );
                        }
                        if all_absent {
                            self.clear_state = ClearState::Ready;
                            self.clear_committed = false;
                            self.clear_start_uncertain = false;
                            self.clear_epoch_counted = false;
                            self.clear_files_confirmed = false;
                            self.clear_scope = None;
                            let outcome =
                                self.clear_outcome(ClearResult::Cleared, Some(scope.clone()));
                            self.after_clear_success(scope);
                            return outcome;
                        }
                    }
                }
                let result;
                let outcome_scope;
                if uncertain_start {
                    result = ClearResult::NotStarted;
                    outcome_scope = None;
                } else {
                    if factor_reload_needed(self.settings_state.clone()) {
                        self.reload_settings_and_selected_role(false);
                    } else if committed {
                        if let Some(scope) = &known_scope {
                            for role in &scope.targets {
                                if self.roles.contains_key(role) {
                                    self.roles.remove(role);
                                    self.load_role_state(*role);
                                }
                            }
                        }
                        if !self.roles.contains_key(&self.selected_role_id) {
                            self.load_role_state(self.selected_role_id);
                        }
                        self.refresh_clear_blocks();
                    } else if self.roles.is_empty() {
                        self.reload_settings_and_selected_role(false);
                    }
                    result = ClearResult::Restored;
                    outcome_scope = known_scope;
                }
                self.clear_state = ClearState::Ready;
                self.clear_committed = false;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = false;
                self.clear_files_confirmed = false;
                self.clear_scope = None;
                self.refresh_clear_blocks();
                self.clear_outcome(result, outcome_scope)
            }
        }
    }

    fn run_committed_clear(&mut self, scope: &ClearScope) -> ClearOutcome {
        self.pending_organize_preview.clear();
        for role in &scope.targets {
            self.invalidate_role_for_clear(*role);
        }
        if !self.transport.revoke_writes(
            self.clear_generation.saturating_sub(1),
            &scope.targets,
            CLEAR_REVOKE_TIMEOUT_MS,
        ) {
            self.clear_state = ClearState::Incomplete;
            self.clear_committed = true;
            self.clear_start_uncertain = false;
            self.clear_epoch_counted = true;
            return self.clear_outcome(ClearResult::Incomplete, Some(scope.clone()));
        }
        let mut all_cleared = true;
        for role in &scope.targets {
            if self.store.clear_role_files(*role) != ClearFilesOutcome::Cleared {
                all_cleared = false;
                break;
            }
        }
        if all_cleared {
            for role in &scope.targets {
                if self.memory_store.clear_role(*role) != MemoryClearOutcome::Cleared {
                    all_cleared = false;
                    break;
                }
            }
        }
        if !all_cleared {
            self.clear_state = ClearState::Incomplete;
            self.clear_committed = true;
            self.clear_start_uncertain = false;
            self.clear_epoch_counted = true;
            return self.clear_outcome(ClearResult::Incomplete, Some(scope.clone()));
        }
        self.clear_files_confirmed = true;
        match self.store.remove_clear_marker() {
            MarkerRemovalOutcome::RemovedSynced => {
                self.clear_state = ClearState::Ready;
                self.clear_committed = false;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = false;
                self.clear_files_confirmed = false;
                self.clear_scope = None;
                let outcome = self.clear_outcome(ClearResult::Cleared, Some(scope.clone()));
                self.after_clear_success(scope);
                outcome
            }
            MarkerRemovalOutcome::RemovedUnsynced | MarkerRemovalOutcome::Unknown => {
                self.clear_state = ClearState::PendingVerification;
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = true;
                self.clear_outcome(ClearResult::PendingVerification, Some(scope.clone()))
            }
            MarkerRemovalOutcome::StillPresent => {
                self.clear_state = ClearState::Incomplete;
                self.clear_committed = true;
                self.clear_start_uncertain = false;
                self.clear_epoch_counted = true;
                self.clear_outcome(ClearResult::Incomplete, Some(scope.clone()))
            }
        }
    }

    fn after_clear_success(&mut self, scope: &ClearScope) {
        if matches!(
            self.settings_state,
            SettingsState::Unreadable | SettingsState::Newer
        ) {
            self.reload_settings_and_selected_role(false);
        }
        for role in &scope.targets {
            if self.roles.contains_key(role) {
                self.reload_memory_state(*role);
            }
        }
        if !self.roles.contains_key(&self.selected_role_id) {
            self.load_role_state(self.selected_role_id);
        }
        self.pending_organize_preview.clear();
        self.refresh_clear_blocks();
    }

    fn invalidate_role_for_clear(&mut self, role_id: u64) {
        self.requests.invalidate_timeline(TimelineId::new(role_id));
        self.invalidate_role_ephemera(role_id);
        if self
            .active_request
            .is_some_and(|active| active.role_id == role_id)
        {
            self.active_request = None;
            self.stream_parser = None;
            self.attempt_stream = false;
        }
        if let Some(state) = self.roles.get_mut(&role_id) {
            state.conversation = Some(Conversation::new());
            state.unavailable = None;
            state.corrupted = false;
            state.stream = None;
            state.loaded = true;
            state.memory = MemoryRoleState::unverified(
                state.memory.memory_revision,
                state.memory.native_revision,
            );
        }
    }
}

/// 设置异常（Unreadable/Newer）或未加载设置时，清除恢复后需重新读取设置。
fn factor_reload_needed(settings: SettingsState) -> bool {
    matches!(settings, SettingsState::Unreadable | SettingsState::Newer)
}

fn merge_clear_blocks(
    chat: Option<ClearBlockReason>,
    memory: Option<ClearBlockReason>,
) -> Option<ClearBlockReason> {
    let blocks = [chat, memory];
    if blocks.contains(&Some(ClearBlockReason::UnsupportedVersion)) {
        Some(ClearBlockReason::UnsupportedVersion)
    } else if blocks.contains(&Some(ClearBlockReason::Storage)) {
        Some(ClearBlockReason::Storage)
    } else {
        None
    }
}

fn correction_rejection(error: memory::MemoryError) -> MemoryWriteRejection {
    match error {
        memory::MemoryError::EntryNotFound => MemoryWriteRejection::EntryNotFound,
        memory::MemoryError::EntryNotEditable => MemoryWriteRejection::EntryNotEditable,
        memory::MemoryError::TextTooLong => MemoryWriteRejection::TextTooLong,
        memory::MemoryError::EndTimeInvalid => MemoryWriteRejection::EndTimeInvalid,
        _ => MemoryWriteRejection::Storage,
    }
}

fn proposal_entry_view(entry: &memory::ProposedEntry) -> MemoryProposalEntryView {
    MemoryProposalEntryView {
        title: entry.title.clone(),
        body: entry.body.clone(),
        kind: entry.kind,
        time: entry.time.clone(),
        participants: entry.participants.clone(),
        tags: entry.tags.clone(),
        source_turns: entry.source_turns.clone(),
    }
}

fn now_utc_iso8601() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds_of_day / 3_600,
        (seconds_of_day % 3_600) / 60,
        seconds_of_day % 60
    )
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::conversation::Role;
    use crate::chat::memory_store::MemoryStoreFaults;
    use crate::chat::protocol::{
        Avatar, ReasoningEffort, RoleSummary, ServiceChoice, ServiceSummary, SettingsSummary,
        DEFAULT_BASE_URL, DEFAULT_MODEL,
    };
    use crate::chat::requests::{HandoverState, SendStage};
    use crate::chat::store::StoreFaults;
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("mina-roles-{}-{n}", std::process::id()));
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
        role_id: u64,
        service_id: u64,
        credential_version: u64,
        endpoint_url: String,
        request_body: String,
    }

    struct SettingsFake {
        summary: SettingsState,
        save_responses: VecDeque<Result<SettingsState, SaveSettingsError>>,
        select_responses: VecDeque<Result<SettingsState, SaveSettingsError>>,
        recheck_responses: VecDeque<SettingsState>,
        profile: String,
        read_profile_responses: VecDeque<ProfileRead>,
        save_profile_responses: VecDeque<Result<SettingsState, SaveProfileError>>,
        profile_save_requests: Vec<String>,
        save_requests: Vec<String>,
        select_calls: Vec<(u64, u64)>,
        summary_calls: usize,
        recheck_calls: usize,
        profile_read_calls: usize,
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
            fake.save_requests.push(request_json.to_string());
            if let Some(response) = fake.save_responses.pop_front() {
                response
            } else {
                Ok(fake.summary.clone())
            }
        }

        fn select_role(
            &mut self,
            role_id: u64,
            settings_version: u64,
        ) -> Result<SettingsState, SaveSettingsError> {
            let mut fake = self.0.lock().unwrap();
            fake.select_calls.push((role_id, settings_version));
            if let Some(response) = fake.select_responses.pop_front() {
                response
            } else {
                Ok(fake.summary.clone())
            }
        }

        fn recheck(&mut self) -> SettingsState {
            let mut fake = self.0.lock().unwrap();
            fake.recheck_calls += 1;
            if let Some(state) = fake.recheck_responses.pop_front() {
                state
            } else {
                fake.summary.clone()
            }
        }

        fn read_profile(&mut self) -> ProfileRead {
            let mut fake = self.0.lock().unwrap();
            fake.profile_read_calls += 1;
            if let Some(response) = fake.read_profile_responses.pop_front() {
                response
            } else {
                ProfileRead::Text(fake.profile.clone())
            }
        }

        fn save_profile(&mut self, profile: &str) -> Result<SettingsState, SaveProfileError> {
            let mut fake = self.0.lock().unwrap();
            fake.profile_save_requests.push(profile.to_string());
            if let Some(response) = fake.save_profile_responses.pop_front() {
                response
            } else {
                fake.profile = profile.to_string();
                Ok(fake.summary.clone())
            }
        }
    }

    struct TransportFake {
        sends: Vec<SendCall>,
        fail_jni: bool,
        revoke_calls: Vec<(u64, Vec<u64>, u64)>,
        revoke_results: VecDeque<bool>,
    }

    #[derive(Clone)]
    struct TransportHandle(Arc<Mutex<TransportFake>>);

    impl TransportGateway for TransportHandle {
        fn send(
            &mut self,
            request_id: u64,
            attempt_id: u64,
            clear_generation: u64,
            role_id: u64,
            service_id: u64,
            credential_version: u64,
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
                role_id,
                service_id,
                credential_version,
                endpoint_url: endpoint_url.to_string(),
                request_body: request_body.to_string(),
            });
            Ok(())
        }

        fn revoke_writes(
            &mut self,
            up_to_generation: u64,
            targets: &[u64],
            timeout_ms: u64,
        ) -> bool {
            let mut fake = self.0.lock().unwrap();
            fake.revoke_calls
                .push((up_to_generation, targets.to_vec(), timeout_ms));
            if fake.revoke_results.is_empty() {
                true
            } else {
                fake.revoke_results.pop_front().unwrap()
            }
        }
    }

    fn role(
        id: u64,
        name: &str,
        avatar: Avatar,
        service_id: Option<u64>,
        configured: bool,
        effort: Option<protocol::ReasoningEffort>,
    ) -> RoleSummary {
        RoleSummary {
            id,
            name: name.to_string(),
            avatar,
            model: DEFAULT_MODEL.to_string(),
            reasoning_effort: effort,
            service_id,
            configured,
        }
    }

    fn default_summary(selected: u64, version: u64) -> SettingsSummary {
        let roles = vec![
            role(0, "mina", Avatar::Sun, None, false, None),
            role(
                1,
                "阿禾",
                Avatar::Moon,
                Some(1),
                true,
                Some(protocol::ReasoningEffort::High),
            ),
            role(
                2,
                "小满",
                Avatar::Leaf,
                Some(1),
                true,
                Some(protocol::ReasoningEffort::High),
            ),
        ];
        let services = vec![ServiceSummary {
            id: 1,
            base_url: DEFAULT_BASE_URL.to_string(),
            source: DEFAULT_BASE_URL.to_string(),
            has_key: true,
            credential_version: 2,
            role_count: 2,
        }];
        let selected_role_prompt = match selected {
            1 => "设定一",
            2 => "设定二",
            _ => "",
        };
        SettingsSummary {
            settings_version: version,
            selected_role_id: selected,
            roles,
            services,
            stream_enabled: true,
            selected_role_prompt: selected_role_prompt.to_string(),
        }
    }

    fn default_state(selected: u64, version: u64) -> SettingsState {
        SettingsState::Ok(default_summary(selected, version))
    }

    /// 旧单角色回归风格：选中角色已配置、无角色设定/思考档位、流式按参数。
    fn plain_state(selected: u64, stream: bool) -> SettingsState {
        let mut summary = default_summary(selected, 1);
        for role in &mut summary.roles {
            role.reasoning_effort = None;
        }
        summary.selected_role_prompt.clear();
        summary.stream_enabled = stream;
        SettingsState::Ok(summary)
    }

    fn with_new_role(
        mut summary: SettingsSummary,
        id: u64,
        name: &str,
        version: u64,
        selected: u64,
    ) -> SettingsState {
        summary.roles.push(role(
            id,
            name,
            Avatar::Star,
            Some(1),
            true,
            Some(protocol::ReasoningEffort::High),
        ));
        if let Some(service) = summary.services.iter_mut().find(|service| service.id == 1) {
            service.role_count += 1;
        }
        summary.settings_version = version;
        summary.selected_role_id = selected;
        summary.selected_role_prompt = "新设定".to_string();
        SettingsState::Ok(summary)
    }

    fn create_draft(expected_version: u64, name: &str) -> RoleSaveDraft {
        RoleSaveDraft {
            role_id: None,
            name: name.to_string(),
            avatar: Avatar::Star,
            role_prompt: "新设定".to_string(),
            model: DEFAULT_MODEL.to_string(),
            reasoning_effort: Some(protocol::ReasoningEffort::High),
            service: ServiceChoice::Existing(1),
            update_service_key: None,
            stream_enabled: None,
            expected_settings_version: expected_version,
        }
    }

    fn edit_draft(role_id: u64, expected_version: u64, name: &str) -> RoleSaveDraft {
        RoleSaveDraft {
            role_id: Some(role_id),
            ..create_draft(expected_version, name)
        }
    }

    fn completed_conversation_bytes(user: &str, reply: &str) -> Vec<u8> {
        let mut conversation = Conversation::new();
        conversation.begin_new_turn(user).unwrap();
        conversation.complete_turn(1, reply.to_string()).unwrap();
        serde_json::to_vec(&conversation).unwrap()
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

    struct Harness {
        _dir: TempDir,
        chat_dir: PathBuf,
        controller: ChatController,
        settings: SettingsHandle,
        transport: TransportHandle,
    }

    impl Harness {
        fn new(initial: SettingsState) -> Self {
            let dir = TempDir::new();
            let chat_dir = dir.0.join("chat");
            let (controller, settings, transport) = build_controller(&chat_dir, initial);
            Self {
                _dir: dir,
                chat_dir,
                controller,
                settings,
                transport,
            }
        }

        fn load(mut self) -> Self {
            self.controller.load();
            self
        }

        fn store(&self) -> &Store {
            &self.controller.store
        }

        fn memory_store(&self) -> &MemoryStore {
            &self.controller.memory_store
        }

        fn memory_role_dir(&self, role_id: u64) -> PathBuf {
            self.chat_dir
                .parent()
                .map(|parent| parent.join("memory"))
                .unwrap_or_else(|| self.chat_dir.join("memory"))
                .join(format!("role-{role_id}"))
        }

        fn set_memory_faults(&self, faults: MemoryStoreFaults) {
            self.controller.memory_store.set_faults(faults);
        }

        fn clear_memory_faults(&self) {
            self.controller.memory_store.clear_faults();
        }

        fn set_save_responses(&self, responses: Vec<Result<SettingsState, SaveSettingsError>>) {
            self.settings.0.lock().unwrap().save_responses = responses.into();
        }

        fn set_summary(&self, state: SettingsState) {
            self.settings.0.lock().unwrap().summary = state;
        }

        fn set_select_responses(&self, responses: Vec<Result<SettingsState, SaveSettingsError>>) {
            self.settings.0.lock().unwrap().select_responses = responses.into();
        }

        fn set_recheck_responses(&self, responses: Vec<SettingsState>) {
            self.settings.0.lock().unwrap().recheck_responses = responses.into();
        }

        fn set_profile(&self, text: &str) {
            self.settings.0.lock().unwrap().profile = text.to_string();
        }

        fn set_read_profile_responses(&self, responses: Vec<ProfileRead>) {
            self.settings.0.lock().unwrap().read_profile_responses = responses.into();
        }

        fn set_save_profile_responses(
            &self,
            responses: Vec<Result<SettingsState, SaveProfileError>>,
        ) {
            self.settings.0.lock().unwrap().save_profile_responses = responses.into();
        }

        fn profile_save_requests(&self) -> Vec<String> {
            self.settings
                .0
                .lock()
                .unwrap()
                .profile_save_requests
                .clone()
        }

        fn profile_read_calls(&self) -> usize {
            self.settings.0.lock().unwrap().profile_read_calls
        }

        fn summary_calls(&self) -> usize {
            self.settings.0.lock().unwrap().summary_calls
        }

        fn save_requests(&self) -> Vec<String> {
            self.settings.0.lock().unwrap().save_requests.clone()
        }

        fn select_calls(&self) -> Vec<(u64, u64)> {
            self.settings.0.lock().unwrap().select_calls.clone()
        }

        fn sends(&self) -> Vec<SendCall> {
            self.transport.0.lock().unwrap().sends.clone()
        }

        fn last_send(&self) -> SendCall {
            self.sends().last().cloned().unwrap()
        }

        fn revoke_calls(&self) -> Vec<(u64, Vec<u64>, u64)> {
            self.transport.0.lock().unwrap().revoke_calls.clone()
        }

        fn set_revoke_results(&self, results: Vec<bool>) {
            self.transport.0.lock().unwrap().revoke_results = results.into();
        }

        fn role_path(&self, role_id: u64) -> PathBuf {
            if role_id == 0 {
                self.chat_dir.join("conversation.v1.json")
            } else {
                self.chat_dir
                    .join(format!("role-{role_id}"))
                    .join("conversation.v1.json")
            }
        }

        fn write_role(&self, role_id: u64, bytes: &[u8]) {
            let path = self.role_path(role_id);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, bytes).unwrap();
        }

        fn on_disk(&self, role_id: u64) -> Option<Conversation> {
            let bytes = fs::read(self.role_path(role_id)).ok()?;
            Some(serde_json::from_slice(&bytes).unwrap())
        }

        fn on_disk_bytes(&self, role_id: u64) -> Option<Vec<u8>> {
            fs::read(self.role_path(role_id)).ok()
        }

        fn set_fail_jni(&self, fail: bool) {
            self.transport.0.lock().unwrap().fail_jni = fail;
        }

        fn save_calls(&self) -> usize {
            self.settings.0.lock().unwrap().save_requests.len()
        }

        fn reopen(
            &self,
            initial: SettingsState,
        ) -> (ChatController, SettingsHandle, TransportHandle) {
            build_controller(&self.chat_dir, initial)
        }

        fn role_tmp_path(&self, role_id: u64) -> PathBuf {
            if role_id == 0 {
                self.chat_dir.join("conversation.v1.json.tmp")
            } else {
                self.chat_dir
                    .join(format!("role-{role_id}"))
                    .join("conversation.v1.json.tmp")
            }
        }

        fn sabotage_role_writes(&self, role_id: u64) {
            fs::create_dir_all(self.role_tmp_path(role_id)).unwrap();
        }

        fn repair_role_writes(&self, role_id: u64) {
            let _ = fs::remove_dir_all(self.role_tmp_path(role_id));
        }
    }

    fn build_controller(
        chat_dir: &Path,
        initial: SettingsState,
    ) -> (ChatController, SettingsHandle, TransportHandle) {
        let settings = SettingsHandle(Arc::new(Mutex::new(SettingsFake {
            summary: initial,
            save_responses: VecDeque::new(),
            select_responses: VecDeque::new(),
            recheck_responses: VecDeque::new(),
            profile: String::new(),
            read_profile_responses: VecDeque::new(),
            save_profile_responses: VecDeque::new(),
            profile_save_requests: Vec::new(),
            save_requests: Vec::new(),
            select_calls: Vec::new(),
            summary_calls: 0,
            recheck_calls: 0,
            profile_read_calls: 0,
        })));
        let transport = TransportHandle(Arc::new(Mutex::new(TransportFake {
            sends: Vec::new(),
            fail_jni: false,
            revoke_calls: Vec::new(),
            revoke_results: VecDeque::new(),
        })));
        let controller = ChatController::new(
            Store::new(chat_dir.to_path_buf()),
            MemoryStore::new(
                chat_dir
                    .parent()
                    .map(|parent| parent.join("memory"))
                    .unwrap_or_else(|| chat_dir.join("memory")),
            ),
            Box::new(settings.clone()),
            Box::new(transport.clone()),
        );
        (controller, settings, transport)
    }

    fn send_complete(harness: &mut Harness, user: &str, reply: &str) -> SendCall {
        assert!(matches!(
            harness.controller.send_message(user),
            SendOutcome::Accepted { .. }
        ));
        let send = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result(reply));
        send
    }

    fn begin_organize(harness: &mut Harness) -> (MemoryScopeToken, MemoryOrganizePreview, u64) {
        let token = harness.controller.memory_scope_token();
        let preview = match harness.controller.request_memory_organize_preview(token) {
            MemoryOrganizePreviewOutcome::Preview(preview) => preview,
            other => panic!("preview failed: {other:?}"),
        };
        let request_id = match harness
            .controller
            .request_memory_organize_start(token, preview.preview_id)
        {
            MemoryOrganizeStartOutcome::Started { request_id } => request_id,
            other => panic!("start failed: {other:?}"),
        };
        (token, preview, request_id)
    }

    fn seed_memory_entry(
        harness: &Harness,
        role_id: u64,
        title: &str,
        body: &str,
        turn: u64,
    ) -> MemorySnapshot {
        let anchors = BTreeMap::from([(
            turn,
            vec![
                SourceRef {
                    turn_number: turn,
                    message_id: turn * 2 - 1,
                    fingerprint: 1,
                },
                SourceRef {
                    turn_number: turn,
                    message_id: turn * 2,
                    fingerprint: 1,
                },
            ],
        )]);
        let draft = MemoryProposalDraft::Add {
            entry: memory::ProposedEntry {
                title: title.to_string(),
                body: body.to_string(),
                kind: MemoryKind::UserStatement,
                time: "现在".to_string(),
                participants: vec!["你".to_string()],
                tags: vec!["测试".to_string()],
                source_turns: vec![turn],
            },
        };
        let snapshot = memory::apply_proposal_selection(
            &MemorySnapshot::empty(),
            &[draft],
            &[0],
            &[turn],
            &anchors,
            &memory_organize::source_label(&[turn]),
            "2026-12-31T12:00:00Z",
        )
        .unwrap();
        assert_eq!(
            harness.memory_store().commit(role_id, &snapshot),
            MemoryCommit::Committed { memory_revision: 1 }
        );
        snapshot
    }

    fn seed_context_memory_entry(
        harness: &Harness,
        role_id: u64,
        title: &str,
        body: &str,
        tags: Vec<String>,
        turn: u64,
        user: &str,
        reply: &str,
    ) -> MemorySnapshot {
        let fingerprint = memory::turn_fingerprint(user, reply);
        let anchors = BTreeMap::from([(
            turn,
            vec![
                SourceRef {
                    turn_number: turn,
                    message_id: turn * 2 - 1,
                    fingerprint,
                },
                SourceRef {
                    turn_number: turn,
                    message_id: turn * 2,
                    fingerprint,
                },
            ],
        )]);
        let draft = MemoryProposalDraft::Add {
            entry: memory::ProposedEntry {
                title: title.to_string(),
                body: body.to_string(),
                kind: MemoryKind::UserStatement,
                time: "现在".to_string(),
                participants: vec!["你".to_string()],
                tags,
                source_turns: vec![turn],
            },
        };
        let snapshot = memory::apply_proposal_selection(
            &MemorySnapshot::empty(),
            &[draft],
            &[0],
            &[turn],
            &anchors,
            &memory_organize::source_label(&[turn]),
            "2026-12-31T12:00:00Z",
        )
        .unwrap();
        assert_eq!(
            harness.memory_store().commit(role_id, &snapshot),
            MemoryCommit::Committed { memory_revision: 1 }
        );
        snapshot
    }

    #[test]
    fn startup_checks_marker_before_settings_and_recovers_scope() {
        let harness = Harness::new(default_state(1, 1));
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
        harness.write_role(2, &completed_conversation_bytes("other", "reply"));
        assert_eq!(
            harness
                .store()
                .write_clear_marker(&ClearScope::all([0, 1, 2])),
            MarkerWriteOutcome::Written
        );
        harness.set_revoke_results(vec![false]);
        let mut harness = harness;
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::Incomplete);
        assert_eq!(snapshot.clear_generation, 2);
        assert_eq!(harness.summary_calls(), 0);
        assert!(matches!(snapshot.settings, SettingsState::Unreadable));
        assert_eq!(harness.revoke_calls(), vec![(1, vec![0, 1, 2], 5_000)]);
        assert!(harness.role_path(1).exists());
        assert!(harness.role_path(2).exists());

        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Retry,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.scope, Some(ClearScope::all([0, 1, 2])));
        assert_eq!(outcome.clear_generation, 2);
        assert_eq!(harness.summary_calls(), 1);
        assert_eq!(
            harness.revoke_calls(),
            vec![(1, vec![0, 1, 2], 5_000), (1, vec![0, 1, 2], 5_000)]
        );
        assert!(!harness.role_path(1).exists());
        assert!(!harness.role_path(2).exists());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert_eq!(snapshot.selected_role_id, 1);
        assert!(matches!(snapshot.settings, SettingsState::Ok(_)));
    }

    #[test]
    fn startup_missing_settings_defaults_and_unknown_role_dirs_are_unreadable() {
        let harness =
            Harness::new(SettingsState::Missing(SettingsSummary::missing_default())).load();
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 0);
        assert!(matches!(snapshot.settings, SettingsState::Missing(_)));
        assert_eq!(snapshot.messages().len(), 0);
        assert_eq!(snapshot.clear_current_block_reason, None);
        assert_eq!(snapshot.clear_all_block_reason, None);

        let mut harness = Harness::new(SettingsState::Missing(SettingsSummary::missing_default()));
        fs::create_dir_all(harness.chat_dir.join("role-1")).unwrap();
        fs::write(
            harness.chat_dir.join("role-1").join("conversation.v1.json"),
            b"{}",
        )
        .unwrap();
        let snapshot = harness.controller.load();
        assert!(matches!(snapshot.settings, SettingsState::Unreadable));
        assert_eq!(
            snapshot.conversation,
            ConversationView::Unavailable(UnavailableReason::Storage)
        );
        assert_eq!(
            snapshot.clear_current_block_reason,
            Some(ClearBlockReason::Storage)
        );
        assert_eq!(
            snapshot.clear_all_block_reason,
            Some(ClearBlockReason::Storage)
        );
        assert!(harness.chat_dir.join("role-1").exists());
    }

    #[test]
    fn settings_anomaly_hides_history_and_recheck_reloads_new_generation() {
        let harness = Harness::new(SettingsState::Unreadable);
        let mut harness = harness;
        let snapshot = harness.controller.load();
        assert!(matches!(snapshot.settings, SettingsState::Unreadable));
        assert_eq!(
            snapshot.conversation,
            ConversationView::Unavailable(UnavailableReason::Storage)
        );
        assert_eq!(
            snapshot.clear_current_block_reason,
            Some(ClearBlockReason::Storage)
        );
        assert_eq!(snapshot.timeline_generation, 1);
        assert_eq!(
            harness.controller.send_message("x"),
            SendOutcome::Rejected(SendRejection::Unavailable)
        );
        assert_eq!(
            harness.controller.switch_role(1, 1, 1),
            SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable)
        );
        assert_eq!(
            harness.controller.request_save_role(create_draft(0, "新")),
            RoleSaveOutcome::Rejected(RoleSaveRejection::RolesUnavailable)
        );
        harness.set_recheck_responses(vec![default_state(1, 1)]);
        assert_eq!(
            harness.controller.request_recheck_roles(),
            RecheckRolesOutcome::Reloaded
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 1);
        assert_eq!(snapshot.timeline_generation, 2);
        assert!(matches!(snapshot.settings, SettingsState::Ok(_)));
        assert_eq!(snapshot.clear_current_block_reason, None);

        let mut harness = Harness::new(SettingsState::Newer).load();
        let snapshot = harness.controller.snapshot();
        assert!(snapshot.settings.is_newer());
        assert_eq!(
            snapshot.conversation,
            ConversationView::Unavailable(UnavailableReason::UnsupportedVersion)
        );
        assert_eq!(
            snapshot.clear_current_block_reason,
            Some(ClearBlockReason::UnsupportedVersion)
        );
        assert_eq!(
            harness.controller.request_recheck_roles(),
            RecheckRolesOutcome::Newer
        );
    }

    #[test]
    fn send_locks_role_service_credentials_and_global_single_flight() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        let token = harness.controller.request_scope_token();
        let outcome = harness.controller.send_message_with_token(
            "hello",
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        );
        assert_eq!(outcome, SendOutcome::Accepted { attempt_id: 1 });
        let send = harness.last_send();
        assert_eq!(send.role_id, 1);
        assert_eq!(send.service_id, 1);
        assert_eq!(send.credential_version, 2);
        assert_eq!(send.clear_generation, 1);
        assert_eq!(
            send.endpoint_url,
            format!("{DEFAULT_BASE_URL}/chat/completions")
        );
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], DEFAULT_MODEL);
        assert_eq!(value["stream"], true);
        assert_eq!(value["reasoning_effort"], "high");
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "hello".to_string())
            ]
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.in_flight_role_id, Some(1));
        assert!(snapshot.is_pending());
        assert!(!snapshot.settings_enabled());
        assert_eq!(
            harness.controller.send_message("again"),
            SendOutcome::Rejected(SendRejection::Busy)
        );
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("ok"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(snapshot.messages().len(), 2);
        assert!(snapshot.settings_enabled());
        assert_eq!(harness.on_disk(1).unwrap().messages.len(), 2);

        let mut harness = Harness::new(default_state(0, 1)).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
    }

    #[test]
    fn switch_two_phase_keeps_inflight_role_and_routes_callbacks_to_owner() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.write_role(2, &completed_conversation_bytes("B old", "B reply"));
        let token = harness.controller.request_scope_token();
        harness.controller.send_message_with_token(
            "A question",
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        );
        let active = harness.last_send();
        let timeline = harness.controller.timeline_generation();
        let clear = harness.controller.clear_generation();
        let step = harness.controller.switch_begin(2, timeline, clear);
        assert_eq!(step, SwitchStep::Started);
        let loading = harness.controller.snapshot();
        assert!(loading.role_loading);
        assert_eq!(loading.phase(), ChatPhase::Loading);
        assert_eq!(loading.conversation, ConversationView::Loading);
        assert_eq!(loading.in_flight_role_id, Some(1));
        assert_eq!(
            harness
                .controller
                .send_message_with_token("x", 1, timeline, clear),
            SendOutcome::Rejected(SendRejection::Busy)
        );
        assert_eq!(
            harness.controller.switch_role(1, timeline, clear),
            SwitchOutcome::Rejected(SwitchRejection::Busy)
        );
        harness.set_select_responses(vec![Ok(default_state(2, 2))]);
        assert_eq!(
            harness.controller.switch_continue(),
            SwitchOutcome::Switched { role_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 2);
        assert_eq!(snapshot.timeline_generation, timeline + 1);
        assert!(!snapshot.role_loading);
        assert_eq!(snapshot.in_flight_role_id, Some(1));
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].text, "B old");
        assert!(snapshot.stream().is_none());

        harness.controller.on_request_stream_data(
            RequestId::new(active.request_id),
            &stream_content("A reply"),
        );
        assert!(harness.controller.snapshot().stream().is_none());
        harness
            .controller
            .on_request_stream_data(RequestId::new(active.request_id), &stream_finish("stop"));
        harness
            .controller
            .on_request_result(RequestId::new(active.request_id), &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 2);
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(snapshot.messages()[0].text, "B old");
        assert_eq!(
            harness.on_disk(1).unwrap().messages.last().unwrap().text,
            "A reply"
        );

        harness.set_select_responses(vec![Ok(default_state(1, 3))]);
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            harness.controller.switch_role(
                1,
                snapshot.timeline_generation,
                snapshot.clear_generation
            ),
            SwitchOutcome::Switched { role_id: 1 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 1);
        assert_eq!(snapshot.timeline_generation, timeline + 2);
        assert_eq!(snapshot.messages()[0].text, "A question");
        assert_eq!(snapshot.messages()[1].text, "A reply");
        assert!(!snapshot.is_pending());
    }

    #[test]
    fn switch_unknown_verifies_selected_and_maps_rejections() {
        let harness = Harness::new(default_state(1, 1));
        harness.write_role(2, &completed_conversation_bytes("B old", "B reply"));
        harness.set_select_responses(vec![Err(SaveSettingsError::Unknown)]);
        harness.set_recheck_responses(vec![default_state(2, 2)]);
        let mut harness = harness;
        harness.controller.load();
        assert_eq!(
            harness.controller.switch_role(2, 1, 1),
            SwitchOutcome::Switched { role_id: 2 }
        );
        assert_eq!(harness.controller.snapshot().selected_role_id, 2);
        assert_eq!(harness.select_calls(), vec![(2, 1)]);

        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.set_select_responses(vec![Err(SaveSettingsError::Stale)]);
        assert_eq!(
            harness.controller.switch_role(2, 1, 1),
            SwitchOutcome::Rejected(SwitchRejection::Stale)
        );
        harness.set_select_responses(vec![Err(SaveSettingsError::Storage)]);
        assert_eq!(
            harness.controller.switch_role(2, 1, 1),
            SwitchOutcome::Rejected(SwitchRejection::NotSaved)
        );
        harness.set_select_responses(vec![Err(SaveSettingsError::Unknown)]);
        harness.set_recheck_responses(vec![default_state(1, 1)]);
        assert_eq!(
            harness.controller.switch_role(2, 1, 1),
            SwitchOutcome::Rejected(SwitchRejection::NotSaved)
        );
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.set_select_responses(vec![Err(SaveSettingsError::Unknown)]);
        harness.set_recheck_responses(vec![SettingsState::Unreadable]);
        assert_eq!(
            harness.controller.switch_role(2, 1, 1),
            SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable)
        );
        assert!(matches!(
            harness.controller.snapshot().settings,
            SettingsState::Unreadable
        ));

        let mut harness = Harness::new(default_state(1, 1)).load();
        assert_eq!(
            harness.controller.switch_role(9, 1, 1),
            SwitchOutcome::Rejected(SwitchRejection::UnknownRole)
        );
        assert_eq!(
            harness.controller.switch_role(2, 0, 1),
            SwitchOutcome::Rejected(SwitchRejection::Stale)
        );
        assert_eq!(
            harness.controller.switch_role(1, 1, 1),
            SwitchOutcome::Unchanged
        );
    }

    #[test]
    fn save_role_create_edit_and_unknown_verification() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        let expected = with_new_role(default_summary(1, 1), 3, "小星", 2, 3);
        harness.set_save_responses(vec![Ok(expected.clone())]);
        assert_eq!(
            harness
                .controller
                .request_save_role(create_draft(1, "小星")),
            RoleSaveOutcome::Saved
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 3);
        assert_eq!(snapshot.timeline_generation, 2);
        assert!(snapshot.messages().is_empty());
        assert_eq!(harness.save_requests().len(), 1);
        let json: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(json["role"]["id"], Value::Null);
        assert_eq!(json["role"]["name"], "小星");

        let mut edited = match expected {
            SettingsState::Ok(summary) => summary,
            _ => unreachable!(),
        };
        edited.settings_version = 3;
        edited.roles.last_mut().unwrap().name = "小星2".to_string();
        harness.set_save_responses(vec![Ok(SettingsState::Ok(edited))]);
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(3, 2, "小星2")),
            RoleSaveOutcome::Saved
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 3);
        assert_eq!(snapshot.timeline_generation, 2);
        assert_eq!(
            harness
                .controller
                .request_save_role(create_draft(1, "过期")),
            RoleSaveOutcome::Rejected(RoleSaveRejection::Stale)
        );
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "hi",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { .. }
        ));
        assert_eq!(
            harness
                .controller
                .request_save_role(create_draft(3, "小星3")),
            RoleSaveOutcome::Rejected(RoleSaveRejection::Busy)
        );

        let mut harness = Harness::new(default_state(1, 1)).load();
        let expected = with_new_role(default_summary(1, 1), 3, "小星", 2, 3);
        harness.set_save_responses(vec![Err(SaveSettingsError::Unknown)]);
        harness.set_recheck_responses(vec![expected]);
        assert_eq!(
            harness
                .controller
                .request_save_role(create_draft(1, "小星")),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.controller.snapshot().selected_role_id, 3);

        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.set_save_responses(vec![Err(SaveSettingsError::Unknown)]);
        harness.set_recheck_responses(vec![default_state(1, 1)]);
        assert_eq!(
            harness
                .controller
                .request_save_role(create_draft(1, "小星")),
            RoleSaveOutcome::Rejected(RoleSaveRejection::Storage)
        );

        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.set_save_responses(vec![Err(SaveSettingsError::Unknown)]);
        harness.set_recheck_responses(vec![SettingsState::Unreadable]);
        assert_eq!(
            harness
                .controller
                .request_save_role(create_draft(1, "小星")),
            RoleSaveOutcome::Unverifiable
        );
        assert!(matches!(
            harness.controller.snapshot().settings,
            SettingsState::Unreadable
        ));
    }

    fn switch_to(harness: &mut Harness, role_id: u64, settings: SettingsState) -> SwitchOutcome {
        harness.set_select_responses(vec![Ok(settings)]);
        let snapshot = harness.controller.snapshot();
        harness.controller.switch_role(
            role_id,
            snapshot.timeline_generation,
            snapshot.clear_generation,
        )
    }

    #[test]
    fn clear_current_role_only_clears_selected_and_keeps_other_inflight() {
        let harness = Harness::new(default_state(2, 1));
        harness.write_role(1, &completed_conversation_bytes("A old", "A reply"));
        harness.write_role(2, &completed_conversation_bytes("B old", "B reply"));
        let mut harness = harness;
        harness.controller.load();
        assert_eq!(
            switch_to(&mut harness, 1, default_state(1, 2)),
            SwitchOutcome::Switched { role_id: 1 }
        );
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "A question",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { .. }
        ));
        let active = harness.last_send();
        assert_eq!(
            switch_to(&mut harness, 2, default_state(2, 3)),
            SwitchOutcome::Switched { role_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.messages()[0].text, "B old");
        assert_eq!(snapshot.in_flight_role_id, Some(1));
        let old_clear = snapshot.clear_generation;
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            old_clear,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.scope, Some(ClearScope::current(2)));
        assert_eq!(outcome.clear_generation, old_clear + 1);
        assert_eq!(harness.revoke_calls(), vec![(old_clear, vec![2], 5_000)]);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 2);
        assert_eq!(snapshot.messages().len(), 0);
        assert_eq!(snapshot.in_flight_role_id, Some(1));
        assert!(!harness.role_path(2).exists());
        assert!(harness.role_path(1).exists());

        harness.controller.on_request_stream_data(
            RequestId::new(active.request_id),
            &stream_content("A reply2"),
        );
        harness
            .controller
            .on_request_stream_data(RequestId::new(active.request_id), &stream_finish("stop"));
        harness
            .controller
            .on_request_result(RequestId::new(active.request_id), &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 2);
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(snapshot.messages().len(), 0);
        assert_eq!(
            harness.on_disk(1).unwrap().messages.last().unwrap().text,
            "A reply2"
        );
        let token = harness.controller.request_scope_token();
        assert!(harness
            .controller
            .request_list_view(token)
            .list
            .entries
            .is_empty());

        assert_eq!(
            switch_to(&mut harness, 1, default_state(1, 4)),
            SwitchOutcome::Switched { role_id: 1 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.messages().last().unwrap().text, "A reply2");
        let token = harness.controller.request_scope_token();
        assert_eq!(
            harness
                .controller
                .request_list_view(token)
                .list
                .entries
                .len(),
            1
        );
    }

    #[test]
    fn clear_all_revokes_all_targets_and_starts_empty() {
        let harness = Harness::new(default_state(1, 1));
        harness.write_role(1, &completed_conversation_bytes("A old", "A reply"));
        harness.write_role(2, &completed_conversation_bytes("B old", "B reply"));
        let mut harness = harness;
        harness.controller.load();
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "A question",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { .. }
        ));
        let active = harness.last_send();
        let snapshot = harness.controller.snapshot();
        let old_clear = snapshot.clear_generation;
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::All,
            old_clear,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.scope, Some(ClearScope::all([0, 1, 2])));
        assert_eq!(outcome.clear_generation, old_clear + 1);
        assert_eq!(
            harness.revoke_calls(),
            vec![(old_clear, vec![0, 1, 2], 5_000)]
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(snapshot.messages().len(), 0);
        assert!(harness.controller.current_request_id().is_none());
        assert!(!harness.role_path(1).exists());
        assert!(!harness.role_path(2).exists());
        harness
            .controller
            .on_request_result(RequestId::new(active.request_id), &success_result("late"));
        assert_eq!(harness.controller.snapshot().messages().len(), 0);
        assert!(harness.controller.request_list().entries.is_empty());
        let token = harness.controller.request_scope_token();
        assert_eq!(token.clear_generation, outcome.clear_generation);
        let accepted = harness.controller.send_message_with_token(
            "new",
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        );
        assert_eq!(accepted, SendOutcome::Accepted { attempt_id: 1 });
        let send = harness.last_send();
        assert_eq!(send.clear_generation, outcome.clear_generation);
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "new".to_string())
            ]
        );
    }

    #[test]
    fn clear_not_started_and_incomplete_retry_behaviour() {
        let harness = Harness::new(default_state(1, 1));
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
        let mut harness = harness;
        harness.store().set_faults(StoreFaults {
            fail_marker_create: true,
            ..StoreFaults::default()
        });
        harness.controller.load();
        let snapshot = harness.controller.snapshot();
        let old_token = harness.controller.request_scope_token();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::NotStarted);
        assert_eq!(outcome.scope, None);
        assert_eq!(outcome.clear_generation, 2);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert!(harness.role_path(1).exists());
        assert!(harness.revoke_calls().is_empty());
        assert_eq!(
            harness.controller.send_message_with_token(
                "x",
                old_token.role_id,
                old_token.timeline_generation,
                old_token.clear_generation
            ),
            SendOutcome::Rejected(SendRejection::Stale)
        );
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "new",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { .. }
        ));

        let harness = Harness::new(default_state(2, 1));
        harness.write_role(2, &completed_conversation_bytes("B old", "reply"));
        let mut harness = harness;
        harness.controller.load();
        harness.set_revoke_results(vec![false]);
        let snapshot = harness.controller.snapshot();
        let old_clear = snapshot.clear_generation;
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            old_clear,
        );
        assert_eq!(outcome.result, ClearResult::Incomplete);
        assert_eq!(outcome.scope, Some(ClearScope::current(2)));
        harness.store().clear_faults();
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Incomplete);
        assert!(snapshot
            .clear_current_block_reason
            .is_some_and(|reason| reason == ClearBlockReason::InProgress));
        let token = harness.controller.request_scope_token();
        assert_eq!(
            harness.controller.send_message_with_token(
                "x",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Rejected(SendRejection::ClearInProgress)
        );
        assert_eq!(
            harness
                .controller
                .request_save_role(create_draft(1, "新角色")),
            RoleSaveOutcome::Rejected(RoleSaveRejection::ClearInProgress)
        );
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(
                    ClearAction::Start,
                    ClearScopeKind::Current,
                    token.clear_generation
                )
                .result,
            ClearResult::Blocked
        );
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Retry,
            ClearScopeKind::Current,
            token.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.scope, Some(ClearScope::current(2)));
        assert_eq!(harness.revoke_calls().len(), 2);
        assert!(!harness.role_path(2).exists());
        assert_eq!(harness.controller.snapshot().clear_state, ClearState::Ready);
    }

    #[test]
    fn clear_pending_verification_recheck_and_legacy_marker() {
        let harness = Harness::new(default_state(1, 1));
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
        harness.set_revoke_results(vec![false]);
        let mut harness = harness;
        harness.store().set_faults(StoreFaults {
            fail_marker_remove_dir_sync: true,
            ..StoreFaults::default()
        });
        harness.controller.load();
        let snapshot = harness.controller.snapshot();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        // 先因撤销失败进入 Incomplete；再放开撤销并注入移除标记后目录同步失败。
        // 简化：直接验证移除后同步失败路径需要撤销成功，见下方独立 harness。
        assert_eq!(outcome.result, ClearResult::Incomplete);
        harness.set_revoke_results(vec![]);
        let token = harness.controller.request_scope_token();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Retry,
            ClearScopeKind::Current,
            token.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::PendingVerification);
        assert_eq!(outcome.scope, Some(ClearScope::current(1)));
        assert!(!harness.role_path(1).exists());
        harness.store().clear_faults();
        harness.write_role(1, &completed_conversation_bytes("new", "fresh"));
        let token = harness.controller.request_scope_token();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Recheck,
            ClearScopeKind::Current,
            token.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Restored);
        assert!(harness.role_path(1).exists());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.messages()[0].text, "new");

        // legacy 空文件标记只清默认角色 0。
        let harness = Harness::new(default_state(1, 1));
        harness.write_role(0, &completed_conversation_bytes("root", "reply"));
        harness.write_role(1, &completed_conversation_bytes("role1", "reply"));
        fs::create_dir_all(&harness.chat_dir).unwrap();
        fs::write(harness.chat_dir.join("conversation.v1.json.clear"), b"").unwrap();
        let mut harness = harness;
        harness.controller.load();
        assert!(!harness.role_path(0).exists());
        assert!(harness.role_path(1).exists());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 1);
        assert_eq!(snapshot.messages()[0].text, "role1");
    }

    #[test]
    fn clear_block_reasons_current_and_all_and_recheck_restore() {
        let harness = Harness::new(default_state(2, 1));
        // 角色 1 主文件为未来版本，角色 2 读取故障由缓存阻止注入。
        let mut future = serde_json::json!({
            "version": 2, "last_attempt_id": 9, "messages": [], "future": true
        })
        .to_string();
        future.push('\n');
        harness.write_role(1, &future.into_bytes());
        harness.store().set_faults(StoreFaults {
            fail_clear_block_read: Some(2),
            ..StoreFaults::default()
        });
        let mut harness = harness;
        harness.controller.load();
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 2);
        assert_eq!(
            snapshot.clear_current_block_reason,
            Some(ClearBlockReason::Storage)
        );
        assert_eq!(
            snapshot.clear_all_block_reason,
            Some(ClearBlockReason::UnsupportedVersion)
        );
        let old_clear = snapshot.clear_generation;
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(ClearAction::Start, ClearScopeKind::Current, old_clear)
                .result,
            ClearResult::Blocked
        );
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(ClearAction::Start, ClearScopeKind::All, old_clear)
                .result,
            ClearResult::Blocked
        );
    }

    #[test]
    fn requests_are_scoped_by_role_and_old_tokens_return_empty() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        let token = harness.controller.request_scope_token();
        harness.controller.send_message_with_token(
            "role1 question",
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        );
        let send = harness.last_send();
        harness.controller.on_request_result(
            RequestId::new(send.request_id),
            &success_result("role1 reply"),
        );
        let token1 = harness.controller.request_scope_token();
        assert_eq!(
            harness
                .controller
                .request_list_view(token1)
                .list
                .entries
                .len(),
            1
        );
        assert_eq!(
            switch_to(&mut harness, 2, default_state(2, 2)),
            SwitchOutcome::Switched { role_id: 2 }
        );
        let token2 = harness.controller.request_scope_token();
        assert_eq!(
            harness
                .controller
                .request_list_view(token2)
                .list
                .entries
                .len(),
            0
        );
        let stale = harness.controller.request_list_view(token1);
        assert_eq!(stale.token, token2);
        assert!(stale.list.entries.is_empty());
        assert!(harness
            .controller
            .request_detail_view(send.request_id, token1)
            .record
            .is_none());
        assert_eq!(
            switch_to(&mut harness, 1, default_state(1, 3)),
            SwitchOutcome::Switched { role_id: 1 }
        );
        let token3 = harness.controller.request_scope_token();
        assert_ne!(token3.timeline_generation, token1.timeline_generation);
        assert_eq!(
            harness
                .controller
                .request_list_view(token3)
                .list
                .entries
                .len(),
            1
        );
        assert!(harness
            .controller
            .request_detail_view(send.request_id, token3)
            .record
            .is_some());
    }

    #[test]
    fn per_role_streams_isolated_and_recheck_keeps_inflight_owner() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        let token = harness.controller.request_scope_token();
        harness.controller.send_message_with_token(
            "A question",
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        );
        let active = harness.last_send();
        harness.controller.on_request_stream_data(
            RequestId::new(active.request_id),
            &stream_content("A partial"),
        );
        assert_eq!(
            harness.controller.snapshot().stream().unwrap().text,
            "A partial"
        );
        // 切换期间的 unknown→recheck 读到 unreadable，不中断 A；之后重查恢复并保留 A live 状态。
        harness.set_select_responses(vec![Err(SaveSettingsError::Unknown)]);
        harness.set_recheck_responses(vec![SettingsState::Unreadable]);
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            harness.controller.switch_role(
                2,
                snapshot.timeline_generation,
                snapshot.clear_generation
            ),
            SwitchOutcome::Rejected(SwitchRejection::RolesUnavailable)
        );
        let snapshot = harness.controller.snapshot();
        assert!(matches!(snapshot.settings, SettingsState::Unreadable));
        assert_eq!(snapshot.in_flight_role_id, Some(1));
        assert!(snapshot.stream().is_none());
        assert!(snapshot.messages().is_empty());
        harness.set_recheck_responses(vec![default_state(1, 2)]);
        assert_eq!(
            harness.controller.request_recheck_roles(),
            RecheckRolesOutcome::Reloaded
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 1);
        assert_eq!(snapshot.in_flight_role_id, Some(1));
        assert_eq!(snapshot.messages()[0].text, "A question");
        assert_eq!(snapshot.stream().unwrap().text, "A partial");
        harness
            .controller
            .on_request_stream_data(RequestId::new(active.request_id), &stream_finish("stop"));
        harness
            .controller
            .on_request_result(RequestId::new(active.request_id), &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(snapshot.messages().len(), 2);
        assert!(snapshot.stream().is_none());
        assert_eq!(harness.on_disk(1).unwrap().messages.len(), 2);
    }

    #[test]
    fn failed_partial_stays_with_its_role_until_its_next_attempt() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        let token = harness.controller.request_scope_token();
        harness.controller.send_message_with_token(
            "A question",
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        );
        let active = harness.last_send();
        harness.controller.on_request_stream_data(
            RequestId::new(active.request_id),
            &stream_content("A partial"),
        );
        harness
            .controller
            .on_request_result(RequestId::new(active.request_id), &error_result("network"));
        assert_eq!(
            harness.controller.snapshot().stream().unwrap().text,
            "A partial"
        );
        assert_eq!(
            switch_to(&mut harness, 2, default_state(2, 2)),
            SwitchOutcome::Switched { role_id: 2 }
        );
        assert!(harness.controller.snapshot().stream().is_none());
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "B question",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { .. }
        ));
        let b_send = harness.last_send();
        harness.controller.on_request_result(
            RequestId::new(b_send.request_id),
            &success_result("B reply"),
        );
        assert_eq!(
            switch_to(&mut harness, 1, default_state(1, 3)),
            SwitchOutcome::Switched { role_id: 1 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.stream().unwrap().text, "A partial");
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "A again",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { .. }
        ));
        assert!(harness.controller.snapshot().stream().is_none());
    }

    #[test]
    fn send_pre_save_failure_does_not_send_or_add_message() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.sabotage_role_writes(1);
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotSaved)
        );
        assert!(harness.sends().is_empty());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Empty);
        assert_eq!(snapshot.messages().len(), 0);
        harness.repair_role_writes(1);
    }

    #[test]
    fn failure_then_retry_reuses_user_message_with_new_attempt() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("auth"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failed_turn().unwrap().error, Some(ErrorCode::Auth));
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let retry = harness.last_send();
        assert_eq!(retry.attempt_id, 2);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(
            body_messages(&retry.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        let sequences: Vec<AttemptSequence> = harness
            .controller
            .request_list()
            .entries
            .iter()
            .map(|summary| summary.sequence)
            .collect();
        assert_eq!(
            sequences,
            vec![AttemptSequence::Retry(1), AttemptSequence::First]
        );
        harness
            .controller
            .on_request_result(RequestId::new(retry.request_id), &success_result("hello"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(harness.on_disk(1).unwrap().messages.len(), 2);
    }

    #[test]
    fn failed_writeback_retry_requires_successful_pending_save() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("auth"));
        harness.sabotage_role_writes(1);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NotSaved)
        );
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(harness.sends().len(), 1);
        harness.repair_role_writes(1);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.last_send().attempt_id, 2);
        assert_eq!(
            harness.on_disk(1).unwrap().turn.unwrap().state,
            TurnState::Pending
        );
    }

    #[test]
    fn reply_save_failure_discards_reply_and_marks_storage() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let send = harness.last_send();
        harness.sabotage_role_writes(1);
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("reply"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Storage)
        );
        assert_eq!(snapshot.messages().len(), 1);
        assert!(snapshot.stream().is_none());
        assert_eq!(
            harness
                .controller
                .request_detail(send.request_id)
                .unwrap()
                .result,
            Some(RequestResult::Failed(ErrorCode::Storage))
        );
        harness.repair_role_writes(1);
    }

    #[test]
    fn restart_pending_becomes_interrupted_without_auto_send() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("pending");
        let (mut restarted, _settings, transport) = harness.reopen(plain_state(1, true));
        restarted.load();
        let snapshot = restarted.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Interrupted)
        );
        assert_eq!(snapshot.messages().len(), 1);
        assert!(transport.0.lock().unwrap().sends.is_empty());
    }

    #[test]
    fn last_attempt_id_continues_after_restart_for_new_message() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("first");
        let send = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("reply"));
        let (mut restarted, _settings, _transport) = harness.reopen(plain_state(1, true));
        restarted.load();
        assert_eq!(
            restarted.send_message("second"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(
            harness
                .on_disk(1)
                .unwrap()
                .turn
                .as_ref()
                .unwrap()
                .attempt_id,
            2
        );
    }

    #[test]
    fn old_and_duplicate_callbacks_never_overwrite_new_attempts() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("first");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("rejected"));
        harness.controller.retry();
        let second = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("late"));
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert!(harness.controller.snapshot().is_pending());
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &success_result("ok"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        harness.controller.on_request_result(
            RequestId::new(second.request_id),
            &success_result("duplicate"),
        );
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
    }

    #[test]
    fn new_message_after_failure_keeps_old_user_but_excludes_it_from_context() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("first");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("auth"));
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let second = harness.last_send();
        assert_eq!(
            body_messages(&second.request_body),
            vec![("user".to_string(), "second".to_string())]
        );
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
    }

    #[test]
    fn input_rejections_do_not_save_or_send() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        assert_eq!(
            harness.controller.send_message(""),
            SendOutcome::Rejected(SendRejection::Empty)
        );
        assert_eq!(
            harness.controller.send_message(" \t\n "),
            SendOutcome::Rejected(SendRejection::Empty)
        );
        assert_eq!(
            harness.controller.send_message(&"你".repeat(2001)),
            SendOutcome::Rejected(SendRejection::TooLong)
        );
        assert!(harness.sends().is_empty());
        assert!(harness.on_disk(1).is_none());
        assert_eq!(harness.controller.snapshot().messages().len(), 0);
    }

    #[test]
    fn send_without_usable_config_is_rejected_before_saving() {
        let mut harness = Harness::new(plain_state(0, true)).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert!(harness.on_disk(0).is_none());
        assert!(harness.sends().is_empty());

        let mut summary = default_summary(1, 1);
        summary.services[0].has_key = false;
        summary.roles[1].configured = false;
        let mut harness = Harness::new(SettingsState::Ok(summary)).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert!(harness.on_disk(1).is_none());
    }

    #[test]
    fn phase_projection_matches_design_states() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);
        harness.controller.send_message("hi");
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        let first = harness.last_send();
        harness
            .controller
            .on_request_stream_data(RequestId::new(first.request_id), &stream_content("x"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Streaming);
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("network"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.controller.snapshot().failure_message(),
            Some("网络不可用或无法安全连接模型服务")
        );
        harness.controller.retry();
        let second = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn corrupted_role_conversation_reported_and_usable() {
        let harness = Harness::new(plain_state(1, true));
        harness.write_role(1, b"broken");
        let mut harness = harness;
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.phase(), ChatPhase::Empty);
        assert!(snapshot.corrupted());
        assert!(snapshot.messages().is_empty());
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("ok"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            harness.controller.clear_generation(),
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert!(!harness.role_path(1).exists());
        assert!(harness.controller.request_list().entries.is_empty());
    }

    #[test]
    fn jni_transport_failure_marks_internal() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.set_fail_jni(true);
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert!(harness.sends().is_empty());
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Internal)
        );
        assert!(harness.controller.snapshot().stream().is_none());
        harness.set_fail_jni(false);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.sends().len(), 1);
    }

    #[test]
    fn malformed_and_error_results_map_fixed_codes() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), "not json");
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Internal)
        );
        harness.controller.retry();
        let second = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &error_result("auth"));
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Auth)
        );
        harness.controller.retry();
        let third = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(third.request_id), &error_result("too_large"));
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::TooLarge)
        );
    }

    #[test]
    fn streaming_lifecycle_is_in_memory_until_saved_and_ignores_stale_events() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let send = harness.last_send();
        let request_id = RequestId::new(send.request_id);
        assert!(harness.on_disk(1).is_some());
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("Hel"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Streaming);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("lo"));
        harness
            .controller
            .on_request_stream_data(request_id, &stream_finish("stop"));
        harness
            .controller
            .on_request_stream_data(request_id, "[DONE]");
        harness
            .controller
            .on_request_result(request_id, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert!(snapshot.stream().is_none());
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "Hello");
        let disk = harness.on_disk(1).unwrap();
        assert_eq!(disk.messages.len(), 2);
        // 终态后旧流/旧结果均忽略。
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("late"));
        harness
            .controller
            .on_request_result(request_id, &success_result("late"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(harness.controller.snapshot().messages()[1].text, "Hello");
    }

    #[test]
    fn filtered_stream_hides_partial_and_never_saves_content() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let request_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("secret"));
        harness
            .controller
            .on_request_stream_data(request_id, &stream_finish("content_filter"));
        harness
            .controller
            .on_request_result(request_id, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Filtered)
        );
        assert!(snapshot.stream().is_none());
        assert_eq!(snapshot.messages().len(), 1);
        let disk = harness.on_disk(1).unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert!(serde_json::to_string(&disk)
            .unwrap()
            .find("secret")
            .is_none());
    }

    #[test]
    fn truncated_stream_keeps_partial_until_role_next_attempt() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let request_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("partial"));
        harness
            .controller
            .on_request_stream_data(request_id, &stream_finish("length"));
        harness
            .controller
            .on_request_result(request_id, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Truncated)
        );
        assert_eq!(snapshot.stream().unwrap().text, "partial");
        assert_eq!(
            harness.controller.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let second = harness.last_send();
        assert!(harness.controller.snapshot().stream().is_none());
        assert_eq!(
            body_messages(&second.request_body),
            vec![("user".to_string(), "next".to_string())]
        );
    }

    #[test]
    fn stream_error_beats_done_and_keeps_partial() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let request_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("kept"));
        harness.controller.on_request_stream_data(
            request_id,
            r#"{"error":{"message":"secret provider detail"}}"#,
        );
        harness
            .controller
            .on_request_stream_data(request_id, "[DONE]");
        harness
            .controller
            .on_request_result(request_id, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Server)
        );
        assert_eq!(snapshot.stream().unwrap().text, "kept");
        assert!(!String::from_utf8(harness.on_disk_bytes(1).unwrap())
            .unwrap()
            .contains("secret provider detail"));
        assert!(harness.controller.retry() == RetryOutcome::Accepted { attempt_id: 2 });
        let second = harness.last_send();
        harness.controller.on_request_stream_data(
            RequestId::new(second.request_id),
            &stream_content("kept-again"),
        );
        harness.controller.on_request_stream_data(
            RequestId::new(second.request_id),
            r#"{"error":{"message":"secret again"}}"#,
        );
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &error_result("network"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Server)
        );
        assert_eq!(snapshot.stream().unwrap().text, "kept-again");
    }

    #[test]
    fn stream_protocol_violation_and_timeout_keep_partial() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let request_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("kept"));
        harness
            .controller
            .on_request_stream_data(request_id, &stream_finish("stop"));
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("late"));
        harness
            .controller
            .on_request_stream_data(request_id, "[DONE]");
        harness
            .controller
            .on_request_result(request_id, &stream_end_result());
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::InvalidResponse)
        );
        assert_eq!(harness.controller.snapshot().stream().unwrap().text, "kept");

        harness.controller.retry();
        let second = harness.last_send();
        harness.controller.on_request_stream_data(
            RequestId::new(second.request_id),
            &stream_content("partial"),
        );
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &stream_end_result());
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Network)
        );
        harness.controller.retry();
        let third = harness.last_send();
        harness
            .controller
            .on_request_stream_data(RequestId::new(third.request_id), &stream_content("part"));
        harness
            .controller
            .on_request_result(RequestId::new(third.request_id), &error_result("timeout"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Timeout)
        );
        assert_eq!(snapshot.stream().unwrap().text, "part");
    }

    #[test]
    fn streaming_save_failure_marks_storage() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let request_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("ok"));
        harness
            .controller
            .on_request_stream_data(request_id, &stream_finish("stop"));
        harness.sabotage_role_writes(1);
        harness
            .controller
            .on_request_result(request_id, &stream_end_result());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Storage)
        );
        assert!(snapshot.stream().is_none());
        assert_eq!(snapshot.messages().len(), 1);
        harness.repair_role_writes(1);
        assert_eq!(
            harness.on_disk(1).unwrap().turn.unwrap().state,
            TurnState::Pending
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert!(harness.controller.snapshot().stream().is_none());
        let second = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &success_result("saved"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
    }

    #[test]
    fn json_200_with_stream_enabled_skips_streaming() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let send = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("plain"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "plain");
    }

    #[test]
    fn non_stream_requests_ignore_stream_data_and_reject_sse_paths() {
        let mut harness = Harness::new(plain_state(1, false)).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], false);
        harness
            .controller
            .on_request_stream_data(RequestId::new(send.request_id), &stream_content("ignored"));
        assert!(harness.controller.snapshot().stream().is_none());
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("ok"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
    }

    #[test]
    fn stream_timeout_keeps_partial_and_filtered_timeout_hides_it() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let request_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("part"));
        assert!(harness.controller.expire_request(request_id));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Timeout)
        );
        assert_eq!(snapshot.stream().unwrap().text, "part");
        assert!(!harness.controller.expire_request(request_id));
        assert_eq!(
            harness
                .controller
                .request_detail(request_id.get())
                .unwrap()
                .result,
            Some(RequestResult::Failed(ErrorCode::Timeout))
        );
    }

    #[test]
    fn restart_during_streaming_drops_projection() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let request_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("part"));
        let (mut restarted, _settings, _transport) = harness.reopen(plain_state(1, true));
        let snapshot = restarted.load();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Interrupted)
        );
        assert!(snapshot.stream().is_none());
        assert_eq!(snapshot.messages().len(), 1);
    }

    #[test]
    fn expire_request_marks_timeout_and_clears_current_request() {
        let mut harness = Harness::new(plain_state(1, true)).load();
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
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Timeout)
        );
    }

    #[test]
    fn request_log_evicts_oldest_and_keeps_retry_labels_stable() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("first");
        for _ in 0..10 {
            let request_id = harness.controller.current_request_id().unwrap();
            harness
                .controller
                .on_request_result(request_id, &error_result("rejected"));
            harness.controller.retry();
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
        let request_id = harness.controller.current_request_id().unwrap();
        harness
            .controller
            .on_request_result(request_id, &error_result("rejected"));
        harness.controller.retry();
        let list = harness.controller.request_list();
        assert_eq!(list.entries.len(), 10);
        assert_eq!(
            list.entries.first().unwrap().sequence,
            AttemptSequence::Retry(11)
        );
    }

    #[test]
    fn request_record_tracks_final_body_context_stages_and_retry_sequence() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.controller.send_message("first");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("one"));
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let second = harness.last_send();
        let request_id = RequestId::new(second.request_id);
        let record = harness
            .controller
            .request_detail(second.request_id)
            .unwrap();
        assert_eq!(record.body.as_deref(), Some(second.request_body.as_str()));
        assert_eq!(record.handover, HandoverState::Handed);
        assert_eq!(record.result, None);
        let content = record.content.as_ref().unwrap();
        assert_eq!(content.system.as_deref(), Some("设定一"));
        assert_eq!(content.recent.len(), 2);
        assert_eq!(content.current_input.content, "second");
        assert_eq!(content.current_input.turn_number, 2);
        assert!(harness.controller.on_request_stage(request_id, "written"));
        assert!(harness.controller.on_request_stage(request_id, "response"));
        harness
            .controller
            .on_request_result(request_id, &success_result("two"));
        let record = harness
            .controller
            .request_detail(second.request_id)
            .unwrap();
        assert_eq!(record.result, Some(RequestResult::Succeeded));
        assert!(record.written);
        assert!(record.response_received);
        assert_eq!(record.send_stage(), SendStage::ResponseReceived);
        assert_eq!(
            harness
                .controller
                .request_list()
                .entries
                .iter()
                .map(|entry| (entry.turn_number, entry.sequence))
                .collect::<Vec<_>>(),
            vec![(2, AttemptSequence::First), (1, AttemptSequence::First)]
        );
    }

    #[test]
    fn stale_request_events_cannot_end_a_new_attempt() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("first");
        let first_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_result(first_id, &error_result("rejected"));
        harness.controller.retry();
        let second_id = RequestId::new(harness.last_send().request_id);
        harness
            .controller
            .on_request_result(first_id, &success_result("late"));
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert!(harness.controller.snapshot().is_pending());
        assert!(!harness.controller.expire_request(first_id));
        assert!(harness.controller.snapshot().is_pending());
        assert!(harness.controller.current_request_id() == Some(second_id));
    }

    #[test]
    fn role_save_edit_keeps_history_and_does_not_send() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let send = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("reply"));
        let sends_before = harness.sends().len();
        let mut summary = default_summary(1, 1);
        summary.settings_version = 2;
        summary.selected_role_prompt = "新设定".to_string();
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.reasoning_effort = Some(protocol::ReasoningEffort::High);
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.sends().len(), sends_before);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(
            harness
                .controller
                .snapshot()
                .settings
                .selected_role_prompt(),
            "新设定"
        );
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "next",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { .. }
        ));
        let body = harness.last_send().request_body;
        assert_eq!(
            body_messages(&body),
            vec![
                ("system".to_string(), "新设定".to_string()),
                ("user".to_string(), "hi".to_string()),
                ("assistant".to_string(), "reply".to_string()),
                ("user".to_string(), "next".to_string()),
            ]
        );
    }

    #[test]
    fn role_save_effort_and_stream_apply_to_next_attempt() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        let mut summary = default_summary(1, 1);
        summary.settings_version = 2;
        summary.stream_enabled = false;
        summary.roles[1].reasoning_effort = Some(protocol::ReasoningEffort::Low);
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.reasoning_effort = Some(protocol::ReasoningEffort::Low);
        edit.stream_enabled = Some(false);
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        harness.controller.send_message("hi");
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["reasoning_effort"], "low");
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
    }

    #[test]
    fn role_save_busy_while_pending_and_works_when_conversation_unavailable() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾2")),
            RoleSaveOutcome::Rejected(RoleSaveRejection::Busy)
        );
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("ok"));
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾2")),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.save_calls(), 1);

        let harness = Harness::new(plain_state(1, true));
        harness.write_role(
            1,
            br#"{"version":2,"last_attempt_id":9,"messages":[],"future":true}"#,
        );
        let mut harness = harness;
        let snapshot = harness.controller.load();
        assert_eq!(
            snapshot.conversation,
            ConversationView::Unavailable(UnavailableReason::UnsupportedVersion)
        );
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾2")),
            RoleSaveOutcome::Saved
        );
        assert_eq!(
            harness.controller.snapshot().conversation,
            ConversationView::Unavailable(UnavailableReason::UnsupportedVersion)
        );
        assert!(harness.sends().is_empty());
        assert_eq!(
            harness.on_disk_bytes(1).unwrap(),
            br#"{"version":2,"last_attempt_id":9,"messages":[],"future":true}"#.to_vec()
        );
    }

    #[test]
    fn role_save_create_new_role_from_missing_settings() {
        let mut harness =
            Harness::new(SettingsState::Missing(SettingsSummary::missing_default())).load();
        let summary = SettingsState::Ok(SettingsSummary {
            settings_version: 1,
            selected_role_id: 1,
            roles: vec![
                role(0, "mina", Avatar::Sun, None, false, None),
                role(
                    1,
                    "小满",
                    Avatar::Star,
                    Some(1),
                    true,
                    Some(protocol::ReasoningEffort::High),
                ),
            ],
            services: vec![ServiceSummary {
                id: 1,
                base_url: "https://new.example".to_string(),
                source: "https://new.example".to_string(),
                has_key: true,
                credential_version: 1,
                role_count: 1,
            }],
            stream_enabled: true,
            selected_role_prompt: "新设定".to_string(),
        });
        harness.set_save_responses(vec![Ok(summary)]);
        let draft = RoleSaveDraft {
            role_id: None,
            name: "小满".to_string(),
            avatar: Avatar::Star,
            role_prompt: "新设定".to_string(),
            model: DEFAULT_MODEL.to_string(),
            reasoning_effort: None,
            service: ServiceChoice::New {
                base_url: "https://new.example".to_string(),
                api_key: Some("sk-test".to_string()),
                reuse_from_service_id: None,
            },
            update_service_key: None,
            stream_enabled: None,
            expected_settings_version: 0,
        };
        assert_eq!(
            harness.controller.request_save_role(draft),
            RoleSaveOutcome::Saved
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 1);
        assert_eq!(snapshot.timeline_generation, 2);
        assert!(snapshot.messages().is_empty());
        assert!(matches!(snapshot.settings, SettingsState::Ok(_)));
    }

    #[test]
    fn config_error_refreshes_settings_and_retry_uses_current_config() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        let mut refreshed = default_summary(1, 1);
        refreshed.selected_role_prompt = "新配置".to_string();
        harness.set_summary(SettingsState::Ok(refreshed));
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("config"));
        assert_eq!(
            harness
                .controller
                .snapshot()
                .settings
                .selected_role_prompt(),
            "新配置"
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let body = harness.last_send().request_body;
        assert_eq!(
            body_messages(&body)[0],
            ("system".to_string(), "新配置".to_string())
        );
    }

    #[test]
    fn not_configured_terminal_refreshes_summary() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        let mut refreshed = default_summary(1, 1);
        refreshed.services[0].has_key = false;
        refreshed.roles[1].configured = false;
        harness.set_summary(SettingsState::Ok(refreshed));
        harness.controller.on_request_result(
            RequestId::new(first.request_id),
            &error_result("not_configured"),
        );
        let snapshot = harness.controller.snapshot();
        assert!(!snapshot.settings.is_configured());
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(harness.summary_calls(), 2);
        assert_eq!(
            harness.on_disk(1).unwrap().turn.unwrap().error,
            Some(ErrorCode::NotConfigured)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NotConfigured)
        );
        harness.set_recheck_responses(vec![plain_state(1, true)]);
        assert_eq!(
            harness.controller.request_recheck_roles(),
            RecheckRolesOutcome::Reloaded
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let retry = harness.last_send();
        assert_eq!(
            body_messages(&retry.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
    }

    #[test]
    fn role_prompt_system_message_and_empty_role_omission() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.controller.send_message("hi");
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
        let mut plain = Harness::new(plain_state(1, true)).load();
        plain.controller.send_message("hi");
        assert_eq!(
            body_messages(&plain.last_send().request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
    }

    #[test]
    fn manual_retry_uses_current_role_and_reuses_user_message() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("auth"));
        let mut summary = default_summary(1, 1);
        summary.settings_version = 2;
        summary.selected_role_prompt = "重试设定".to_string();
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾")),
            RoleSaveOutcome::Saved
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let retry = harness.last_send();
        assert_eq!(
            body_messages(&retry.request_body),
            vec![
                ("system".to_string(), "重试设定".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
    }

    #[test]
    fn role_prompt_not_stored_in_history_or_counted_against_context_budget() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.controller.send_message("hi");
        let send = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("ok"));
        let disk = harness.on_disk(1).unwrap();
        assert_eq!(disk.messages.len(), 2);
        assert_eq!(disk.messages[0].role, Role::User);
        let fresh = Harness::new(default_state(1, 1)).load();
        assert!(fresh.controller.snapshot().settings.selected_role_prompt() == "设定一");
    }

    #[test]
    fn target_effort_matrix_and_non_target_omission() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.controller.send_message("hi");
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "high");

        let mut summary = default_summary(1, 1);
        summary.services[0].base_url = "https://custom.example".to_string();
        summary.services[0].source = "https://custom.example".to_string();
        summary.roles[1].reasoning_effort = None;
        summary.roles[2].reasoning_effort = None;
        summary.selected_role_prompt.clear();
        let mut custom = Harness::new(SettingsState::Ok(summary)).load();
        custom.controller.send_message("hi");
        let value: Value = serde_json::from_str(&custom.last_send().request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["model"], DEFAULT_MODEL);
    }

    #[test]
    fn role_save_switches_service_and_model_without_losing_history() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.controller.send_message("q1");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("a1"));
        let mut summary = default_summary(1, 1);
        summary.settings_version = 2;
        summary.services.push(ServiceSummary {
            id: 2,
            base_url: "https://new.example".to_string(),
            source: "https://new.example".to_string(),
            has_key: true,
            credential_version: 1,
            role_count: 1,
        });
        summary.roles[1].service_id = Some(2);
        summary.roles[1].model = "m2".to_string();
        summary.roles[1].reasoning_effort = None;
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        let draft = RoleSaveDraft {
            role_id: Some(1),
            name: "阿禾".to_string(),
            avatar: Avatar::Moon,
            role_prompt: "设定一".to_string(),
            model: "m2".to_string(),
            reasoning_effort: None,
            service: ServiceChoice::New {
                base_url: "https://new.example".to_string(),
                api_key: Some("sk-new".to_string()),
                reuse_from_service_id: None,
            },
            update_service_key: None,
            stream_enabled: None,
            expected_settings_version: 1,
        };
        assert_eq!(
            harness.controller.request_save_role(draft),
            RoleSaveOutcome::Saved
        );
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "q2",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { .. }
        ));
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://new.example/chat/completions");
        assert_eq!(send.service_id, 2);
        assert_eq!(send.credential_version, 1);
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m2");
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string())
            ]
        );
    }

    #[test]
    fn save_role_prevalidation_errors_never_call_bridge() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        let mut stale = edit_draft(1, 0, "阿禾");
        assert_eq!(
            harness.controller.request_save_role(stale.clone()),
            RoleSaveOutcome::Rejected(RoleSaveRejection::Stale)
        );
        stale.expected_settings_version = 1;
        stale.name = "mina".to_string();
        assert_eq!(
            harness.controller.request_save_role(stale.clone()),
            RoleSaveOutcome::Rejected(RoleSaveRejection::NameDuplicate)
        );
        stale.name = "阿禾".to_string();
        stale.service = ServiceChoice::None;
        assert_eq!(
            harness.controller.request_save_role(stale.clone()),
            RoleSaveOutcome::Rejected(RoleSaveRejection::ServiceRequired)
        );
        stale.service = ServiceChoice::New {
            base_url: "https://api.deepseek.com".to_string(),
            api_key: Some("k".to_string()),
            reuse_from_service_id: None,
        };
        assert_eq!(
            harness.controller.request_save_role(stale),
            RoleSaveOutcome::Rejected(RoleSaveRejection::ServiceDuplicate)
        );
        assert_eq!(harness.save_calls(), 0);
    }

    #[test]
    fn clear_not_started_keeps_old_request_continuing() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("old");
        let active = harness.last_send();
        harness.store().set_faults(StoreFaults {
            fail_marker_create: true,
            ..StoreFaults::default()
        });
        let snapshot = harness.controller.snapshot();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::NotStarted);
        assert_eq!(outcome.scope, None);
        assert_eq!(harness.controller.snapshot().in_flight_role_id, Some(1));
        harness
            .controller
            .on_request_result(RequestId::new(active.request_id), &success_result("reply"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.clear_generation, 2);
        harness.store().clear_faults();
    }

    #[test]
    fn clear_startup_marker_first_clears_only_target_role_and_keeps_future_scope() {
        let harness = Harness::new(plain_state(1, true));
        harness.write_role(
            1,
            br#"{"version":2,"last_attempt_id":9,"messages":[],"future":true}"#,
        );
        harness.write_role(2, &completed_conversation_bytes("B old", "B reply"));
        assert_eq!(
            harness.store().write_clear_marker(&ClearScope::current(1)),
            MarkerWriteOutcome::Written
        );
        let mut harness = harness;
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert_eq!(snapshot.clear_generation, 2);
        assert_eq!(snapshot.selected_role_id, 1);
        assert!(snapshot.messages().is_empty());
        assert!(!harness.role_path(1).exists());
        assert!(harness.role_path(2).exists());
        assert!(snapshot.settings.is_configured());
    }

    #[test]
    fn clear_file_removal_failure_keeps_marker_and_retries() {
        let harness = Harness::new(plain_state(1, true));
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
        let mut harness = harness;
        harness.controller.load();
        harness.store().set_faults(StoreFaults {
            fail_clear_remove_in_role: Some((1, "conversation.v1.json".to_string())),
            ..StoreFaults::default()
        });
        let snapshot = harness.controller.snapshot();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Incomplete);
        assert!(harness.chat_dir.join("conversation.v1.json.clear").exists());
        harness.store().clear_faults();
        let token = harness.controller.request_scope_token();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Retry,
            ClearScopeKind::Current,
            token.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert!(!harness.role_path(1).exists());
        assert!(!harness.chat_dir.join("conversation.v1.json.clear").exists());
    }

    #[test]
    fn clear_marker_unknown_startup_rechecks_and_clears() {
        let harness = Harness::new(plain_state(1, true));
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
        assert_eq!(
            harness.store().write_clear_marker(&ClearScope::current(1)),
            MarkerWriteOutcome::Written
        );
        harness.store().set_faults(StoreFaults {
            fail_marker_read: true,
            ..StoreFaults::default()
        });
        let mut harness = harness;
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::PendingVerification);
        assert_eq!(snapshot.clear_generation, 1);
        assert_eq!(harness.summary_calls(), 0);
        assert!(snapshot.messages().is_empty());
        harness.store().clear_faults();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Recheck,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.scope, Some(ClearScope::current(1)));
        assert_eq!(outcome.clear_generation, 2);
        assert_eq!(harness.summary_calls(), 1);
        assert!(!harness.role_path(1).exists());
    }

    #[test]
    fn clear_while_pending_invalidates_old_callbacks_and_allows_new() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("old");
        let active = harness.last_send();
        let snapshot = harness.controller.snapshot();
        let old_clear = snapshot.clear_generation;
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            old_clear,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.scope, Some(ClearScope::current(1)));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(snapshot.messages().len(), 0);
        harness
            .controller
            .on_request_result(RequestId::new(active.request_id), &success_result("late"));
        harness
            .controller
            .on_request_stream_data(RequestId::new(active.request_id), &stream_content("late"));
        assert_eq!(harness.controller.snapshot().messages().len(), 0);
        let token = harness.controller.request_scope_token();
        assert!(matches!(
            harness.controller.send_message_with_token(
                "new",
                token.role_id,
                token.timeline_generation,
                token.clear_generation
            ),
            SendOutcome::Accepted { attempt_id: 1 }
        ));
        let send = harness.last_send();
        assert_eq!(send.clear_generation, outcome.clear_generation);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "new".to_string())]
        );
    }

    #[test]
    fn clear_can_restart_after_success_and_rejects_stale_generation() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        let old_clear = harness.controller.clear_generation();
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(ClearAction::Start, ClearScopeKind::Current, old_clear)
                .result,
            ClearResult::Cleared
        );
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(ClearAction::Start, ClearScopeKind::Current, old_clear)
                .result,
            ClearResult::Stale
        );
        let current = harness.controller.clear_generation();
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(ClearAction::Start, ClearScopeKind::Current, current)
                .result,
            ClearResult::Cleared
        );
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(
                    ClearAction::Retry,
                    ClearScopeKind::Current,
                    harness.controller.clear_generation()
                )
                .result,
            ClearResult::Blocked
        );
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(
                    ClearAction::Recheck,
                    ClearScopeKind::Current,
                    harness.controller.clear_generation()
                )
                .result,
            ClearResult::Blocked
        );
    }

    #[test]
    fn recheck_selected_other_than_inflight_backgrounds_a() {
        let harness = Harness::new(plain_state(1, true));
        harness.write_role(2, &completed_conversation_bytes("B old", "B reply"));
        let mut harness = harness;
        harness.controller.load();
        let token = harness.controller.request_scope_token();
        harness.controller.send_message_with_token(
            "A q",
            token.role_id,
            token.timeline_generation,
            token.clear_generation,
        );
        let active = harness.last_send();
        harness
            .controller
            .set_settings_anomaly(SettingsState::Unreadable);
        harness.set_recheck_responses(vec![default_state(2, 2)]);
        assert_eq!(
            harness.controller.request_recheck_roles(),
            RecheckRolesOutcome::Reloaded
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 2);
        assert_eq!(snapshot.in_flight_role_id, Some(1));
        assert_eq!(snapshot.messages()[0].text, "B old");
        harness.controller.on_request_result(
            RequestId::new(active.request_id),
            &success_result("A reply"),
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, 2);
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(snapshot.messages()[0].text, "B old");
        assert_eq!(
            harness.on_disk(1).unwrap().messages.last().unwrap().text,
            "A reply"
        );
    }

    #[test]
    fn settings_anomaly_while_inflight_saves_a_result() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("A q");
        let active = harness.last_send();
        harness
            .controller
            .set_settings_anomaly(SettingsState::Unreadable);
        let snapshot = harness.controller.snapshot();
        assert!(snapshot.messages().is_empty());
        assert_eq!(snapshot.in_flight_role_id, Some(1));
        harness.controller.on_request_result(
            RequestId::new(active.request_id),
            &success_result("A reply"),
        );
        let snapshot = harness.controller.snapshot();
        assert!(matches!(snapshot.settings, SettingsState::Unreadable));
        assert_eq!(snapshot.in_flight_role_id, None);
        assert_eq!(
            harness.on_disk(1).unwrap().messages.last().unwrap().text,
            "A reply"
        );
        harness.set_recheck_responses(vec![default_state(1, 2)]);
        assert_eq!(
            harness.controller.request_recheck_roles(),
            RecheckRolesOutcome::Reloaded
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.in_flight_role_id, None);
    }

    #[test]
    fn role_loading_blocks_send_save_clear_and_switch() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            harness.controller.switch_begin(
                2,
                snapshot.timeline_generation,
                snapshot.clear_generation
            ),
            SwitchStep::Started
        );
        let loading = harness.controller.snapshot();
        assert!(loading.role_loading);
        assert!(!loading.settings_enabled());
        assert_eq!(
            loading.clear_current_block_reason,
            Some(ClearBlockReason::Loading)
        );
        assert_eq!(
            harness.controller.send_message_with_token("x", 1, 1, 1),
            SendOutcome::Rejected(SendRejection::Unavailable)
        );
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾2")),
            RoleSaveOutcome::Rejected(RoleSaveRejection::Busy)
        );
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(ClearAction::Start, ClearScopeKind::Current, 1)
                .result,
            ClearResult::Blocked
        );
        assert_eq!(
            harness.controller.switch_role(2, 1, 1),
            SwitchOutcome::Rejected(SwitchRejection::Busy)
        );
    }

    #[test]
    fn loading_unconfigured_empty_and_unreadable_phase_matrix() {
        let mut loading = Harness::new(plain_state(1, true));
        assert!(loading.controller.snapshot().loading);
        assert_eq!(loading.controller.snapshot().phase(), ChatPhase::Loading);
        assert_eq!(loading.summary_calls(), 0);
        let snapshot = loading.controller.load();
        assert!(!snapshot.loading);
        assert_eq!(snapshot.phase(), ChatPhase::Empty);
        assert!(loading.sends().is_empty());

        let mut harness = Harness::new(SettingsState::Missing(SettingsSummary::missing_default()));
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.phase(), ChatPhase::Unconfigured);
        assert_eq!(harness.summary_calls(), 1);
        assert!(snapshot.messages().is_empty());

        let harness = Harness::new(SettingsState::Unreadable).load();
        assert_eq!(
            harness.controller.snapshot().phase(),
            ChatPhase::ConfigUnreadable
        );
    }

    #[test]
    fn send_saves_pending_before_transport_and_success_is_saved_first() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(harness.sends().len(), 1);
        let send = harness.last_send();
        assert_eq!(send.attempt_id, 1);
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], true);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hello".to_string())]
        );
        let disk = harness.on_disk(1).unwrap();
        let turn = disk.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Pending);
        assert_eq!(turn.attempt_id, 1);
        assert_eq!(disk.messages.len(), 1);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Waiting);
        assert_eq!(snapshot.pending_attempt(), Some(1));
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Rejected(SendRejection::Busy)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::Busy)
        );
        assert_eq!(harness.sends().len(), 1);
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("world"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(harness.on_disk(1).unwrap().messages.len(), 2);
    }

    #[test]
    fn request_body_too_large_fails_after_saving_message() {
        let mut conversation = Conversation::new();
        for _ in 0..2000 {
            conversation.begin_new_turn("a").unwrap();
            let attempt_id = conversation.last_attempt_id;
            conversation
                .complete_turn(attempt_id, "b".to_string())
                .unwrap();
        }
        conversation.validate().unwrap();
        let harness = Harness::new(plain_state(1, true));
        harness.store().save_role(1, &conversation).unwrap();
        let mut harness = harness;
        harness.controller.load();
        let outcome = harness.controller.send_message("now");
        assert_eq!(outcome, SendOutcome::Accepted { attempt_id: 2001 });
        assert!(harness.sends().is_empty());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("请求或回复过大"));
        assert_eq!(snapshot.messages().len(), 4001);
        let disk = harness.on_disk(1).unwrap();
        let turn = disk.turn.as_ref().unwrap();
        assert_eq!(turn.error, Some(ErrorCode::TooLarge));
        assert_eq!(turn.attempt_id, 2001);
    }

    #[test]
    fn expire_does_not_assume_transport_slot_released() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("first");
        let first = harness.last_send();
        let request_id = RequestId::new(first.request_id);
        assert!(harness.controller.expire_request(request_id));
        assert!(harness.controller.current_request_id().is_none());
        assert_eq!(harness.sends().len(), 1);
        assert!(harness.revoke_calls().is_empty());
        assert_eq!(
            harness
                .controller
                .request_detail(first.request_id)
                .unwrap()
                .result,
            Some(RequestResult::Failed(ErrorCode::Timeout))
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.last_send().attempt_id, 2);
        assert!(harness.revoke_calls().is_empty());
    }

    #[test]
    fn unreadable_config_keeps_history_and_reconfigured_retry_works() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("auth"));
        let (mut restarted, settings, transport) = harness.reopen(SettingsState::Unreadable);
        let snapshot = restarted.load();
        assert_eq!(snapshot.phase(), ChatPhase::ConfigUnreadable);
        assert!(snapshot.messages().is_empty());
        assert_eq!(
            restarted.send_message("more"),
            SendOutcome::Rejected(SendRejection::Unavailable)
        );
        assert_eq!(
            restarted.retry(),
            RetryOutcome::Rejected(RetryRejection::Unavailable)
        );
        settings.0.lock().unwrap().recheck_responses = vec![plain_state(1, true)].into();
        assert_eq!(
            restarted.request_recheck_roles(),
            RecheckRolesOutcome::Reloaded
        );
        let snapshot = restarted.snapshot();
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(restarted.retry(), RetryOutcome::Accepted { attempt_id: 2 });
        let send = transport.0.lock().unwrap().sends.last().cloned().unwrap();
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        restarted.on_request_result(RequestId::new(send.request_id), &success_result("ok"));
        assert_eq!(restarted.snapshot().messages().len(), 2);
    }

    #[test]
    fn retry_after_stream_failure_clears_projection_and_uses_current_stream_setting() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        let request_id = RequestId::new(first.request_id);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("cut"));
        harness
            .controller
            .on_request_stream_data(request_id, &stream_finish("length"));
        harness
            .controller
            .on_request_result(request_id, &stream_end_result());
        assert_eq!(harness.controller.snapshot().stream().unwrap().text, "cut");
        let disk_before = harness.on_disk_bytes(1).unwrap();
        let mut summary = default_summary(1, 2);
        summary.stream_enabled = false;
        summary.roles[1].reasoning_effort = None;
        summary.selected_role_prompt.clear();
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.role_prompt.clear();
        edit.reasoning_effort = None;
        edit.stream_enabled = Some(false);
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes(1).unwrap(), disk_before);
        assert_eq!(harness.controller.snapshot().stream().unwrap().text, "cut");
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Waiting);
        assert!(snapshot.stream().is_none());
        assert!(!harness.controller.pending_stream_enabled());
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk(1).unwrap().turn.unwrap().attempt_id, 2);
        harness
            .controller
            .on_request_stream_data(request_id, &stream_content("stale"));
        assert!(harness.controller.snapshot().stream().is_none());
    }

    #[test]
    fn role_save_effort_stream_set_preserve_and_clear_matrix() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        let mut saved = default_summary(1, 2);
        harness.set_save_responses(vec![Ok(SettingsState::Ok(saved.clone()))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.stream_enabled = None;
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        harness.controller.send_message("q1");
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "high");
        assert_eq!(value["stream"], true);
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("a1"));
        let bytes_before = harness.on_disk_bytes(1).unwrap();
        saved.settings_version = 3;
        saved.stream_enabled = false;
        saved.roles[1].reasoning_effort = None;
        harness.set_save_responses(vec![Ok(SettingsState::Ok(saved))]);
        let mut edit = edit_draft(1, 2, "阿禾");
        edit.reasoning_effort = None;
        edit.stream_enabled = Some(false);
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.on_disk_bytes(1).unwrap(), bytes_before);
        assert_eq!(harness.sends().len(), 1);
        harness.controller.send_message("q2");
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string())
            ]
        );
    }

    #[test]
    fn combined_save_and_rejected_request_use_current_stream_and_effort() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        let mut summary = default_summary(1, 2);
        summary.stream_enabled = false;
        summary.selected_role_prompt = "角色A".to_string();
        summary.roles[1].reasoning_effort = Some(ReasoningEffort::High);
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.role_prompt = "角色A".to_string();
        edit.reasoning_effort = Some(ReasoningEffort::High);
        edit.stream_enabled = Some(false);
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.save_calls(), 1);
        harness.controller.send_message("hi");
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["reasoning_effort"], "high");
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "角色A".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &error_result("rejected"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let retry = harness.last_send();
        let value: Value = serde_json::from_str(&retry.request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["reasoning_effort"], "high");
        harness
            .controller
            .on_request_result(RequestId::new(retry.request_id), &error_result("rejected"));
        assert_eq!(harness.sends().len(), 2);
        let mut cleared = default_summary(1, 3);
        cleared.stream_enabled = true;
        cleared.selected_role_prompt = "角色A".to_string();
        cleared.roles[1].reasoning_effort = None;
        harness.set_save_responses(vec![Ok(SettingsState::Ok(cleared))]);
        let mut edit = edit_draft(1, 2, "阿禾");
        edit.role_prompt = "角色A".to_string();
        edit.reasoning_effort = None;
        edit.stream_enabled = Some(true);
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 3 }
        );
        let retry = harness.last_send();
        let value: Value = serde_json::from_str(&retry.request_body).unwrap();
        assert_eq!(value["stream"], true);
        assert!(value.get("reasoning_effort").is_none());
        harness
            .controller
            .on_request_result(RequestId::new(retry.request_id), &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn combined_save_and_manual_retry_use_current_role_stream_and_effort() {
        let mut initial = default_summary(1, 1);
        initial.stream_enabled = true;
        initial.selected_role_prompt = "角色A".to_string();
        initial.roles[1].reasoning_effort = Some(ReasoningEffort::Max);
        let mut harness = Harness::new(SettingsState::Ok(initial)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        let value: Value = serde_json::from_str(&first.request_body).unwrap();
        assert_eq!(value["stream"], true);
        assert_eq!(value["reasoning_effort"], "max");
        assert_eq!(
            body_messages(&first.request_body),
            vec![
                ("system".to_string(), "角色A".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("rejected"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        let mut saved = default_summary(1, 2);
        saved.stream_enabled = false;
        saved.selected_role_prompt = "角色B".to_string();
        saved.roles[1].reasoning_effort = None;
        harness.set_save_responses(vec![Ok(SettingsState::Ok(saved))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.role_prompt = "  角色B  ".to_string();
        edit.reasoning_effort = None;
        edit.stream_enabled = Some(false);
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["role"]["rolePrompt"], "角色B");
        assert_eq!(request["streamEnabled"], false);
        assert!(request["role"]["reasoningEffort"].is_null());
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert!(!value.as_object().unwrap().contains_key("reasoning_effort"));
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": "角色B"},
                {"role": "user", "content": "hi"}
            ])
        );
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("ok"));
        let disk = String::from_utf8(harness.on_disk_bytes(1).unwrap()).unwrap();
        assert!(!disk.contains("角色A"));
        assert!(!disk.contains("角色B"));
        assert!(!disk.contains("\"system\""));
    }

    #[test]
    fn retry_after_switching_model_uses_current_config_without_effort() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        let value: Value = serde_json::from_str(&first.request_body).unwrap();
        assert_eq!(value["reasoning_effort"], "high");
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("rejected"));
        let bytes_before = harness.on_disk_bytes(1).unwrap();
        let mut summary = default_summary(1, 2);
        summary.roles[1].model = "deepseek-v4-flash".to_string();
        summary.roles[1].reasoning_effort = None;
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.model = "deepseek-v4-flash".to_string();
        edit.reasoning_effort = None;
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes(1).unwrap(), bytes_before);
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
        assert_eq!(value["model"], "deepseek-v4-flash");
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
    }

    #[test]
    fn switch_model_keeps_role_and_stream_but_clears_effort() {
        let mut initial = default_summary(1, 1);
        initial.stream_enabled = false;
        initial.selected_role_prompt = "角色A".to_string();
        initial.roles[1].reasoning_effort = Some(ReasoningEffort::Max);
        let mut harness = Harness::new(SettingsState::Ok(initial)).load();
        harness.controller.send_message("q1");
        let first = harness.last_send();
        let value: Value = serde_json::from_str(&first.request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["reasoning_effort"], "max");
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("a1"));
        let bytes_before = harness.on_disk_bytes(1).unwrap();
        let mut summary = default_summary(1, 2);
        summary.stream_enabled = false;
        summary.selected_role_prompt = "角色A".to_string();
        summary.roles[1].model = "deepseek-v4-flash".to_string();
        summary.roles[1].reasoning_effort = None;
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.model = "deepseek-v4-flash".to_string();
        edit.role_prompt = "角色A".to_string();
        edit.reasoning_effort = None;
        edit.stream_enabled = None;
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes(1).unwrap(), bytes_before);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.settings.selected_role_prompt(), "角色A");
        assert_eq!(snapshot.settings.selected_effort(), None);
        assert!(!snapshot.settings.stream_enabled());
        harness.controller.send_message("q2");
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["model"], "deepseek-v4-flash");
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "角色A".to_string()),
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string())
            ]
        );
    }

    #[test]
    fn save_role_prompt_trims_preserves_clears_without_touching_history() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.controller.send_message("q1");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("a1"));
        let bytes_before = harness.on_disk_bytes(1).unwrap();
        let mut summary = default_summary(1, 2);
        summary.selected_role_prompt = "温和\n简洁".to_string();
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.role_prompt = "  温和\n简洁  ".to_string();
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["role"]["rolePrompt"], "温和\n简洁");
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes(1).unwrap(), bytes_before);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(
            harness
                .controller
                .snapshot()
                .settings
                .selected_role_prompt(),
            "温和\n简洁"
        );
        harness.controller.send_message("q2");
        let second = harness.last_send();
        assert_eq!(
            body_messages(&second.request_body)[0],
            ("system".to_string(), "温和\n简洁".to_string())
        );
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &success_result("a2"));
        let mut cleared = default_summary(1, 3);
        cleared.selected_role_prompt.clear();
        harness.set_save_responses(vec![Ok(SettingsState::Ok(cleared))]);
        let mut edit = edit_draft(1, 2, "阿禾");
        edit.role_prompt = "   ".to_string();
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Saved
        );
        assert_eq!(harness.sends().len(), 2);
        harness.controller.send_message("q3");
        let third = harness.last_send();
        let messages = body_messages(&third.request_body);
        assert_eq!(messages[0].0, "user");
        assert!(messages.iter().all(|(role, _)| role != "system"));
        assert_eq!(messages.len(), 5);
    }

    #[test]
    fn reasoning_content_is_not_requested_or_stored() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.controller.send_message("question");
        let send = harness.last_send();
        assert!(!send.request_body.contains("thinking"));
        assert!(!send.request_body.contains("reasoning_content"));
        let response_body = r#"{"choices":[{"message":{"role":"assistant","content":"answer","reasoning_content":"private chain"}}]}"#;
        harness.controller.on_request_result(
            RequestId::new(send.request_id),
            &serde_json::json!({"ok": true, "body": response_body}).to_string(),
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "answer");
        let disk = String::from_utf8(harness.on_disk_bytes(1).unwrap()).unwrap();
        assert!(!disk.contains("private chain"));
        assert!(!disk.contains("reasoning_content"));
    }

    #[test]
    fn target_reasoning_effort_matrix_and_non_target_omission() {
        for (effort, wire) in [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ] {
            let mut summary = default_summary(1, 1);
            summary.selected_role_prompt.clear();
            summary.roles[1].reasoning_effort = Some(effort);
            let mut harness = Harness::new(SettingsState::Ok(summary)).load();
            harness.controller.send_message("hi");
            let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
            assert_eq!(value["reasoning_effort"], wire);
            assert_eq!(value["stream"], true);
        }
        for base in [
            "https://api.deepseek.com/",
            "https://API.DeepSeek.COM:443/",
            "  https://api.deepseek.com  ",
        ] {
            let mut summary = default_summary(1, 1);
            summary.services[0].base_url = base.to_string();
            summary.services[0].source = "https://api.deepseek.com".to_string();
            summary.selected_role_prompt.clear();
            summary.roles[1].reasoning_effort = Some(ReasoningEffort::High);
            let mut harness = Harness::new(SettingsState::Ok(summary)).load();
            harness.controller.send_message("hi");
            let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
            assert_eq!(value["reasoning_effort"], "high", "{base}");
        }

        let mut summary = default_summary(1, 1);
        summary.services[0].base_url = "https://proxy.example".to_string();
        summary.services[0].source = "https://proxy.example".to_string();
        summary.selected_role_prompt.clear();
        summary.roles[1].reasoning_effort = Some(ReasoningEffort::High);
        let mut harness = Harness::new(SettingsState::Ok(summary)).load();
        let mut edit = edit_draft(1, 1, "阿禾");
        edit.role_prompt.clear();
        edit.reasoning_effort = Some(ReasoningEffort::High);
        assert_eq!(
            harness.controller.request_save_role(edit),
            RoleSaveOutcome::Rejected(RoleSaveRejection::Invalid)
        );
        assert_eq!(harness.save_calls(), 0);
        harness.controller.send_message("hi");
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert!(value.get("reasoning_effort").is_none());
    }

    #[test]
    fn role_save_gateway_errors_map_and_preserve_old_state() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        let cases = [
            (SaveSettingsError::Invalid, RoleSaveRejection::Invalid),
            (SaveSettingsError::Stale, RoleSaveRejection::Stale),
            (
                SaveSettingsError::RoleNotFound,
                RoleSaveRejection::RoleNotFound,
            ),
            (
                SaveSettingsError::NameInvalid,
                RoleSaveRejection::NameInvalid,
            ),
            (
                SaveSettingsError::NameDuplicate,
                RoleSaveRejection::NameDuplicate,
            ),
            (
                SaveSettingsError::ServiceRequired,
                RoleSaveRejection::ServiceRequired,
            ),
            (
                SaveSettingsError::ServiceNotFound,
                RoleSaveRejection::ServiceNotFound,
            ),
            (
                SaveSettingsError::ServiceDuplicate,
                RoleSaveRejection::ServiceDuplicate,
            ),
            (
                SaveSettingsError::KeyRequired,
                RoleSaveRejection::KeyRequired,
            ),
            (
                SaveSettingsError::RoleTooLong,
                RoleSaveRejection::RoleTooLong,
            ),
            (
                SaveSettingsError::RoleInvalid,
                RoleSaveRejection::RoleInvalid,
            ),
            (SaveSettingsError::Storage, RoleSaveRejection::Storage),
        ];
        for (index, (error, rejection)) in cases.into_iter().enumerate() {
            harness.set_save_responses(vec![Err(error)]);
            assert_eq!(
                harness
                    .controller
                    .request_save_role(edit_draft(1, 1, "阿禾")),
                RoleSaveOutcome::Rejected(rejection),
                "{error:?}"
            );
            assert_eq!(harness.sends().len(), 0);
            assert_eq!(harness.save_calls(), index + 1);
            let snapshot = harness.controller.snapshot();
            assert_eq!(snapshot.selected_role_id, 1);
            assert_eq!(snapshot.messages().len(), 0);
            assert!(matches!(snapshot.settings, SettingsState::Ok(_)));
        }

        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.set_save_responses(vec![Err(SaveSettingsError::Unreadable)]);
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾")),
            RoleSaveOutcome::Unverifiable
        );
        assert!(matches!(
            harness.controller.snapshot().settings,
            SettingsState::Unreadable
        ));
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.set_save_responses(vec![Err(SaveSettingsError::Newer)]);
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾")),
            RoleSaveOutcome::Newer
        );
        assert!(harness.controller.snapshot().settings.is_newer());
    }

    #[test]
    fn clear_availability_matches_loading_empty_unconfigured_and_waiting() {
        let mut harness = Harness::new(SettingsState::Missing(SettingsSummary::missing_default()));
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
        let mut plain = Harness::new(plain_state(1, true)).load();
        plain.controller.send_message("hi");
        let waiting = plain.controller.snapshot();
        assert!(waiting.clear_available());
        assert_eq!(waiting.clear_block_reason(), None);
        assert!(!waiting.clear_locks_chat());
    }

    #[test]
    fn clear_start_hides_old_state_and_removes_only_known_files() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        assert_eq!(
            harness.controller.send_message("old question"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let old_request_id = harness.last_send().request_id;
        harness
            .controller
            .on_request_result(RequestId::new(old_request_id), &success_result("old reply"));
        let role_dir = harness.chat_dir.join("role-1");
        fs::create_dir_all(&role_dir).unwrap();
        fs::write(role_dir.join("conversation.v1.json.tmp"), b"tmp").unwrap();
        fs::write(role_dir.join("conversation.v1.json.corrupt-1"), b"corrupt").unwrap();
        fs::write(harness.chat_dir.join("settings.bin"), b"settings").unwrap();
        fs::write(harness.chat_dir.join("notes.txt"), b"keep").unwrap();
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
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.clear_generation, 2);
        assert_eq!(outcome.scope, Some(ClearScope::current(1)));
        let after = harness.controller.snapshot();
        assert_eq!(after.clear_state, ClearState::Ready);
        assert_eq!(after.clear_generation, 2);
        assert!(after.messages().is_empty());
        assert!(after.clear_available());
        assert_eq!(after.settings, plain_state(1, true));
        assert!(after.request_revision > revision_before);
        assert_eq!(harness.revoke_calls(), vec![(1, vec![1], 5_000)]);
        assert!(!harness.role_path(1).exists());
        assert!(!role_dir.join("conversation.v1.json.tmp").exists());
        assert!(!role_dir.join("conversation.v1.json.corrupt-1").exists());
        assert!(!harness.chat_dir.join("conversation.v1.json.clear").exists());
        assert_eq!(
            fs::read(harness.chat_dir.join("settings.bin")).unwrap(),
            b"settings"
        );
        assert_eq!(
            fs::read(harness.chat_dir.join("notes.txt")).unwrap(),
            b"keep"
        );
        assert!(harness.controller.request_list().entries.is_empty());
        assert!(harness.controller.request_detail(old_request_id).is_none());
    }

    #[test]
    fn clear_marker_write_unknown_rechecks_to_cleared_or_not_started() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("old");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("reply"));
        harness.store().set_faults(StoreFaults {
            fail_marker_write_dir_sync: true,
            ..StoreFaults::default()
        });
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(outcome.result, ClearResult::PendingVerification);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::PendingVerification);
        assert!(snapshot.messages().is_empty());
        assert!(harness.chat_dir.join("conversation.v1.json.clear").exists());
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
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.clear_generation, 2);
        assert_eq!(harness.revoke_calls(), vec![(1, vec![1], 5_000)]);
        assert!(!harness.chat_dir.join("conversation.v1.json.clear").exists());
        assert!(!harness.role_path(1).exists());

        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.controller.send_message("old");
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("reply"));
        harness.store().set_faults(StoreFaults {
            fail_marker_write_dir_sync: true,
            ..StoreFaults::default()
        });
        let outcome = harness.controller.clear(ClearAction::Start, 1);
        assert_eq!(outcome.result, ClearResult::PendingVerification);
        harness.store().clear_faults();
        fs::remove_file(harness.chat_dir.join("conversation.v1.json.clear")).unwrap();
        let outcome = harness.controller.clear(ClearAction::Recheck, 2);
        assert_eq!(outcome.result, ClearResult::NotStarted);
        assert_eq!(outcome.scope, None);
        assert_eq!(harness.controller.snapshot().clear_state, ClearState::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert!(harness.role_path(1).exists());
        assert!(harness.revoke_calls().is_empty());
    }

    #[test]
    fn startup_absent_marker_sync_failure_rechecks_to_restored() {
        let harness = Harness::new(plain_state(1, true));
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
        harness.store().set_faults(StoreFaults {
            fail_marker_absent_dir_sync: true,
            ..StoreFaults::default()
        });
        let mut harness = harness;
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
        assert_eq!(outcome.result, ClearResult::Restored);
        assert_eq!(outcome.clear_generation, 1);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert!(snapshot.clear_available());
        assert!(harness.role_path(1).exists());
        assert!(harness.revoke_calls().is_empty());
    }

    #[test]
    fn restart_after_marker_invisible_sync_failure_stays_locked_until_sync() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
        harness.store().set_faults(StoreFaults {
            fail_marker_remove_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(
            harness.controller.clear(ClearAction::Start, 1).result,
            ClearResult::PendingVerification
        );
        assert!(!harness.chat_dir.join("conversation.v1.json.clear").exists());
        assert!(!harness.role_path(1).exists());
        let (mut restarted, _settings, transport) = harness.reopen(plain_state(1, true));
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
        assert_eq!(outcome.result, ClearResult::Restored);
        let snapshot = restarted.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert!(snapshot.clear_available());
        assert!(snapshot.messages().is_empty());
        assert!(matches!(
            restarted.send_message_with_generation("new", 1),
            SendOutcome::Accepted { .. }
        ));
        let sends = transport.0.lock().unwrap().sends.clone();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].clear_generation, 1);
    }

    #[test]
    fn startup_marker_present_sync_failure_rechecks_with_new_generation() {
        let harness = Harness::new(plain_state(1, true));
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
        assert_eq!(
            harness.store().write_clear_marker(&ClearScope::current(1)),
            MarkerWriteOutcome::Written
        );
        harness.store().set_faults(StoreFaults {
            fail_marker_present_dir_sync: true,
            ..StoreFaults::default()
        });
        let mut harness = harness;
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.clear_state, ClearState::PendingVerification);
        assert_eq!(snapshot.clear_generation, 1);
        assert!(snapshot.messages().is_empty());
        harness.store().clear_faults();
        let outcome = harness.controller.clear(ClearAction::Recheck, 1);
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(outcome.clear_generation, 2);
        assert_eq!(harness.revoke_calls(), vec![(1, vec![1], 5_000)]);
        assert!(!harness.chat_dir.join("conversation.v1.json.clear").exists());
        assert!(!harness.role_path(1).exists());
    }

    #[test]
    fn unreadable_chat_directory_is_pending_not_absent() {
        let harness = Harness::new(plain_state(1, true));
        let _ = fs::remove_dir_all(&harness.chat_dir);
        fs::write(&harness.chat_dir, b"not a directory").unwrap();
        let mut harness = harness;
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
        assert_eq!(fs::read(&harness.chat_dir).unwrap(), b"not a directory");
    }

    #[test]
    fn marker_removed_sync_failure_is_pending_and_never_deletes_new_history() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.write_role(1, &completed_conversation_bytes("old", "reply"));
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
        assert!(!harness.chat_dir.join("conversation.v1.json.clear").exists());
        assert!(!harness.role_path(1).exists());
        assert_eq!(
            harness.controller.send_message_with_generation("x", 2),
            SendOutcome::Rejected(SendRejection::ClearInProgress)
        );
        harness.store().clear_faults();
        harness.write_role(1, &completed_conversation_bytes("new", "fresh"));
        let outcome = harness.controller.clear(ClearAction::Recheck, 2);
        assert_eq!(outcome.result, ClearResult::Restored);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.clear_state, ClearState::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].text, "new");
        assert!(harness.role_path(1).exists());
    }

    #[test]
    fn max_effort_stream_uses_existing_content_limit_and_expiry_layers() {
        let mut summary = default_summary(1, 1);
        summary.roles[1].reasoning_effort = Some(ReasoningEffort::Max);
        let mut harness = Harness::new(SettingsState::Ok(summary.clone())).load();
        harness.controller.send_message("hi");
        let first = harness.last_send();
        let value: Value = serde_json::from_str(&first.request_body).unwrap();
        assert_eq!(value["stream"], true);
        assert_eq!(value["reasoning_effort"], "max");
        for size in [50_000, 50_000, 50_000, 50_000, 35_000, 35_000] {
            harness.controller.on_request_stream_data(
                RequestId::new(first.request_id),
                &stream_content(&"a".repeat(size)),
            );
        }
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &stream_end_result());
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
        assert_eq!(
            harness.controller.snapshot().settings,
            SettingsState::Ok(summary.clone())
        );
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let second = harness.last_send();
        harness
            .controller
            .on_request_stream_data(RequestId::new(second.request_id), &stream_content("slow"));
        assert!(harness
            .controller
            .expire_request(RequestId::new(second.request_id)));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Timeout)
        );
        assert_eq!(snapshot.failure_message(), Some("等待模型回复超时"));
        assert_eq!(snapshot.stream().unwrap().text, "slow");
        assert_eq!(
            snapshot.stream().unwrap().state,
            StreamProjectionState::FailedPartial
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(
            harness.controller.snapshot().settings,
            SettingsState::Ok(summary)
        );
    }

    #[test]
    fn profile_locked_per_request_and_save_clear_keep_history() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.set_profile("P-MARKER-A");
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let first = harness.last_send();
        assert_eq!(
            body_messages(&first.request_body),
            vec![
                ("system".to_string(), "P-MARKER-A".to_string()),
                ("user".to_string(), "q1".to_string())
            ]
        );
        let record = harness.controller.request_detail(first.request_id).unwrap();
        let content = record.content.as_ref().unwrap();
        assert_eq!(content.profile.as_deref(), Some("P-MARKER-A"));
        assert!(!content.profile_excluded);
        assert!(!format!("{:?}", harness.controller.snapshot()).contains("P-MARKER-A"));
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("a1"));
        let bytes_before = harness.on_disk_bytes(1).unwrap();
        assert!(!String::from_utf8(bytes_before.clone())
            .unwrap()
            .contains("P-MARKER-A"));
        let timeline_before = harness.controller.snapshot().timeline_generation;
        let selected_before = harness.controller.snapshot().selected_role_id;
        let requests_before = harness.controller.request_list();

        assert_eq!(
            harness
                .controller
                .request_save_profile("  P-MARKER-B  ".to_string()),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(
            harness.profile_save_requests(),
            vec!["P-MARKER-B".to_string()]
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes(1).unwrap(), bytes_before);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.selected_role_id, selected_before);
        assert_eq!(snapshot.timeline_generation, timeline_before);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(harness.controller.request_list(), requests_before);
        assert!(!format!("{snapshot:?}").contains("P-MARKER-B"));
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Loaded {
                text: "P-MARKER-B".to_string()
            }
        );
        let old = harness.controller.request_detail(first.request_id).unwrap();
        assert_eq!(
            old.content.as_ref().unwrap().profile.as_deref(),
            Some("P-MARKER-A")
        );
        assert!(old.body.as_ref().unwrap().contains("P-MARKER-A"));

        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let second = harness.last_send();
        assert_eq!(
            body_messages(&second.request_body),
            vec![
                ("system".to_string(), "P-MARKER-B".to_string()),
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string())
            ]
        );
        assert_eq!(
            harness
                .controller
                .request_detail(second.request_id)
                .unwrap()
                .content
                .as_ref()
                .unwrap()
                .profile
                .as_deref(),
            Some("P-MARKER-B")
        );
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &success_result("a2"));

        assert_eq!(
            harness
                .controller
                .request_save_profile("   \n ".to_string()),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(
            harness.profile_save_requests(),
            vec!["P-MARKER-B".to_string(), String::new()]
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let third = harness.last_send();
        assert_eq!(
            body_messages(&third.request_body),
            vec![
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string()),
                ("assistant".to_string(), "a2".to_string()),
                ("user".to_string(), "q3".to_string())
            ]
        );
        let third_content = harness
            .controller
            .request_detail(third.request_id)
            .unwrap()
            .content
            .clone()
            .unwrap();
        assert_eq!(third_content.profile, None);
        assert!(!third_content.profile_excluded);
        assert_eq!(harness.controller.request_list().entries.len(), 3);
        assert_eq!(
            harness
                .controller
                .request_detail(first.request_id)
                .unwrap()
                .content
                .as_ref()
                .unwrap()
                .profile
                .as_deref(),
            Some("P-MARKER-A")
        );
    }

    #[test]
    fn profile_retry_reads_current_value_and_preserves_old_attempt_records() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.set_profile("P-OLD");
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("auth"));
        assert_eq!(
            harness.controller.request_save_profile("P-NEW".to_string()),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Auth)
        );
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let retry = harness.last_send();
        assert_eq!(
            body_messages(&retry.request_body),
            vec![
                ("system".to_string(), "P-NEW".to_string()),
                ("user".to_string(), "q1".to_string())
            ]
        );
        assert_eq!(
            harness
                .controller
                .request_detail(retry.request_id)
                .unwrap()
                .content
                .as_ref()
                .unwrap()
                .profile
                .as_deref(),
            Some("P-NEW")
        );
        assert_eq!(
            harness
                .controller
                .request_detail(first.request_id)
                .unwrap()
                .content
                .as_ref()
                .unwrap()
                .profile
                .as_deref(),
            Some("P-OLD")
        );
        assert!(harness
            .controller
            .request_detail(first.request_id)
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .contains("P-OLD"));
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        assert_eq!(harness.profile_read_calls(), 2);
        harness
            .controller
            .on_request_result(RequestId::new(retry.request_id), &success_result("a1"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(harness.on_disk(1).unwrap().messages.len(), 2);
    }

    #[test]
    fn profile_save_gates_normalize_errors_and_no_side_effects() {
        let mut harness = Harness::new(plain_state(1, true));
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Unavailable
        );
        assert_eq!(
            harness.controller.request_save_profile("x".to_string()),
            ProfileSaveOutcome::Busy
        );
        let mut harness = harness.load();
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let pending = harness.last_send();
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Busy
        );
        assert_eq!(
            harness.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Busy
        );
        harness
            .controller
            .on_request_result(RequestId::new(pending.request_id), &success_result("a1"));
        assert_eq!(
            harness.controller.request_save_profile("你".repeat(1001)),
            ProfileSaveOutcome::Rejected(ProfileSaveRejection::TooLong)
        );
        assert_eq!(
            harness
                .controller
                .request_save_profile("a\u{0007}b".to_string()),
            ProfileSaveOutcome::Rejected(ProfileSaveRejection::Invalid)
        );
        assert!(harness.profile_save_requests().is_empty());
        assert_eq!(harness.sends().len(), 1);
        harness.set_save_profile_responses(vec![
            Err(SaveProfileError::TooLong),
            Err(SaveProfileError::Invalid),
            Err(SaveProfileError::Storage),
        ]);
        assert_eq!(
            harness.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Rejected(ProfileSaveRejection::TooLong)
        );
        assert_eq!(
            harness.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Rejected(ProfileSaveRejection::Invalid)
        );
        assert_eq!(
            harness.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Rejected(ProfileSaveRejection::Storage)
        );
        assert_eq!(
            harness.profile_save_requests(),
            vec!["P".to_string(), "P".to_string(), "P".to_string()]
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        let timeline = harness.controller.snapshot().timeline_generation;
        assert_eq!(
            harness.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(harness.controller.snapshot().timeline_generation, timeline);
        assert_eq!(harness.controller.snapshot().selected_role_id, 1);
        assert_eq!(harness.controller.request_list().entries.len(), 1);
        assert_eq!(harness.sends().len(), 1);

        harness.set_select_responses(vec![Ok(default_state(2, 2))]);
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            harness.controller.switch_begin(
                2,
                snapshot.timeline_generation,
                snapshot.clear_generation
            ),
            SwitchStep::Started
        );
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Busy
        );
        assert_eq!(
            harness.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Busy
        );
        assert_eq!(
            harness.controller.switch_continue(),
            SwitchOutcome::Switched { role_id: 2 }
        );

        let mut clearing = Harness::new(plain_state(1, true)).load();
        clearing.set_revoke_results(vec![false]);
        let snapshot = clearing.controller.snapshot();
        assert_eq!(
            clearing
                .controller
                .clear_with_scope_kind(
                    ClearAction::Start,
                    ClearScopeKind::Current,
                    snapshot.clear_generation
                )
                .result,
            ClearResult::Incomplete
        );
        assert_eq!(
            clearing.controller.request_profile(),
            ProfileReadOutcome::ClearInProgress
        );
        assert_eq!(
            clearing.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::ClearInProgress
        );

        let mut unreadable = Harness::new(SettingsState::Unreadable).load();
        assert_eq!(
            unreadable.controller.request_profile(),
            ProfileReadOutcome::Unverifiable
        );
        assert_eq!(
            unreadable.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Unverifiable
        );
        assert_eq!(unreadable.profile_read_calls(), 0);
        let mut newer = Harness::new(SettingsState::Newer).load();
        assert_eq!(
            newer.controller.request_profile(),
            ProfileReadOutcome::Newer
        );
        assert_eq!(
            newer.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Newer
        );
        assert_eq!(newer.profile_read_calls(), 0);

        let mut missing =
            Harness::new(SettingsState::Missing(SettingsSummary::missing_default())).load();
        assert_eq!(
            missing.controller.request_profile(),
            ProfileReadOutcome::Loaded {
                text: String::new()
            }
        );
        assert_eq!(
            missing.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(
            missing.controller.request_profile(),
            ProfileReadOutcome::Loaded {
                text: "P".to_string()
            }
        );
        assert!(missing.sends().is_empty());
    }

    #[test]
    fn profile_save_unknown_recheck_compares_readback() {
        let rechecked = || match plain_state(1, true) {
            SettingsState::Ok(mut summary) => {
                summary.settings_version = 2;
                SettingsState::Ok(summary)
            }
            other => other,
        };
        let mut equal = Harness::new(plain_state(1, true)).load();
        equal.set_save_profile_responses(vec![Err(SaveProfileError::Unknown)]);
        equal.set_recheck_responses(vec![rechecked()]);
        equal.set_profile("P-NEW");
        assert_eq!(
            equal
                .controller
                .request_save_profile("  P-NEW  ".to_string()),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(equal.profile_save_requests(), vec!["P-NEW".to_string()]);
        assert_eq!(equal.sends().len(), 0);
        assert_eq!(equal.controller.snapshot().messages().len(), 0);
        assert_eq!(equal.profile_read_calls(), 1);
        assert_eq!(
            equal
                .controller
                .snapshot()
                .settings
                .summary()
                .unwrap()
                .settings_version,
            2
        );

        let mut mismatch = Harness::new(plain_state(1, true)).load();
        mismatch.set_save_profile_responses(vec![Err(SaveProfileError::Unknown)]);
        mismatch.set_recheck_responses(vec![rechecked()]);
        mismatch.set_profile("P-OLD");
        assert_eq!(
            mismatch
                .controller
                .request_save_profile("P-NEW".to_string()),
            ProfileSaveOutcome::Rejected(ProfileSaveRejection::Storage)
        );
        assert_eq!(mismatch.sends().len(), 0);
        assert_eq!(mismatch.controller.snapshot().messages().len(), 0);
        assert_eq!(mismatch.profile_read_calls(), 1);
        assert_eq!(
            mismatch
                .controller
                .snapshot()
                .settings
                .summary()
                .unwrap()
                .settings_version,
            2
        );
        assert_eq!(
            mismatch.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(
            body_messages(&mismatch.last_send().request_body)[0],
            ("system".to_string(), "P-OLD".to_string())
        );

        let mut read_unreadable = Harness::new(plain_state(1, true)).load();
        read_unreadable.set_save_profile_responses(vec![Err(SaveProfileError::Unknown)]);
        read_unreadable.set_recheck_responses(vec![rechecked()]);
        read_unreadable.set_read_profile_responses(vec![ProfileRead::Unreadable]);
        assert_eq!(
            read_unreadable
                .controller
                .request_save_profile("P".to_string()),
            ProfileSaveOutcome::Unverifiable
        );
        assert!(matches!(
            read_unreadable.controller.snapshot().settings,
            SettingsState::Unreadable
        ));

        let mut read_newer = Harness::new(plain_state(1, true)).load();
        read_newer.set_save_profile_responses(vec![Err(SaveProfileError::Unknown)]);
        read_newer.set_recheck_responses(vec![rechecked()]);
        read_newer.set_read_profile_responses(vec![ProfileRead::Newer]);
        assert_eq!(
            read_newer.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Newer
        );
        assert!(read_newer.controller.snapshot().settings.is_newer());

        let mut recheck_unreadable = Harness::new(plain_state(1, true)).load();
        recheck_unreadable.set_save_profile_responses(vec![Err(SaveProfileError::Unknown)]);
        recheck_unreadable.set_recheck_responses(vec![SettingsState::Unreadable]);
        assert_eq!(
            recheck_unreadable
                .controller
                .request_save_profile("P".to_string()),
            ProfileSaveOutcome::Unverifiable
        );
        assert!(matches!(
            recheck_unreadable.controller.snapshot().settings,
            SettingsState::Unreadable
        ));

        let mut recheck_newer = Harness::new(plain_state(1, true)).load();
        recheck_newer.set_save_profile_responses(vec![Err(SaveProfileError::Unknown)]);
        recheck_newer.set_recheck_responses(vec![SettingsState::Newer]);
        assert_eq!(
            recheck_newer
                .controller
                .request_save_profile("P".to_string()),
            ProfileSaveOutcome::Newer
        );
        assert!(recheck_newer.controller.snapshot().settings.is_newer());

        let mut empty = Harness::new(plain_state(1, true)).load();
        empty.set_save_profile_responses(vec![Err(SaveProfileError::Unknown)]);
        empty.set_recheck_responses(vec![rechecked()]);
        empty.set_profile("");
        assert_eq!(
            empty.controller.request_save_profile("   ".to_string()),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(empty.profile_save_requests(), vec![String::new()]);
        assert_eq!(empty.profile_read_calls(), 1);

        let mut save_unreadable = Harness::new(plain_state(1, true)).load();
        save_unreadable.set_save_profile_responses(vec![Err(SaveProfileError::Unreadable)]);
        assert_eq!(
            save_unreadable
                .controller
                .request_save_profile("P".to_string()),
            ProfileSaveOutcome::Unverifiable
        );
        assert!(matches!(
            save_unreadable.controller.snapshot().settings,
            SettingsState::Unreadable
        ));
        let mut save_newer = Harness::new(plain_state(1, true)).load();
        save_newer.set_save_profile_responses(vec![Err(SaveProfileError::Newer)]);
        assert_eq!(
            save_newer.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Newer
        );
        assert!(save_newer.controller.snapshot().settings.is_newer());
    }

    #[test]
    fn profile_locked_read_failure_recheck_and_rejections() {
        let mut recovered = Harness::new(plain_state(1, true)).load();
        recovered.set_profile("P-RE");
        recovered.set_read_profile_responses(vec![ProfileRead::Unreadable]);
        recovered.set_recheck_responses(vec![plain_state(1, true)]);
        assert_eq!(
            recovered.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = recovered.last_send();
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "P-RE".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
        assert_eq!(recovered.profile_read_calls(), 2);

        let mut second_unreadable = Harness::new(plain_state(1, true)).load();
        second_unreadable
            .set_read_profile_responses(vec![ProfileRead::Unreadable, ProfileRead::Unreadable]);
        second_unreadable.set_recheck_responses(vec![plain_state(1, true)]);
        assert_eq!(
            second_unreadable.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::Unavailable)
        );
        assert!(second_unreadable.sends().is_empty());
        assert_eq!(second_unreadable.controller.snapshot().messages().len(), 0);
        assert!(matches!(
            second_unreadable.controller.snapshot().settings,
            SettingsState::Unreadable
        ));
        assert_eq!(second_unreadable.profile_read_calls(), 2);

        let mut recheck_unreadable = Harness::new(plain_state(1, true)).load();
        recheck_unreadable.set_read_profile_responses(vec![ProfileRead::Unreadable]);
        recheck_unreadable.set_recheck_responses(vec![SettingsState::Unreadable]);
        assert_eq!(
            recheck_unreadable.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::Unavailable)
        );
        assert!(recheck_unreadable.sends().is_empty());
        assert!(matches!(
            recheck_unreadable.controller.snapshot().settings,
            SettingsState::Unreadable
        ));

        let mut recheck_newer = Harness::new(plain_state(1, true)).load();
        recheck_newer.set_read_profile_responses(vec![ProfileRead::Unreadable]);
        recheck_newer.set_recheck_responses(vec![SettingsState::Newer]);
        assert_eq!(
            recheck_newer.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::Unavailable)
        );
        assert!(recheck_newer.sends().is_empty());
        assert!(recheck_newer.controller.snapshot().settings.is_newer());

        let mut newer_recovered = Harness::new(plain_state(1, true)).load();
        newer_recovered.set_profile("P-NEWER");
        newer_recovered.set_read_profile_responses(vec![ProfileRead::Newer]);
        newer_recovered.set_recheck_responses(vec![plain_state(1, true)]);
        assert_eq!(
            newer_recovered.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(
            body_messages(&newer_recovered.last_send().request_body)[0],
            ("system".to_string(), "P-NEWER".to_string())
        );
        assert_eq!(newer_recovered.profile_read_calls(), 2);

        let mut unconfigured = Harness::new(default_state(0, 1)).load();
        assert_eq!(
            unconfigured.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert_eq!(unconfigured.profile_read_calls(), 0);

        let mut retry_failure = Harness::new(plain_state(1, true)).load();
        retry_failure.set_profile("P1");
        retry_failure.controller.send_message("hi");
        let first = retry_failure.last_send();
        retry_failure
            .controller
            .on_request_result(RequestId::new(first.request_id), &error_result("auth"));
        retry_failure.set_read_profile_responses(vec![ProfileRead::Unreadable]);
        retry_failure.set_recheck_responses(vec![plain_state(1, true)]);
        assert_eq!(
            retry_failure.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let retry = retry_failure.last_send();
        assert_eq!(
            body_messages(&retry.request_body),
            vec![
                ("system".to_string(), "P1".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
        assert_eq!(retry_failure.profile_read_calls(), 3);
    }

    #[test]
    fn profile_shared_across_roles_with_different_services() {
        let mut summary = default_summary(1, 1);
        summary.services.push(ServiceSummary {
            id: 2,
            base_url: "https://b.example".to_string(),
            source: "https://b.example".to_string(),
            has_key: true,
            credential_version: 1,
            role_count: 1,
        });
        summary.services[0].role_count = 1;
        summary.roles[2].service_id = Some(2);
        summary.roles[2].model = "m2".to_string();
        summary.roles[2].reasoning_effort = None;
        let mut harness = Harness::new(SettingsState::Ok(summary.clone())).load();
        harness.set_profile("P-SHARED");
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let first = harness.last_send();
        assert_eq!(first.role_id, 1);
        assert_eq!(first.service_id, 1);
        assert_eq!(
            first.endpoint_url,
            format!("{DEFAULT_BASE_URL}/chat/completions")
        );
        assert_eq!(
            body_messages(&first.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("system".to_string(), "P-SHARED".to_string()),
                ("user".to_string(), "q1".to_string())
            ]
        );
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("a1"));
        let mut state2 = summary.clone();
        state2.selected_role_id = 2;
        state2.settings_version = 2;
        state2.selected_role_prompt = "设定二".to_string();
        assert_eq!(
            switch_to(&mut harness, 2, SettingsState::Ok(state2)),
            SwitchOutcome::Switched { role_id: 2 }
        );
        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let second = harness.last_send();
        assert_eq!(second.role_id, 2);
        assert_eq!(second.service_id, 2);
        assert_eq!(second.endpoint_url, "https://b.example/chat/completions");
        assert_eq!(
            body_messages(&second.request_body),
            vec![
                ("system".to_string(), "设定二".to_string()),
                ("system".to_string(), "P-SHARED".to_string()),
                ("user".to_string(), "q2".to_string())
            ]
        );
        harness
            .controller
            .on_request_result(RequestId::new(second.request_id), &success_result("a2"));
        let mut state1 = summary;
        state1.settings_version = 3;
        assert_eq!(
            switch_to(&mut harness, 1, SettingsState::Ok(state1)),
            SwitchOutcome::Switched { role_id: 1 }
        );
        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let third = harness.last_send();
        assert_eq!(
            body_messages(&third.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("system".to_string(), "P-SHARED".to_string()),
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q3".to_string())
            ]
        );
        assert_eq!(harness.profile_read_calls(), 3);
        assert_eq!(harness.controller.request_list().entries.len(), 2);
        assert!(!String::from_utf8(harness.on_disk_bytes(1).unwrap())
            .unwrap()
            .contains("P-SHARED"));
        assert!(!String::from_utf8(harness.on_disk_bytes(2).unwrap())
            .unwrap()
            .contains("P-SHARED"));
    }

    #[test]
    fn profile_budget_excluded_not_marked_sent_and_keeps_recent_turn() {
        let mut conversation = Conversation::new();
        conversation.begin_new_turn(&"u".repeat(5)).unwrap();
        conversation.complete_turn(1, "a".repeat(5)).unwrap();
        conversation.begin_new_turn(&"u".repeat(2000)).unwrap();
        conversation.complete_turn(2, "a".repeat(3990)).unwrap();
        let harness = Harness::new(plain_state(1, true));
        harness.store().save_role(1, &conversation).unwrap();
        let mut harness = harness;
        harness.controller.load();
        let profile = "P".repeat(1000);
        harness.set_profile(&profile);
        assert_eq!(
            harness.controller.send_message("now"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("user".to_string(), "u".repeat(2000)),
                ("assistant".to_string(), "a".repeat(3990)),
                ("user".to_string(), "now".to_string())
            ]
        );
        assert!(!send.request_body.contains(&profile));
        let record = harness.controller.request_detail(send.request_id).unwrap();
        let content = record.content.as_ref().unwrap();
        assert_eq!(content.profile, None);
        assert!(content.profile_excluded);
        assert!(!format!("{content:?}").contains(&profile));
        assert_eq!(
            content.unselected,
            vec![
                crate::chat::requests::UnselectedItem {
                    source: crate::chat::context_selection::Omitted::Profile,
                    reason: crate::chat::context_selection::Reason::Budget,
                },
                crate::chat::requests::UnselectedItem {
                    source: crate::chat::context_selection::Omitted::Recent { first: 1, last: 1 },
                    reason: crate::chat::context_selection::Reason::BudgetStop,
                }
            ]
        );
        assert_eq!(record.body.as_deref(), Some(send.request_body.as_str()));
    }

    #[test]
    fn profile_clear_history_preserves_and_role_save_preserves() {
        let mut harness = Harness::new(plain_state(1, true)).load();
        harness.set_profile("P-KEEP");
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let first = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(first.request_id), &success_result("a1"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(
            harness
                .controller
                .clear_with_scope_kind(
                    ClearAction::Start,
                    ClearScopeKind::Current,
                    snapshot.clear_generation
                )
                .result,
            ClearResult::Cleared
        );
        assert!(harness.profile_save_requests().is_empty());
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Loaded {
                text: "P-KEEP".to_string()
            }
        );
        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![
                ("system".to_string(), "P-KEEP".to_string()),
                ("user".to_string(), "q2".to_string())
            ]
        );

        let mut harness = Harness::new(default_state(1, 1)).load();
        harness.set_profile("P-ROLE");
        let mut summary = default_summary(1, 2);
        summary.selected_role_prompt = "新设定".to_string();
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾")),
            RoleSaveOutcome::Saved
        );
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Loaded {
                text: "P-ROLE".to_string()
            }
        );
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![
                ("system".to_string(), "新设定".to_string()),
                ("system".to_string(), "P-ROLE".to_string()),
                ("user".to_string(), "hi".to_string())
            ]
        );
    }

    #[test]
    fn profile_read_recheck_does_not_change_selection_or_records() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = harness.last_send();
        harness
            .controller
            .on_request_result(RequestId::new(send.request_id), &success_result("a1"));
        harness.set_profile("P-READ");
        let before = harness.controller.snapshot();
        let list_before = harness.controller.request_list();
        harness.set_read_profile_responses(vec![ProfileRead::Unreadable]);
        harness.set_recheck_responses(vec![default_state(1, 2)]);
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Loaded {
                text: "P-READ".to_string()
            }
        );
        let after = harness.controller.snapshot();
        assert_eq!(after.selected_role_id, before.selected_role_id);
        assert_eq!(after.timeline_generation, before.timeline_generation);
        assert_eq!(after.messages(), before.messages());
        assert_eq!(harness.controller.request_list(), list_before);
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.profile_read_calls(), 3);
    }

    #[test]
    fn profile_read_command_recheck_outcomes() {
        let mut second_unreadable = Harness::new(plain_state(1, true)).load();
        second_unreadable
            .set_read_profile_responses(vec![ProfileRead::Unreadable, ProfileRead::Unreadable]);
        second_unreadable.set_recheck_responses(vec![default_state(1, 2)]);
        assert_eq!(
            second_unreadable.controller.request_profile(),
            ProfileReadOutcome::Unverifiable
        );
        assert!(matches!(
            second_unreadable.controller.snapshot().settings,
            SettingsState::Unreadable
        ));
        assert_eq!(second_unreadable.profile_read_calls(), 2);

        let mut recheck_unreadable = Harness::new(plain_state(1, true)).load();
        recheck_unreadable.set_read_profile_responses(vec![ProfileRead::Unreadable]);
        recheck_unreadable.set_recheck_responses(vec![SettingsState::Unreadable]);
        assert_eq!(
            recheck_unreadable.controller.request_profile(),
            ProfileReadOutcome::Unverifiable
        );
        assert!(matches!(
            recheck_unreadable.controller.snapshot().settings,
            SettingsState::Unreadable
        ));

        let mut recheck_newer = Harness::new(plain_state(1, true)).load();
        recheck_newer.set_read_profile_responses(vec![ProfileRead::Unreadable]);
        recheck_newer.set_recheck_responses(vec![SettingsState::Newer]);
        assert_eq!(
            recheck_newer.controller.request_profile(),
            ProfileReadOutcome::Newer
        );
        assert!(recheck_newer.controller.snapshot().settings.is_newer());

        let mut second_newer = Harness::new(plain_state(1, true)).load();
        second_newer.set_read_profile_responses(vec![ProfileRead::Unreadable, ProfileRead::Newer]);
        second_newer.set_recheck_responses(vec![default_state(1, 2)]);
        assert_eq!(
            second_newer.controller.request_profile(),
            ProfileReadOutcome::Newer
        );
        assert!(second_newer.controller.snapshot().settings.is_newer());

        let mut newer_recovered = Harness::new(plain_state(1, true)).load();
        newer_recovered.set_profile("P-READ");
        newer_recovered.set_read_profile_responses(vec![ProfileRead::Newer]);
        newer_recovered.set_recheck_responses(vec![default_state(1, 2)]);
        assert_eq!(
            newer_recovered.controller.request_profile(),
            ProfileReadOutcome::Loaded {
                text: "P-READ".to_string()
            }
        );
        assert_eq!(newer_recovered.profile_read_calls(), 2);
    }

    #[test]
    fn memory_organize_proposal_save_and_correction() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        send_complete(&mut harness, "hi", "hello");
        let sends_before = harness.sends().len();
        let token = harness.controller.memory_scope_token();
        assert_eq!(token.role_id, 1);
        assert_eq!(token.memory_revision, 0);
        let MemoryViewOutcome::View(view) = harness.controller.request_memory_view(token) else {
            panic!("view failed");
        };
        assert_eq!(view.memory_availability, MemoryAvailability::Ready);
        assert_eq!(view.memory_revision, 0);
        assert_eq!(view.native_revision, 0);
        assert!(view.core.is_empty());
        assert!(view.can_organize);
        assert_eq!(view.remaining_turns, 1);
        assert!(!view.proposal_pending);
        assert!(view.now.starts_with("20") && view.now.ends_with('Z'));

        let preview = match harness.controller.request_memory_organize_preview(token) {
            MemoryOrganizePreviewOutcome::Preview(preview) => preview,
            other => panic!("preview failed: {other:?}"),
        };
        assert_eq!(preview.turns, vec![1]);
        assert_eq!(preview.first_turn, 1);
        assert_eq!(preview.last_turn, 1);
        assert_eq!(preview.turn_count, 1);
        assert_eq!(preview.remaining_turns, 0);
        assert_eq!(preview.service_category, ServiceCategory::Official);
        assert_eq!(preview.model, DEFAULT_MODEL);
        assert_eq!(preview.memory_revision, 0);
        assert!(preview.request_body.contains("当前时间："));
        assert!(preview.request_body.contains("## 待整理对话"));
        assert_eq!(preview.composition.turn_count, 1);
        assert_eq!(harness.sends().len(), sends_before);
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Loaded {
                text: String::new()
            }
        );

        let request_id = match harness
            .controller
            .request_memory_organize_start(token, preview.preview_id)
        {
            MemoryOrganizeStartOutcome::Started { request_id } => request_id,
            other => panic!("start failed: {other:?}"),
        };
        assert_eq!(harness.sends().len(), sends_before + 1);
        let organize_send = harness.last_send();
        assert_eq!(organize_send.request_id, request_id);
        assert_eq!(organize_send.attempt_id, 0);
        assert_eq!(organize_send.request_body, preview.request_body);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.organizing_role_id, Some(1));
        assert_eq!(snapshot.memory_extraction_revision, 2);
        assert!(!snapshot.settings_enabled());
        assert_eq!(
            harness.controller.send_message("blocked"),
            SendOutcome::Rejected(SendRejection::Busy)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::Busy)
        );
        assert_eq!(
            harness.controller.request_profile(),
            ProfileReadOutcome::Busy
        );
        assert_eq!(
            harness.controller.request_save_profile("P".to_string()),
            ProfileSaveOutcome::Busy
        );
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾")),
            RoleSaveOutcome::Rejected(RoleSaveRejection::Busy)
        );
        assert_eq!(
            harness.controller.request_memory_correct(
                token,
                "m_0".to_string(),
                UserCorrectionAction::Mistaken,
                None,
                None
            ),
            MemoryWriteOutcome::Busy
        );
        assert_eq!(
            harness.controller.request_memory_organize_preview(token),
            MemoryOrganizePreviewOutcome::Busy
        );
        assert!(matches!(
            harness.controller.request_memory_view(token),
            MemoryViewOutcome::View(_)
        ));
        let list = harness
            .controller
            .request_memory_extraction_list(harness.controller.request_scope_token());
        assert_eq!(list.list.len(), 1);
        assert_eq!(list.list[0].id.get(), request_id);
        assert_eq!(list.list[0].accepted_order, 1);
        assert_eq!(list.list[0].turns, vec![1]);
        assert_eq!(list.list[0].stage, SendStage::Sending);
        assert_eq!(list.list[0].result, None);
        let detail = harness
            .controller
            .request_memory_extraction_detail(request_id, harness.controller.request_scope_token());
        let record = detail.record.unwrap();
        assert_eq!(record.body.as_deref(), Some(preview.request_body.as_str()));
        assert_eq!(record.composition, Some(preview.composition.clone()));
        assert_eq!(record.stream, false);

        let content = serde_json::json!({
            "proposals": [{
                "op": "add",
                "entry": {
                    "title": "喜欢乌龙茶",
                    "body": "你平时更喜欢喝乌龙茶。",
                    "kind": "user_statement",
                    "time": "现在",
                    "participants": ["你"],
                    "tags": ["饮食"],
                    "source_turns": [1]
                }
            }]
        })
        .to_string();
        harness
            .controller
            .on_request_result(RequestId::new(request_id), &success_result(&content));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.organizing_role_id, None);
        assert!(snapshot.memory_proposal_pending);
        assert!(snapshot.settings_enabled());
        let MemoryViewOutcome::View(view) = harness.controller.request_memory_view(token) else {
            panic!("view failed");
        };
        assert!(view.proposal_pending);
        assert_eq!(view.organize_failure, None);
        let detail = harness
            .controller
            .request_memory_extraction_detail(request_id, harness.controller.request_scope_token());
        let record = detail.record.unwrap();
        assert_eq!(
            record.result,
            Some(MemoryExtractionResult::ProposalGenerated)
        );
        assert_eq!(record.stage, SendStage::ResponseReceived);
        assert_eq!(
            harness.controller.request_memory_correct(
                token,
                "m_0".to_string(),
                UserCorrectionAction::Mistaken,
                None,
                None
            ),
            MemoryWriteOutcome::ProposalPending
        );
        assert_eq!(
            harness.controller.request_memory_organize_preview(token),
            MemoryOrganizePreviewOutcome::ProposalPending
        );
        let proposal = match harness.controller.request_memory_proposal(token) {
            MemoryProposalOutcome::Proposal(proposal) => proposal,
            other => panic!("proposal failed: {other:?}"),
        };
        assert_eq!(proposal.items.len(), 1);
        assert_eq!(proposal.items[0].op, MemoryProposalItemOp::Add);
        assert!(proposal.items[0].old_entry.is_none());
        assert_eq!(proposal.items[0].entry.title, "喜欢乌龙茶");
        assert_eq!(proposal.items[0].entry.kind, MemoryKind::UserStatement);
        assert_eq!(proposal.items[0].entry.source_turns, vec![1]);
        assert_eq!(proposal.turns, vec![1]);
        assert_eq!(proposal.count, 1);
        assert_eq!(proposal.request_id, request_id);
        assert_eq!(proposal.base_memory_revision, 0);
        assert_eq!(proposal.request_body, preview.request_body);
        assert_eq!(proposal.composition, preview.composition);

        assert_eq!(
            harness
                .controller
                .request_memory_proposal_save(token, vec![0, 0]),
            MemoryProposalSaveOutcome::Saved { memory_revision: 1 }
        );
        assert_eq!(harness.sends().len(), sends_before + 1);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.memory_revision, 1);
        assert_eq!(snapshot.native_revision, 1);
        assert!(!snapshot.memory_proposal_pending);
        assert_eq!(harness.controller.request_list().entries.len(), 1);
        assert_eq!(
            harness
                .controller
                .request_memory_proposal(harness.controller.memory_scope_token()),
            MemoryProposalOutcome::None
        );
        let snapshot_debug = format!("{snapshot:?}");
        assert!(!snapshot_debug.contains("喜欢乌龙茶"));
        assert!(!snapshot_debug.contains("乌龙茶"));
        let store_snapshot = match harness.memory_store().load(1) {
            MemoryLoad::Ready(snapshot) => snapshot,
            other => panic!("memory load failed: {other:?}"),
        };
        assert_eq!(store_snapshot.memory_revision, 1);
        assert_eq!(store_snapshot.entries.len(), 1);
        let MemoryViewOutcome::View(view) = harness
            .controller
            .request_memory_view(harness.controller.memory_scope_token())
        else {
            panic!("view failed");
        };
        assert_eq!(view.memory_revision, 1);
        assert_eq!(view.core.len(), 1);
        assert_eq!(view.core[0].title, "喜欢乌龙茶");
        assert_eq!(
            view.core[0].transferable,
            store_snapshot.entries[0].transferable
        );
        assert!(!view.can_organize);
        assert_eq!(view.remaining_turns, 0);
        let entry_id = view.core[0].id.clone();

        let token_done = harness.controller.memory_scope_token();
        assert!(matches!(
            harness.controller.request_memory_view(token),
            MemoryViewOutcome::Stale
        ));
        assert_eq!(
            harness.controller.request_memory_correct(
                token_done,
                entry_id.clone(),
                UserCorrectionAction::Changed,
                Some("现在喜欢绿茶".to_string()),
                Some("2026-12-31".to_string())
            ),
            MemoryWriteOutcome::Updated { memory_revision: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.memory_revision, 2);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(harness.sends().len(), sends_before + 1);
        let MemoryViewOutcome::View(view) = harness
            .controller
            .request_memory_view(harness.controller.memory_scope_token())
        else {
            panic!("view failed");
        };
        assert!(view
            .core
            .iter()
            .any(|entry| entry.state == memory::MemoryState::Past && entry.title == "喜欢乌龙茶"));
        assert!(view.core.iter().any(
            |entry| entry.state == memory::MemoryState::Current && entry.body == "现在喜欢绿茶"
        ));
    }

    #[test]
    fn memory_organize_invalid_empty_failed_timeout_and_send_error() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        send_complete(&mut harness, "hi", "hello");
        let (token, _preview, request_id) = begin_organize(&mut harness);
        harness
            .controller
            .on_request_result(RequestId::new(request_id), &success_result("not json"));
        let MemoryViewOutcome::View(view) = harness.controller.request_memory_view(token) else {
            panic!("view failed");
        };
        assert_eq!(view.organize_failure, Some(MemoryOrganizeFailure::Invalid));
        assert!(!view.proposal_pending);
        assert!(!view.no_proposals_notice);
        let detail = harness
            .controller
            .request_memory_extraction_detail(request_id, harness.controller.request_scope_token());
        assert_eq!(
            detail.record.unwrap().result,
            Some(MemoryExtractionResult::Invalid)
        );
        assert!(matches!(
            harness.memory_store().load(1),
            MemoryLoad::Ready(snapshot) if snapshot.memory_revision == 0 && snapshot.entries.is_empty()
        ));

        let (token, _preview, request_id) = begin_organize(&mut harness);
        harness.controller.on_request_result(
            RequestId::new(request_id),
            &success_result(r#"{"proposals":[]}"#),
        );
        let MemoryViewOutcome::View(view) = harness.controller.request_memory_view(token) else {
            panic!("view failed");
        };
        assert_eq!(view.organize_failure, None);
        assert!(view.no_proposals_notice);
        assert!(!view.proposal_pending);
        assert_eq!(
            harness
                .controller
                .request_memory_extraction_detail(
                    request_id,
                    harness.controller.request_scope_token()
                )
                .record
                .unwrap()
                .result,
            Some(MemoryExtractionResult::ProposalGenerated)
        );

        let (token, _preview, request_id) = begin_organize(&mut harness);
        harness
            .controller
            .on_request_result(RequestId::new(request_id), &error_result("network"));
        let MemoryViewOutcome::View(view) = harness.controller.request_memory_view(token) else {
            panic!("view failed");
        };
        assert_eq!(
            view.organize_failure,
            Some(MemoryOrganizeFailure::Error(ErrorCode::Network))
        );
        assert!(!view.no_proposals_notice);
        assert_eq!(
            harness
                .controller
                .request_memory_extraction_detail(
                    request_id,
                    harness.controller.request_scope_token()
                )
                .record
                .unwrap()
                .result,
            Some(MemoryExtractionResult::Failed(ErrorCode::Network))
        );

        let (token, _preview, request_id) = begin_organize(&mut harness);
        assert!(harness
            .controller
            .expire_request(RequestId::new(request_id)));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.organizing_role_id, None);
        let MemoryViewOutcome::View(view) = harness.controller.request_memory_view(token) else {
            panic!("view failed");
        };
        assert_eq!(
            view.organize_failure,
            Some(MemoryOrganizeFailure::Error(ErrorCode::Timeout))
        );
        assert_eq!(
            harness
                .controller
                .request_memory_extraction_detail(
                    request_id,
                    harness.controller.request_scope_token()
                )
                .record
                .unwrap()
                .result,
            Some(MemoryExtractionResult::Failed(ErrorCode::Timeout))
        );

        let mut send_error = Harness::new(default_state(1, 1)).load();
        send_complete(&mut send_error, "hi", "hello");
        send_error.set_fail_jni(true);
        let (token, _preview, request_id) = begin_organize(&mut send_error);
        assert_eq!(send_error.controller.snapshot().organizing_role_id, None);
        let MemoryViewOutcome::View(view) = send_error.controller.request_memory_view(token) else {
            panic!("view failed");
        };
        assert_eq!(
            view.organize_failure,
            Some(MemoryOrganizeFailure::Error(ErrorCode::Internal))
        );
        let detail = send_error.controller.request_memory_extraction_detail(
            request_id,
            send_error.controller.request_scope_token(),
        );
        let record = detail.record.unwrap();
        assert_eq!(
            record.result,
            Some(MemoryExtractionResult::Failed(ErrorCode::Internal))
        );
        assert_eq!(record.stage, SendStage::NotSent);
    }

    #[test]
    fn memory_unknown_correction_pending_resolution_and_recheck() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        seed_memory_entry(&harness, 1, "角色1记忆", "你记得角色1", 1);
        let token = harness.controller.memory_scope_token();
        let MemoryRecheckOutcome::Rechecked {
            memory_availability,
            memory_revision,
            native_revision,
            resolution,
        } = harness.controller.request_memory_recheck(token)
        else {
            panic!("recheck failed");
        };
        assert_eq!(memory_availability, MemoryAvailability::Ready);
        assert_eq!(memory_revision, 1);
        assert_eq!(native_revision, 1);
        assert_eq!(resolution, None);
        let token = harness.controller.memory_scope_token();
        let MemoryViewOutcome::View(view) = harness.controller.request_memory_view(token) else {
            panic!("view failed");
        };
        let entry_id = view.core[0].id.clone();

        harness.set_memory_faults(MemoryStoreFaults {
            fail_role_dir_sync: true,
            fail_recheck_sync: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(
            harness.controller.request_memory_correct(
                token,
                entry_id,
                UserCorrectionAction::Mistaken,
                None,
                None
            ),
            MemoryWriteOutcome::PendingVerification
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.memory_availability, MemoryAvailability::Unverified);
        assert_eq!(snapshot.memory_revision, 1);
        assert_eq!(
            snapshot.clear_current_block_reason,
            Some(ClearBlockReason::Storage)
        );
        let token_unverified = harness.controller.memory_scope_token();
        assert_eq!(token_unverified.memory_revision, 1);
        let MemoryViewOutcome::View(view) =
            harness.controller.request_memory_view(token_unverified)
        else {
            panic!("view failed");
        };
        assert!(view.core.is_empty());
        assert!(view.corrected.is_empty());
        assert_eq!(view.memory_availability, MemoryAvailability::Unverified);
        assert!(matches!(
            harness.controller.request_memory_correct(
                token_unverified,
                "m_0".to_string(),
                UserCorrectionAction::Mistaken,
                None,
                None
            ),
            MemoryWriteOutcome::Unverified
        ));

        harness.clear_memory_faults();
        let MemoryRecheckOutcome::Rechecked {
            memory_availability,
            memory_revision,
            native_revision,
            resolution,
        } = harness.controller.request_memory_recheck(token_unverified)
        else {
            panic!("recheck failed");
        };
        assert_eq!(memory_availability, MemoryAvailability::Ready);
        assert_eq!(memory_revision, 2);
        assert_eq!(native_revision, 2);
        assert_eq!(resolution, Some(MemoryResolution::Saved));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.memory_availability, MemoryAvailability::Ready);
        assert_eq!(snapshot.memory_revision, 2);
        assert_eq!(snapshot.clear_current_block_reason, None);
        let MemoryViewOutcome::View(view) = harness
            .controller
            .request_memory_view(harness.controller.memory_scope_token())
        else {
            panic!("view failed");
        };
        assert!(view.core.is_empty());
        assert_eq!(view.corrected.len(), 1);
        assert_eq!(view.corrected[0].state, memory::MemoryState::Retracted);
        assert_eq!(view.memory_revision, 2);
    }

    #[test]
    fn memory_clear_target_clears_memory_and_preserves_other_role() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        seed_memory_entry(&harness, 1, "角色1记忆", "你记得角色1", 1);
        seed_memory_entry(&harness, 2, "角色2记忆", "你记得角色2", 1);
        let token = harness.controller.memory_scope_token();
        assert!(matches!(
            harness.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Ready,
                memory_revision: 1,
                ..
            }
        ));
        harness.set_memory_faults(MemoryStoreFaults {
            fail_clear_remove: Some("current".to_string()),
            ..MemoryStoreFaults::default()
        });
        let snapshot = harness.controller.snapshot();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Incomplete);
        assert!(harness.chat_dir.join("conversation.v1.json.clear").exists());
        assert!(matches!(
            harness.memory_store().load(1),
            MemoryLoad::Ready(snapshot) if snapshot.memory_revision == 1 && snapshot.entries.len() == 1
        ));
        harness.clear_memory_faults();
        let snapshot = harness.controller.snapshot();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Retry,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert!(!harness.chat_dir.join("conversation.v1.json.clear").exists());
        let cleared = match harness.memory_store().load(1) {
            MemoryLoad::Ready(snapshot) => snapshot,
            other => panic!("memory load failed: {other:?}"),
        };
        assert_eq!(cleared.memory_revision, 2);
        assert!(cleared.entries.is_empty());
        let other = match harness.memory_store().load(2) {
            MemoryLoad::Ready(snapshot) => snapshot,
            other => panic!("memory load failed: {other:?}"),
        };
        assert_eq!(other.memory_revision, 1);
        assert_eq!(other.entries.len(), 1);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.memory_availability, MemoryAvailability::Ready);
        assert_eq!(snapshot.memory_revision, 2);
        assert!(snapshot.messages().is_empty());
        let MemoryViewOutcome::View(view) = harness
            .controller
            .request_memory_view(harness.controller.memory_scope_token())
        else {
            panic!("view failed");
        };
        assert!(view.core.is_empty());
        assert_eq!(view.memory_revision, 2);

        let snapshot = harness.controller.snapshot();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::All,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        let other = match harness.memory_store().load(2) {
            MemoryLoad::Ready(snapshot) => snapshot,
            other => panic!("memory load failed: {other:?}"),
        };
        assert_eq!(other.memory_revision, 2);
        assert!(other.entries.is_empty());
    }

    #[test]
    fn memory_clear_target_cancels_active_organize_and_drops_late_result() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        send_complete(&mut harness, "hi", "hello");
        let (_token, _preview, request_id) = begin_organize(&mut harness);
        assert_eq!(harness.controller.snapshot().organizing_role_id, Some(1));
        let snapshot = harness.controller.snapshot();
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.organizing_role_id, None);
        assert!(!snapshot.memory_proposal_pending);
        let content = serde_json::json!({
            "proposals": [{
                "op": "add",
                "entry": {
                    "title": "迟到记忆",
                    "body": "迟到的记忆不应写入。",
                    "kind": "user_statement",
                    "time": "现在",
                    "participants": ["你"],
                    "tags": ["测试"],
                    "source_turns": [1]
                }
            }]
        })
        .to_string();
        harness
            .controller
            .on_request_result(RequestId::new(request_id), &success_result(&content));
        assert!(!harness.controller.snapshot().memory_proposal_pending);
        assert_eq!(
            harness
                .controller
                .request_memory_proposal(harness.controller.memory_scope_token()),
            MemoryProposalOutcome::None
        );
        let list = harness
            .controller
            .request_memory_extraction_list(harness.controller.request_scope_token());
        assert!(list.list.is_empty());
        assert!(!list.has_evicted);
        assert!(harness
            .controller
            .request_memory_detail(harness.controller.memory_scope_token(), Vec::new())
            .eq(&MemoryDetailOutcome::Detail {
                token: harness.controller.memory_scope_token(),
                memory_revision: 0,
                entries: Vec::new(),
            }));
        assert!(matches!(
            harness.memory_store().load(1),
            MemoryLoad::Ready(snapshot) if snapshot.memory_revision == 0 && snapshot.entries.is_empty()
        ));
    }

    #[test]
    fn memory_roles_isolated_snapshot_has_no_content_and_tokens_stale() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        seed_memory_entry(&harness, 1, "角色1记忆", "你记得角色1的正文", 1);
        let token = harness.controller.memory_scope_token();
        assert!(matches!(
            harness.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Ready,
                memory_revision: 1,
                ..
            }
        ));
        let token1 = harness.controller.memory_scope_token();
        let MemoryViewOutcome::View(view1) = harness.controller.request_memory_view(token1) else {
            panic!("view failed");
        };
        assert_eq!(view1.core.len(), 1);
        assert_eq!(view1.core[0].title, "角色1记忆");
        assert!(!format!("{:?}", harness.controller.snapshot()).contains("角色1记忆"));
        assert!(!format!("{:?}", harness.controller.snapshot()).contains("你记得角色1的正文"));
        assert_eq!(
            switch_to(&mut harness, 2, default_state(2, 2)),
            SwitchOutcome::Switched { role_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.memory_availability, MemoryAvailability::Ready);
        assert_eq!(snapshot.memory_revision, 0);
        assert_eq!(snapshot.native_revision, 0);
        assert_eq!(snapshot.memory_extraction_revision, 0);
        assert!(matches!(
            harness.controller.request_memory_view(token1),
            MemoryViewOutcome::Stale
        ));
        let token2 = harness.controller.memory_scope_token();
        let MemoryViewOutcome::View(view2) = harness.controller.request_memory_view(token2) else {
            panic!("view failed");
        };
        assert!(view2.core.is_empty());
        assert!(!view2.can_organize);
        assert_eq!(view2.remaining_turns, 0);
        let list = harness
            .controller
            .request_memory_extraction_list(harness.controller.request_scope_token());
        assert!(list.list.is_empty());
        assert_eq!(list.role_id, 2);
        let old_list = harness
            .controller
            .request_memory_extraction_list(harness.controller.request_scope_token());
        assert_eq!(old_list.list.len(), 0);
        assert_eq!(
            switch_to(&mut harness, 1, default_state(1, 3)),
            SwitchOutcome::Switched { role_id: 1 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.memory_revision, 1);
        assert_eq!(snapshot.native_revision, 1);
        assert_eq!(snapshot.memory_availability, MemoryAvailability::Ready);
        assert!(!format!("{snapshot:?}").contains("角色1记忆"));
        let MemoryViewOutcome::View(view) = harness
            .controller
            .request_memory_view(harness.controller.memory_scope_token())
        else {
            panic!("view failed");
        };
        assert_eq!(view.core.len(), 1);
        assert_eq!(view.core[0].title, "角色1记忆");
    }

    #[test]
    fn memory_clear_other_role_preserves_active_organize_and_proposal() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        assert_eq!(
            switch_to(&mut harness, 2, default_state(2, 2)),
            SwitchOutcome::Switched { role_id: 2 }
        );
        send_complete(&mut harness, "r2q", "r2a");
        let (_token2, _preview2, request_id) = begin_organize(&mut harness);
        assert_eq!(harness.controller.snapshot().organizing_role_id, Some(2));
        assert_eq!(
            switch_to(&mut harness, 1, default_state(1, 3)),
            SwitchOutcome::Switched { role_id: 1 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.organizing_role_id, Some(2));
        let outcome = harness.controller.clear_with_scope_kind(
            ClearAction::Start,
            ClearScopeKind::Current,
            snapshot.clear_generation,
        );
        assert_eq!(outcome.result, ClearResult::Cleared);
        assert_eq!(harness.controller.snapshot().organizing_role_id, Some(2));
        let content = serde_json::json!({
            "proposals": [{
                "op": "add",
                "entry": {
                    "title": "角色2整理",
                    "body": "你记得角色2的整理结果。",
                    "kind": "user_statement",
                    "time": "现在",
                    "participants": ["你"],
                    "tags": ["测试"],
                    "source_turns": [1]
                }
            }]
        })
        .to_string();
        harness
            .controller
            .on_request_result(RequestId::new(request_id), &success_result(&content));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.organizing_role_id, None);
        assert_eq!(snapshot.selected_role_id, 1);
        assert!(!snapshot.memory_proposal_pending);
        assert_eq!(
            switch_to(&mut harness, 2, default_state(2, 4)),
            SwitchOutcome::Switched { role_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert!(snapshot.memory_proposal_pending);
        let MemoryViewOutcome::View(view) = harness
            .controller
            .request_memory_view(harness.controller.memory_scope_token())
        else {
            panic!("view failed");
        };
        assert!(view.proposal_pending);
        assert!(view.can_organize);
        assert_eq!(view.remaining_turns, 1);
        assert!(view.core.is_empty());
        let proposal = match harness
            .controller
            .request_memory_proposal(harness.controller.memory_scope_token())
        {
            MemoryProposalOutcome::Proposal(proposal) => proposal,
            other => panic!("proposal failed: {other:?}"),
        };
        assert_eq!(proposal.items[0].entry.title, "角色2整理");
        assert_eq!(proposal.service_category, ServiceCategory::Official);
    }

    #[test]
    fn memory_command_gates_loading_request_clear_and_unavailable() {
        let mut loading = Harness::new(default_state(1, 1));
        let token = loading.controller.memory_scope_token();
        assert_eq!(
            loading.controller.request_memory_view(token),
            MemoryViewOutcome::Busy
        );
        assert_eq!(
            loading.controller.request_memory_detail(token, Vec::new()),
            MemoryDetailOutcome::Busy
        );
        assert_eq!(
            loading.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Busy
        );
        assert_eq!(
            loading.controller.request_memory_organize_preview(token),
            MemoryOrganizePreviewOutcome::Busy
        );
        assert_eq!(
            loading.controller.request_memory_proposal(token),
            MemoryProposalOutcome::Busy
        );
        assert_eq!(
            loading.controller.request_memory_proposal_discard(token),
            MemoryProposalDiscardOutcome::Busy
        );

        let mut switching = Harness::new(default_state(1, 1)).load();
        switching.set_select_responses(vec![Ok(default_state(2, 2))]);
        let snapshot = switching.controller.snapshot();
        assert_eq!(
            switching.controller.switch_begin(
                2,
                snapshot.timeline_generation,
                snapshot.clear_generation
            ),
            SwitchStep::Started
        );
        let token = switching.controller.memory_scope_token();
        assert_eq!(
            switching.controller.request_memory_view(token),
            MemoryViewOutcome::Busy
        );
        assert_eq!(
            switching.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Busy
        );
        assert_eq!(
            switching.controller.request_memory_organize_preview(token),
            MemoryOrganizePreviewOutcome::Busy
        );
        assert!(switching
            .controller
            .request_memory_extraction_list(switching.controller.request_scope_token())
            .list
            .is_empty());

        let mut waiting = Harness::new(default_state(1, 1)).load();
        assert_eq!(
            waiting.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let token = waiting.controller.memory_scope_token();
        assert!(matches!(
            waiting.controller.request_memory_view(token),
            MemoryViewOutcome::View(_)
        ));
        assert_eq!(
            waiting.controller.request_memory_organize_preview(token),
            MemoryOrganizePreviewOutcome::Busy
        );
        assert_eq!(
            waiting.controller.request_memory_organize_start(token, 1),
            MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Busy)
        );
        assert_eq!(
            waiting.controller.request_memory_correct(
                token,
                "m_0".to_string(),
                UserCorrectionAction::Mistaken,
                None,
                None
            ),
            MemoryWriteOutcome::Rejected(MemoryWriteRejection::EntryNotFound)
        );
        assert_eq!(
            waiting
                .controller
                .request_memory_proposal_save(token, vec![0]),
            MemoryProposalSaveOutcome::ProposalMissing
        );

        let mut clearing = Harness::new(default_state(1, 1)).load();
        clearing.set_revoke_results(vec![false]);
        let snapshot = clearing.controller.snapshot();
        assert_eq!(
            clearing
                .controller
                .clear_with_scope_kind(
                    ClearAction::Start,
                    ClearScopeKind::Current,
                    snapshot.clear_generation
                )
                .result,
            ClearResult::Incomplete
        );
        let token = clearing.controller.memory_scope_token();
        assert_eq!(
            clearing.controller.request_memory_view(token),
            MemoryViewOutcome::ClearInProgress
        );
        assert_eq!(
            clearing.controller.request_memory_detail(token, Vec::new()),
            MemoryDetailOutcome::ClearInProgress
        );
        assert_eq!(
            clearing.controller.request_memory_correct(
                token,
                "m_0".to_string(),
                UserCorrectionAction::Mistaken,
                None,
                None
            ),
            MemoryWriteOutcome::ClearInProgress
        );
        assert_eq!(
            clearing.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::ClearInProgress
        );
        assert_eq!(
            clearing.controller.request_memory_organize_preview(token),
            MemoryOrganizePreviewOutcome::ClearInProgress
        );
        assert_eq!(
            clearing.controller.request_memory_organize_start(token, 1),
            MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::ClearInProgress)
        );
        assert_eq!(
            clearing.controller.request_memory_proposal(token),
            MemoryProposalOutcome::ClearInProgress
        );
        assert_eq!(
            clearing
                .controller
                .request_memory_proposal_save(token, vec![0]),
            MemoryProposalSaveOutcome::ClearInProgress
        );
        assert_eq!(
            clearing.controller.request_memory_proposal_discard(token),
            MemoryProposalDiscardOutcome::ClearInProgress
        );
        assert!(clearing
            .controller
            .request_memory_extraction_list(clearing.controller.request_scope_token())
            .list
            .is_empty());

        let unavailable = Harness::new(default_state(1, 1));
        unavailable.set_memory_faults(MemoryStoreFaults {
            fail_load_read: true,
            fail_recheck_sync: true,
            ..MemoryStoreFaults::default()
        });
        let mut unavailable = unavailable.load();
        let snapshot = unavailable.controller.snapshot();
        assert_eq!(
            snapshot.memory_availability,
            MemoryAvailability::Unavailable
        );
        let token = unavailable.controller.memory_scope_token();
        let MemoryViewOutcome::View(view) = unavailable.controller.request_memory_view(token)
        else {
            panic!("view failed");
        };
        assert_eq!(view.memory_availability, MemoryAvailability::Unavailable);
        assert_eq!(
            view.unavailable_reason,
            Some(MemoryUnavailableReason::Storage)
        );
        assert!(view.core.is_empty());
        assert_eq!(
            unavailable
                .controller
                .request_memory_organize_preview(token),
            MemoryOrganizePreviewOutcome::Unavailable
        );
        assert_eq!(
            unavailable.controller.request_memory_correct(
                token,
                "m_0".to_string(),
                UserCorrectionAction::Mistaken,
                None,
                None
            ),
            MemoryWriteOutcome::Unavailable
        );
        assert_eq!(
            unavailable.controller.request_memory_proposal(token),
            MemoryProposalOutcome::Unavailable
        );
        assert!(matches!(
            unavailable.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Unavailable,
                ..
            }
        ));
        unavailable.clear_memory_faults();
        assert!(matches!(
            unavailable.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Ready,
                memory_revision: 0,
                ..
            }
        ));
    }

    #[test]
    fn memory_proposal_save_unknown_resolves_saved_or_not_saved() {
        let proposal_content = serde_json::json!({
            "proposals": [{
                "op": "add",
                "entry": {
                    "title": "提案记忆",
                    "body": "你记得提案里的内容。",
                    "kind": "user_statement",
                    "time": "现在",
                    "participants": ["你"],
                    "tags": ["测试"],
                    "source_turns": [1]
                }
            }]
        })
        .to_string();

        let mut saved = Harness::new(default_state(1, 1)).load();
        send_complete(&mut saved, "hi", "hello");
        let (_token, _preview, _id) = begin_organize(&mut saved);
        saved.controller.on_request_result(
            RequestId::new(saved.last_send().request_id),
            &success_result(&proposal_content),
        );
        let token = saved.controller.memory_scope_token();
        saved.set_memory_faults(MemoryStoreFaults {
            fail_role_dir_sync: true,
            fail_recheck_sync: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(
            saved
                .controller
                .request_memory_proposal_save(token, vec![0]),
            MemoryProposalSaveOutcome::PendingVerification
        );
        let snapshot = saved.controller.snapshot();
        assert_eq!(snapshot.memory_availability, MemoryAvailability::Unverified);
        saved.clear_memory_faults();
        assert!(matches!(
            saved.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Ready,
                memory_revision: 1,
                resolution: Some(MemoryResolution::Saved),
                ..
            }
        ));
        let snapshot = saved.controller.snapshot();
        assert!(!snapshot.memory_proposal_pending);
        assert_eq!(snapshot.memory_revision, 1);
        let MemoryViewOutcome::View(view) = saved
            .controller
            .request_memory_view(saved.controller.memory_scope_token())
        else {
            panic!("view failed");
        };
        assert_eq!(view.core.len(), 1);
        assert_eq!(view.core[0].title, "提案记忆");
        assert_eq!(
            saved
                .controller
                .request_memory_proposal(saved.controller.memory_scope_token()),
            MemoryProposalOutcome::None
        );

        let mut not_saved = Harness::new(default_state(1, 1)).load();
        send_complete(&mut not_saved, "hi", "hello");
        let (_token, _preview, id) = begin_organize(&mut not_saved);
        not_saved
            .controller
            .on_request_result(RequestId::new(id), &success_result(&proposal_content));
        let token = not_saved.controller.memory_scope_token();
        not_saved.set_memory_faults(MemoryStoreFaults {
            fail_role_dir_sync: true,
            fail_recheck_sync: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(
            not_saved
                .controller
                .request_memory_proposal_save(token, vec![0]),
            MemoryProposalSaveOutcome::PendingVerification
        );
        let role_dir = not_saved.memory_role_dir(1);
        fs::remove_file(role_dir.join("current")).unwrap();
        fs::remove_dir_all(role_dir.join("gen-1")).unwrap();
        not_saved.clear_memory_faults();
        assert!(matches!(
            not_saved.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Ready,
                memory_revision: 0,
                resolution: Some(MemoryResolution::NotSaved),
                ..
            }
        ));
        let snapshot = not_saved.controller.snapshot();
        assert!(snapshot.memory_proposal_pending);
        let token = not_saved.controller.memory_scope_token();
        assert!(matches!(
            not_saved.controller.request_memory_proposal(token),
            MemoryProposalOutcome::Proposal(_)
        ));
        assert_eq!(
            not_saved
                .controller
                .request_memory_proposal_save(token, vec![0]),
            MemoryProposalSaveOutcome::Saved { memory_revision: 1 }
        );
        assert!(!not_saved.controller.snapshot().memory_proposal_pending);
    }

    #[test]
    fn memory_preview_is_invalidated_by_settings_change() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        send_complete(&mut harness, "hi", "hello");
        let token = harness.controller.memory_scope_token();
        let preview = match harness.controller.request_memory_organize_preview(token) {
            MemoryOrganizePreviewOutcome::Preview(preview) => preview,
            other => panic!("preview failed: {other:?}"),
        };
        let mut summary = default_summary(1, 2);
        summary.selected_role_prompt = "新设定".to_string();
        harness.set_save_responses(vec![Ok(SettingsState::Ok(summary))]);
        assert_eq!(
            harness
                .controller
                .request_save_role(edit_draft(1, 1, "阿禾")),
            RoleSaveOutcome::Saved
        );
        assert_eq!(
            harness
                .controller
                .request_memory_organize_start(token, preview.preview_id),
            MemoryOrganizeStartOutcome::Rejected(MemoryOrganizeStartRejection::Stale)
        );
    }

    #[test]
    fn memory_extraction_log_keeps_ten_independent_of_dialogue_requests() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        send_complete(&mut harness, "hi", "hello");
        assert_eq!(harness.controller.request_list().entries.len(), 1);
        for _ in 0..11 {
            let (_token, _preview, request_id) = begin_organize(&mut harness);
            harness.controller.on_request_result(
                RequestId::new(request_id),
                &success_result(r#"{"proposals":[]}"#),
            );
        }
        let list = harness
            .controller
            .request_memory_extraction_list(harness.controller.request_scope_token());
        assert_eq!(list.list.len(), 10);
        assert!(list.has_evicted);
        assert_eq!(list.list.first().unwrap().accepted_order, 11);
        assert_eq!(list.list.last().unwrap().accepted_order, 2);
        assert_eq!(harness.controller.request_list().entries.len(), 1);
        let request_revision = harness.controller.request_revision();
        let snapshot = harness.controller.snapshot();
        assert!(snapshot.memory_extraction_revision > 0);
        assert_eq!(snapshot.request_revision, request_revision);
        assert_eq!(snapshot.memory_revision, 0);
        assert_eq!(snapshot.memory_availability, MemoryAvailability::Ready);
    }

    #[test]
    fn memory_late_stage_evidence_after_terminal_and_after_clear() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        send_complete(&mut harness, "hi", "hello");
        let (_token, _preview, request_id) = begin_organize(&mut harness);
        harness
            .controller
            .on_request_result(RequestId::new(request_id), &error_result("network"));
        let revision = harness.controller.snapshot().memory_extraction_revision;
        assert!(harness
            .controller
            .on_request_stage(RequestId::new(request_id), "written"));
        assert_eq!(
            harness.controller.snapshot().memory_extraction_revision,
            revision + 1
        );
        let record = harness
            .controller
            .request_memory_extraction_detail(request_id, harness.controller.request_scope_token())
            .record
            .unwrap();
        assert_eq!(record.stage, SendStage::Written);
        assert!(record.written);
        assert_eq!(
            record.result,
            Some(MemoryExtractionResult::Failed(ErrorCode::Network))
        );
        let revision = harness.controller.snapshot().memory_extraction_revision;
        assert!(harness
            .controller
            .on_request_stage(RequestId::new(request_id), "response"));
        assert_eq!(
            harness.controller.snapshot().memory_extraction_revision,
            revision + 1
        );
        let record = harness
            .controller
            .request_memory_extraction_detail(request_id, harness.controller.request_scope_token())
            .record
            .unwrap();
        assert_eq!(record.stage, SendStage::ResponseReceived);
        assert!(record.written);
        assert!(record.response_received);
        let revision = harness.controller.snapshot().memory_extraction_revision;
        assert!(!harness
            .controller
            .on_request_stage(RequestId::new(request_id), "response"));
        assert_eq!(
            harness.controller.snapshot().memory_extraction_revision,
            revision
        );

        let mut expired = Harness::new(default_state(1, 1)).load();
        send_complete(&mut expired, "hi", "hello");
        let (_token, _preview, request_id) = begin_organize(&mut expired);
        assert!(expired
            .controller
            .expire_request(RequestId::new(request_id)));
        let record = expired
            .controller
            .request_memory_extraction_detail(request_id, expired.controller.request_scope_token())
            .record
            .unwrap();
        assert_eq!(record.stage, SendStage::Unknown);
        assert_eq!(
            record.result,
            Some(MemoryExtractionResult::Failed(ErrorCode::Timeout))
        );
        assert!(expired
            .controller
            .on_request_stage(RequestId::new(request_id), "written"));
        let record = expired
            .controller
            .request_memory_extraction_detail(request_id, expired.controller.request_scope_token())
            .record
            .unwrap();
        assert_eq!(record.stage, SendStage::Written);
        assert_eq!(
            record.result,
            Some(MemoryExtractionResult::Failed(ErrorCode::Timeout))
        );

        let mut cleared = Harness::new(default_state(1, 1)).load();
        send_complete(&mut cleared, "hi", "hello");
        let (_token, _preview, request_id) = begin_organize(&mut cleared);
        let snapshot = cleared.controller.snapshot();
        assert_eq!(
            cleared
                .controller
                .clear_with_scope_kind(
                    ClearAction::Start,
                    ClearScopeKind::Current,
                    snapshot.clear_generation
                )
                .result,
            ClearResult::Cleared
        );
        let revision = cleared.controller.snapshot().memory_extraction_revision;
        assert!(!cleared
            .controller
            .on_request_stage(RequestId::new(request_id), "written"));
        assert!(!cleared
            .controller
            .on_request_stage(RequestId::new(request_id), "response"));
        assert!(!cleared
            .controller
            .on_request_stage(RequestId::new(request_id), "pre_write"));
        assert_eq!(
            cleared.controller.snapshot().memory_extraction_revision,
            revision
        );
        assert!(cleared
            .controller
            .request_memory_extraction_detail(request_id, cleared.controller.request_scope_token(),)
            .record
            .is_none());
    }

    #[test]
    fn context_six_sources_request_body_matches_content() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        send_complete(&mut harness, "旧原文 饮品", "答一");
        send_complete(&mut harness, "饮品 old2", "\n答二\t");
        send_complete(&mut harness, "屏障", &"长".repeat(3600));
        send_complete(&mut harness, "近日", "新回复");
        assert_eq!(
            harness.controller.send_message("未完成"),
            SendOutcome::Accepted { attempt_id: 5 }
        );
        let failed = harness.last_send();
        harness.controller.on_request_result(
            RequestId::new(failed.request_id),
            &error_result("interrupted"),
        );
        seed_context_memory_entry(
            &harness,
            1,
            "乌龙茶",
            "先前的记忆",
            vec!["饮品".to_string()],
            1,
            "旧原文 饮品",
            "答一",
        );
        let token = harness.controller.memory_scope_token();
        assert!(matches!(
            harness.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Ready,
                memory_revision: 1,
                ..
            }
        ));
        assert_eq!(
            harness
                .controller
                .request_save_profile(" 档案 ".to_string()),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(
            harness.controller.send_message("  旧原文 饮品  "),
            SendOutcome::Accepted { attempt_id: 6 }
        );
        let send = harness.last_send();
        let record = harness.controller.request_detail(send.request_id).unwrap();
        let content = record.content.as_ref().unwrap();
        assert_eq!(content.system.as_deref(), Some("设定一"));
        assert_eq!(content.profile.as_deref(), Some("档案"));
        assert_eq!(content.memory.len(), 1);
        assert!(content.memory[0].contains("先前的记忆"));
        assert_eq!(content.memory_status, context_selection::Status::Included);
        assert_eq!(
            content
                .related_history
                .iter()
                .map(|entry| entry.turn_number)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(content.history_status, context_selection::Status::Included);
        assert!(!content.recent.is_empty());
        assert_eq!(content.current_input.content, "  旧原文 饮品  ");
        assert_eq!(content.current_input.turn_number, 6);
        assert!(content.unselected.iter().any(|item| {
            item.source == context_selection::Omitted::Recent { first: 5, last: 5 }
                && item.reason == context_selection::Reason::IncompleteReply
        }));
        assert!(!content.over_budget);
        assert_eq!(content.budget.limit, conversation::MAX_CONTEXT_CHARS);
        let mut expected_used = content
            .profile
            .as_ref()
            .map_or(0, |profile| profile.chars().count())
            + content
                .memory
                .iter()
                .map(|block| block.chars().count())
                .sum::<usize>()
            + content
                .recent
                .iter()
                .map(|m| m.content.chars().count())
                .sum::<usize>()
            + content.current_input.content.chars().count();
        if !content.related_history.is_empty() {
            expected_used += "【相关历史】".chars().count()
                + content
                    .related_history
                    .iter()
                    .map(|entry| entry.quote.chars().count())
                    .sum::<usize>();
        }
        assert_eq!(content.budget.used, expected_used);
        assert!(
            content.budget.used + content.system.as_ref().map_or(0, |s| s.chars().count())
                <= content.budget.limit
        );

        let body: Value = serde_json::from_str(&send.request_body).unwrap();
        let messages = body["messages"].as_array().unwrap();
        let mut expected: Vec<(String, String)> =
            vec![("system".to_string(), "设定一".to_string())];
        if let Some(profile) = &content.profile {
            expected.push(("system".to_string(), profile.clone()));
        }
        if !content.memory.is_empty() {
            expected.push(("system".to_string(), content.memory.join("\n\n")));
        }
        if !content.related_history.is_empty() {
            let mut history = "【相关历史】".to_string();
            for entry in &content.related_history {
                history.push_str(&entry.quote);
            }
            expected.push(("system".to_string(), history));
        }
        for message in &content.recent {
            expected.push((message.role.as_str().to_string(), message.content.clone()));
        }
        expected.push((
            content.current_input.role.as_str().to_string(),
            content.current_input.content.clone(),
        ));
        let actual: Vec<(String, String)> = messages
            .iter()
            .map(|message| {
                (
                    message["role"].as_str().unwrap().to_string(),
                    message["content"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn context_budget_omissions_set_over_budget_for_profile_and_recent() {
        let mut profile = Harness::new(default_state(1, 1)).load();
        send_complete(&mut profile, &"u".repeat(1000), &"a".repeat(2500));
        assert_eq!(
            profile.controller.request_save_profile("p".repeat(1000)),
            ProfileSaveOutcome::Saved
        );
        assert_eq!(
            profile.controller.send_message(&"c".repeat(2000)),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let send = profile.last_send();
        let record = profile.controller.request_detail(send.request_id).unwrap();
        let content = record.content.as_ref().unwrap();
        assert_eq!(content.profile, None);
        assert!(content.profile_excluded);
        assert!(content.over_budget);
        assert!(content
            .unselected
            .contains(&crate::chat::requests::UnselectedItem {
                source: context_selection::Omitted::Profile,
                reason: context_selection::Reason::Budget,
            }));
        assert_eq!(content.recent.len(), 2);
        assert_eq!(content.budget.used, 5500);
        assert!(!send.request_body.contains(&"p".repeat(1000)));
        let list = profile.controller.request_list();
        assert_eq!(list.entries.len(), 2);
        assert!(list.entries[0].over_budget);
        assert!(!list.entries[1].over_budget);

        let mut recent = Harness::new(default_state(1, 1)).load();
        send_complete(&mut recent, &"u".repeat(2000), &"a".repeat(4001));
        assert_eq!(
            recent.controller.send_message(&"n".repeat(2000)),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let send = recent.last_send();
        let record = recent.controller.request_detail(send.request_id).unwrap();
        let content = record.content.as_ref().unwrap();
        assert!(content.recent.is_empty());
        assert!(content.over_budget);
        assert_eq!(content.budget.used, 2000);
        assert!(content
            .unselected
            .contains(&crate::chat::requests::UnselectedItem {
                source: context_selection::Omitted::Recent { first: 1, last: 1 },
                reason: context_selection::Reason::BudgetStop,
            }));
        assert_eq!(content.current_input.content, "n".repeat(2000));
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "n".repeat(2000))
            ]
        );
        assert!(recent.controller.request_list().entries[0].over_budget);
    }

    #[test]
    fn context_memory_unavailable_and_unverified_send_recent_only() {
        let unavailable = Harness::new(default_state(1, 1));
        unavailable
            .controller
            .memory_store
            .set_faults(MemoryStoreFaults {
                fail_load_read: true,
                fail_recheck_sync: true,
                ..MemoryStoreFaults::default()
            });
        let mut unavailable = unavailable.load();
        assert_eq!(
            unavailable.controller.snapshot().memory_availability,
            MemoryAvailability::Unavailable
        );
        send_complete(&mut unavailable, "hi", "hello");
        assert_eq!(
            unavailable.controller.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let send = unavailable.last_send();
        let record = unavailable
            .controller
            .request_detail(send.request_id)
            .unwrap();
        let content = record.content.as_ref().unwrap();
        assert_eq!(
            content.memory_status,
            context_selection::Status::MemoryUnavailable
        );
        assert_eq!(
            content.history_status,
            context_selection::Status::MemoryUnavailable
        );
        assert!(content.memory.is_empty());
        assert!(content.related_history.is_empty());
        assert_eq!(content.recent.len(), 2);
        assert_eq!(content.current_input.content, "next");
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("system".to_string(), "设定一".to_string()),
                ("user".to_string(), "hi".to_string()),
                ("assistant".to_string(), "hello".to_string()),
                ("user".to_string(), "next".to_string())
            ]
        );
        assert!(!content.over_budget);

        let mut unverified = Harness::new(default_state(1, 1)).load();
        send_complete(&mut unverified, "hi", "hello");
        let seeded = seed_context_memory_entry(
            &unverified,
            1,
            "乌龙茶",
            "先前的记忆",
            vec!["饮品".to_string()],
            1,
            "hi",
            "hello",
        );
        let token = unverified.controller.memory_scope_token();
        assert!(matches!(
            unverified.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Ready,
                memory_revision: 1,
                ..
            }
        ));
        let token = unverified.controller.memory_scope_token();
        let entry_id = seeded.entries[0].id.clone();
        unverified.set_memory_faults(MemoryStoreFaults {
            fail_role_dir_sync: true,
            fail_recheck_sync: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(
            unverified.controller.request_memory_correct(
                token,
                entry_id,
                UserCorrectionAction::Mistaken,
                None,
                None
            ),
            MemoryWriteOutcome::PendingVerification
        );
        assert_eq!(
            unverified.controller.snapshot().memory_availability,
            MemoryAvailability::Unverified
        );
        assert_eq!(
            unverified.controller.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let send = unverified.last_send();
        let content = unverified
            .controller
            .request_detail(send.request_id)
            .unwrap()
            .content
            .clone()
            .unwrap();
        assert_eq!(
            content.memory_status,
            context_selection::Status::MemoryUnavailable
        );
        assert_eq!(
            content.history_status,
            context_selection::Status::MemoryUnavailable
        );
        assert!(content.memory.is_empty());
        assert!(content.related_history.is_empty());
        assert_eq!(content.recent.len(), 2);
        assert!(!send.request_body.contains("先前的记忆"));
        assert!(!content.over_budget);
    }

    #[test]
    fn retry_reselects_memory_and_keeps_old_record_unchanged() {
        let mut harness = Harness::new(default_state(1, 1)).load();
        send_complete(&mut harness, "hi", "hello");
        let seeded = seed_context_memory_entry(
            &harness,
            1,
            "乌龙茶",
            "先前的记忆",
            vec!["饮品".to_string()],
            1,
            "hi",
            "hello",
        );
        let token = harness.controller.memory_scope_token();
        assert!(matches!(
            harness.controller.request_memory_recheck(token),
            MemoryRecheckOutcome::Rechecked {
                memory_availability: MemoryAvailability::Ready,
                memory_revision: 1,
                ..
            }
        ));
        assert_eq!(
            harness.controller.send_message("饮品"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let old_send = harness.last_send();
        let old_record = harness
            .controller
            .request_detail(old_send.request_id)
            .unwrap();
        let old_memory = old_record.content.as_ref().unwrap().memory.clone();
        assert!(!old_memory.is_empty());
        assert!(old_memory.join("\n").contains("先前的记忆"));
        assert!(old_send.request_body.contains("先前的记忆"));
        let token = harness.controller.memory_scope_token();
        assert_eq!(
            harness.controller.request_memory_correct(
                token,
                seeded.entries[0].id.clone(),
                UserCorrectionAction::Changed,
                Some("现在喜欢喝绿茶饮品".to_string()),
                Some("2026-12-31".to_string())
            ),
            MemoryWriteOutcome::Updated { memory_revision: 2 }
        );
        let during = harness
            .controller
            .request_detail(old_send.request_id)
            .unwrap();
        assert_eq!(during.content.as_ref().unwrap().memory, old_memory);
        assert_eq!(during.body.as_deref(), Some(old_send.request_body.as_str()));
        assert!(harness.controller.snapshot().is_pending());
        harness
            .controller
            .on_request_result(RequestId::new(old_send.request_id), &error_result("auth"));
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 3 }
        );
        let new_send = harness.last_send();
        let new_record = harness
            .controller
            .request_detail(new_send.request_id)
            .unwrap();
        let new_content = new_record.content.as_ref().unwrap();
        assert_ne!(new_content.memory, old_memory);
        assert!(new_content.memory.join("\n").contains("现在喜欢喝绿茶饮品"));
        assert!(!old_memory.join("\n").contains("现在喜欢喝绿茶饮品"));
        assert!(new_send.request_body.contains("现在喜欢喝绿茶饮品"));
        assert!(!old_send.request_body.contains("现在喜欢喝绿茶饮品"));
        let old_again = harness
            .controller
            .request_detail(old_send.request_id)
            .unwrap();
        assert_eq!(old_again.content.as_ref().unwrap().memory, old_memory);
        assert_eq!(
            old_again.body.as_deref(),
            Some(old_send.request_body.as_str())
        );
        assert_eq!(new_send.attempt_id, 3);
        assert_eq!(harness.controller.snapshot().messages().len(), 3);
    }
}
