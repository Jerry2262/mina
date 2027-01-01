//! 角色记忆页（#31）的纯状态决定与文案辅助：不依赖界面、平台或异步运行时。
//! 真实组件 `ui::memory::MemoryPage` 与主机单测共用这些判定；
//! 记忆读写、整理请求、提案与权威校验在控制器、记忆模块与原生层。
//! 记忆正文、提案与请求体只用于页面显示，不写入日志或诊断。

use super::controller::{
    MemoryScopeToken, TransferConfirmRejection, TransferOriginView, TransferPreviewRejection,
};
use super::memory::MemoryState;
use super::memory::{
    derive_correction_title, past_time, validate_user_correction, MemoryError,
    UserCorrectionAction, MAX_MEMORY_TIME_CHARS,
};
use super::memory_organize::{turns_label, OrganizeComposition};
use super::requests::ServiceCategory;

/// 纠正与提案保存成功后的 live 播报。
pub const MEMORY_UPDATED_ANNOUNCEMENT: &str = "记忆已更新";
/// 纠正失败固定文案（保留输入、旧记忆不变）。
pub const CORRECTION_FAILED_TEXT: &str = "未能保存更正，记忆没有改变。请重试。";
pub const CORRECTION_TOO_LONG_TEXT: &str = "更正内容最多 300 字，请缩短后重试";
pub const CORRECTION_END_TIME_INVALID_TEXT: &str = "结束时间无效，请检查后重试";
pub const MEMORY_STALE_TEXT: &str = "记忆已变化，请重新读取";
pub const PENDING_VERIFICATION_TEXT: &str = "暂时无法确认记忆是否已保存";
/// 提案页保存失败固定文案（保留旧记忆与提案）。
pub const PROPOSAL_SAVE_FAILED_TEXT: &str = "保存失败，请稍后重试";
pub const PROPOSAL_NOTHING_SELECTED_TEXT: &str = "请至少选择一项";
pub const PROPOSAL_MISSING_TEXT: &str = "整理结果已失效，请重新整理";
pub const DISCARD_FAILED_TEXT: &str = "暂时无法放弃，请稍后重试";
pub const DETAIL_UNAVAILABLE_TEXT: &str = "无法读取明细，请稍后重试";
pub const MEMORY_UNAVAILABLE_TEXT: &str = "无法读取记忆，请稍后重试";
/// 整理按钮与确认页的固定文案。
pub const ORGANIZE_NOTE_TEXT: &str = "整理会先展示要发送的内容，结果保存前由你确认";
pub const ORGANIZE_NO_TURNS_TEXT: &str = "没有新的对话可以整理";
pub const ORGANIZE_NOT_CONFIGURED_TEXT: &str = "请先在「更多 → 设置」连接模型服务";
pub const ORGANIZE_WAITING_TEXT: &str = "等待回复结束后可整理";
pub const ORGANIZE_PROPOSAL_PENDING_TEXT: &str = "请先保存或放弃待确认的整理结果";
pub const ORGANIZE_ORGANIZING_TEXT: &str = "正在整理记忆，结束后可再整理";
pub const ORGANIZE_UNAVAILABLE_TEXT: &str = "无法读取记忆，暂时不能整理";
pub const ORGANIZE_TOO_LARGE_TEXT: &str = "记忆摘要过长，无法一次整理；请先精简记忆";
pub const ORGANIZE_BUSY_TEXT: &str = "暂时无法整理，请稍后重试";
pub const ORGANIZE_CLEARING_TEXT: &str = "正在清除本机历史…";
pub const ORGANIZE_FAILED_PREFIX: &str = "整理失败，记忆没有改变：";
pub const ORGANIZE_FAILED_DEFAULT_REASON: &str = "请稍后重试";
pub const ORGANIZE_FAILED_INTERNAL_TEXT: &str = "整理失败，记忆没有改变：请稍后重试";
pub const ORGANIZE_PROGRESS_EXPLANATION: &str =
    "这次请求不属于聊天记录，发送后可在「最近请求」的「记忆整理」中核对实际发送内容；结束后只生成提案";
/// 空提案提示与提案页说明。
pub const PROPOSAL_EMPTY_NOTICE_TEXT: &str = "本次没有整理出新的记忆，对话仍算未整理";
pub const PROPOSAL_NOTE_TEXT: &str =
    "保存不触发模型请求；保存后从下一次相关请求开始生效；放弃后这些对话仍算未整理";
/// 页内步骤与返回层级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageStep {
    Main,
    Correct,
    Confirm,
    Progress,
    Proposal,
    TransferSelect,
    TransferTarget,
    TransferPreview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackDecision {
    Ignore,
    ReturnTo(PageStep),
    Close,
}

/// 页内焦点目标：关闭纠正表单/整理确认或保存成功后回到原来的触发位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusTarget {
    OrganizeButton,
    RetryButton,
    EntryAction(String),
    CorrectedSection,
    TransferEntry,
    TransferCorrectedSection,
}

/// 纠正保存成功后的焦点：现在变了仍留在原条目（可再纠正/查看），
/// 记错了或不再记住的旧条目进入「已纠正」区。
pub fn focus_after_correction_saved(kind: CorrectionKind, entry_id: &str) -> FocusTarget {
    focus_after_correction_saved_scoped(kind, entry_id, false)
}

/// 纠正保存成功后的焦点（含转交副本）：转交副本的记错/不再记住进入转交区已纠正。
pub fn focus_after_correction_saved_scoped(
    kind: CorrectionKind,
    entry_id: &str,
    is_transfer: bool,
) -> FocusTarget {
    match kind {
        CorrectionKind::Changed => FocusTarget::EntryAction(entry_id.to_string()),
        CorrectionKind::Mistaken | CorrectionKind::Remove => {
            if is_transfer {
                FocusTarget::TransferCorrectedSection
            } else {
                FocusTarget::CorrectedSection
            }
        }
    }
}

/// 取消/返回纠正表单时回到原条目的「纠正」按钮。
pub fn focus_after_correction_closed(entry_id: &str) -> FocusTarget {
    FocusTarget::EntryAction(entry_id.to_string())
}

/// 取消/返回整理确认时回到打开确认的按钮（整理记忆，或失败提示里的重试）。
pub fn focus_after_confirm_closed(trigger: Option<FocusTarget>) -> FocusTarget {
    trigger.unwrap_or(FocusTarget::OrganizeButton)
}

/// 转交入口与三步流程的固定文案/判定（#33）。
pub const TRANSFER_ENTRY_TEXT: &str = "交给其他角色…";
pub const TRANSFER_NO_MORE_TEXT: &str = "还没有可交出的记忆";
pub const TRANSFER_UNVERIFIED_NOTICE: &str = "来源不可确认；目标不会把它当作事实";
pub const TRANSFER_ORIGIN_INVALID_NOTICE: &str = "来源链或归属无法确认；目标不会把它当作事实";
/// 无法判断方向/名称的通用转交未写入文案（不承诺源未变，也不提供旧预览重试）。
pub const TRANSFER_NOT_SAVED_GENERIC_TEXT: &str = "转交没有写入，目标没有保留；请重新查看记忆。";
/// 原生 pending 与转交 pending 并存时，原生结果未保存的独立提示。
pub const MEMORY_CHANGE_NOT_SAVED_TEXT: &str = "本角色记忆的更改未能保存，请重新检查。";
/// 令牌/修订号变化时旧转交流程作废的提示。
pub const TRANSFER_STALE_FLOW_TEXT: &str = "记忆已变化，旧预览已作废，请重新开始";
pub const TRANSFER_SELECT_NOTE_TEXT: &str =
    "只复制所选条目；其他记忆与聊天不带过去。只列可以转交的当前/过去条目（原生与转交副本）；已纠正/已移除不进入列表。";
pub const TRANSFER_TARGET_NOTE_TEXT: &str =
    "单选一个其他角色；当前转交链上的角色与待核实目标不会出现在列表中。";

/// 转交入口 gate：记忆 Ready、有可迁移条目，且无整理/请求/清除/核实/保存冲突。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferEntryGateInput {
    pub memory_ready: bool,
    pub transferable_count: usize,
    pub organizing: bool,
    pub request_in_flight: bool,
    pub clear_locked: bool,
    pub saving: bool,
    pub needs_recheck: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferEntryGate {
    pub enabled: bool,
    pub reason: Option<&'static str>,
}

pub fn transfer_entry_gate(input: TransferEntryGateInput) -> TransferEntryGate {
    let reason = if !input.memory_ready {
        Some("记忆不可用或未核实，暂时不能转交")
    } else if input.clear_locked {
        Some(ORGANIZE_CLEARING_TEXT)
    } else if input.organizing {
        Some("正在整理记忆，结束后可再转交")
    } else if input.request_in_flight {
        Some("等待回复结束后可转交")
    } else if input.needs_recheck {
        Some(PENDING_VERIFICATION_TEXT)
    } else if input.saving {
        Some("正在保存，请稍后")
    } else if input.transferable_count == 0 {
        Some(TRANSFER_NO_MORE_TEXT)
    } else {
        None
    };
    TransferEntryGate {
        enabled: reason.is_none(),
        reason,
    }
}

/// 流程令牌与当前令牌不一致且不是「结果不明」时，旧流程（已选/目标/预览/响应）必须作废。
pub fn should_drop_transfer_flow(
    flow_token: Option<MemoryScopeToken>,
    current_token: MemoryScopeToken,
    result_pending: bool,
) -> bool {
    !result_pending && flow_token.is_some_and(|token| token != current_token)
}

/// 转交流程取消/返回/退出或离页/epoch 变化时的预览缓存清理计划。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDiscardPlan {
    Nothing,
    All,
    Target {
        target_role_id: u64,
        preview_id: Option<u64>,
    },
}

/// 取消/退出/返回改选：当前步骤为转交流程时按已知目标与预览 id 清理；无目标时清全部。
pub fn transfer_discard_plan(
    step: PageStep,
    target_role_id: Option<u64>,
    preview_id: Option<u64>,
) -> TransferDiscardPlan {
    match step {
        PageStep::TransferSelect | PageStep::TransferTarget | PageStep::TransferPreview => {
            match target_role_id {
                Some(target_role_id) => TransferDiscardPlan::Target {
                    target_role_id,
                    preview_id,
                },
                None => TransferDiscardPlan::All,
            }
        }
        _ => TransferDiscardPlan::Nothing,
    }
}

/// 离页/重建/角色或 epoch 切换/清除：清当前角色全部预览（pending 记录不受影响）。
pub fn transfer_leave_discard_plan() -> TransferDiscardPlan {
    TransferDiscardPlan::All
}

/// 迟到预览响应：epoch 已变时一律按该响应自己的 (target, preview_id) 清理。
/// 控制器按 preview_id 精确匹配：P1 已被同目标 P2 替换时清理为 no-op，不会误删 P2。
pub fn transfer_late_preview_discard(
    response_epoch: u64,
    current_epoch: u64,
    target_role_id: u64,
    preview_id: u64,
) -> Option<(u64, u64)> {
    if response_is_current(response_epoch, current_epoch) {
        return None;
    }
    Some((target_role_id, preview_id))
}

/// 转交候选条目的勾选集合（按 entry id，保持选择顺序）。
pub fn transfer_all_entry_ids(ids: &[String]) -> Vec<String> {
    ids.to_vec()
}

pub fn transfer_toggle_entry(selected: &[String], id: &str) -> Vec<String> {
    let mut next = selected.to_vec();
    if let Some(position) = next.iter().position(|item| item == id) {
        next.remove(position);
    } else {
        next.push(id.to_string());
    }
    next
}

pub fn transfer_all_selected(selected: &[String], total: usize) -> bool {
    total > 0 && selected.len() == total
}

pub fn transfer_clear_selection() -> Vec<String> {
    Vec::new()
}

pub fn transfer_selection_label(count: usize) -> String {
    format!("已选 {count} 条")
}

pub fn transfer_next_enabled(selected: &[String], loading: bool) -> bool {
    !selected.is_empty() && !loading
}

/// 目标服务类别文案；None 表示尚未配置。
pub fn service_category_label(category: Option<ServiceCategory>) -> &'static str {
    match category {
        Some(ServiceCategory::Official) => "官方服务",
        Some(ServiceCategory::Custom) => "自定义服务",
        None => "尚未配置",
    }
}

/// 目标选择空态：完全没有其他角色，或其他角色都在链上/被锁定。
pub fn transfer_targets_empty_text(other_role_count: usize) -> &'static str {
    if other_role_count == 0 {
        "还没有其他角色。先在角色列表新建角色，再回来交给它。"
    } else {
        "没有可用的转交目标"
    }
}

/// 确认页 §5.2 必须说明的全部内容（按设计顺序）。
pub fn transfer_confirm_notes(
    source: &str,
    target: &str,
    count: usize,
    target_service: Option<ServiceCategory>,
) -> Vec<String> {
    let mut notes = vec![
        format!("只复制上面选中的 {count} 条记忆；{source}的其他记忆、聊天和索引不会带过去。"),
        format!("{source}的记忆不变；{target}得到独立副本，之后两边修改或更正不会同步。"),
        format!(
            "清除{source}不会删除{target}已收到的副本；清除{target}会删除它收到的副本；清除全部角色会全部删除；源之后更正或删除不会反向改写或删除副本。"
        ),
        "转交副本满足条件可继续交给第三个角色；每次需重新确认，不自动传播；清除中间角色不删除下游已持有副本。".to_string(),
        "不会写入共享档案，也不会改变角色设定。".to_string(),
        format!(
            "确认只授权创建这一批副本，不建立持续共享，也不让{target}访问{source}的聊天或索引。"
        ),
    ];
    match target_service {
        Some(category) => notes.push(format!(
            "{target}之后对话时，可能把这些内容发送给它配置的模型服务（当前：{}）；已发送给模型服务的内容无法撤回，清除本机副本只影响本机。",
            service_category_label(Some(category))
        )),
        None => notes.push(format!(
            "{target}尚未配置模型服务；配置并开始对话后，这些内容可能随请求发送；已发送给模型服务的内容无法撤回。"
        )),
    }
    notes
}

pub fn transfer_unverified_notice() -> &'static str {
    TRANSFER_UNVERIFIED_NOTICE
}

/// 转交副本的来源提示：链/归属无法确认与原始来源未确认分开表达，两者可同时出现。
pub fn transfer_source_notices(source_verified: bool, origin_valid: bool) -> Vec<&'static str> {
    let mut notices = Vec::new();
    if !origin_valid {
        notices.push(TRANSFER_ORIGIN_INVALID_NOTICE);
    }
    if !source_verified {
        notices.push(TRANSFER_UNVERIFIED_NOTICE);
    }
    notices
}

/// 重复/不同链提示（保留已有副本不覆盖、不重复复制）。
pub fn transfer_duplicate_text(target: &str, different_route: bool) -> String {
    if different_route {
        format!("{target}已有相同内容与原始归属的副本（来源链不同），保留已有副本，不重复复制")
    } else {
        format!("{target}已有相同内容与原始归属的副本，保留已有副本，不重复复制")
    }
}

pub fn transfer_all_duplicates_text(target: &str) -> String {
    format!("所选记忆在{target}处都已存在，无需重复转交")
}

pub fn transfer_confirm_enabled(all_duplicates: bool, writing: bool) -> bool {
    !all_duplicates && !writing
}

pub fn transfer_confirm_label(target: &str) -> String {
    format!("确认交给{target}")
}

pub fn transfer_writing_text(target: &str) -> String {
    format!("正在交给{target}…")
}

pub fn transfer_success_text(target: &str, count: usize) -> String {
    format!("已交给{target} {count} 条记忆")
}

pub fn transfer_not_saved_text(source: &str, target: &str) -> String {
    format!("未写入：{source}和{target}都没有改变，可重试。")
}

/// 旧预览/旧缓存已不可重试时的确定未写入文案：不承诺源未改变，也不提供旧预览重试。
pub fn transfer_not_saved_restart_text(target: &str) -> String {
    format!("未写入：{target}没有保留这批记忆；当前无法重试旧预览，请重新开始。")
}

pub fn transfer_pending_text(target: &str) -> String {
    format!("暂时无法确认是否已交给{target}")
}

pub fn transfer_not_sync_text(source: &str) -> String {
    format!("{source}之后的修改不会同步到这份副本；需要时可在这里更正或移除。")
}

pub fn transfer_state_label(state: MemoryState) -> &'static str {
    match state {
        MemoryState::Current => "当前",
        MemoryState::Past => "过去（已变化）",
        MemoryState::Retracted => "已纠正",
        MemoryState::Removed => "已移除",
    }
}

pub fn transfer_source_verified_text(verified: bool) -> &'static str {
    if verified {
        "来源可确认：是"
    } else {
        "来源可确认：否"
    }
}

/// 目标页副本的“来源可确认”有效值：链/归属无效时为否，避免同时显示“可确认”和“无法确认”。
pub fn transfer_copy_verified_text(source_verified: bool, origin_valid: bool) -> &'static str {
    if origin_valid {
        transfer_source_verified_text(source_verified)
    } else {
        "来源可确认：否（来源链或归属无法确认）"
    }
}

pub fn transfer_pending_out_text(target: &str, count: usize) -> String {
    format!("交给{target}的转交结果尚未确认（{count} 条）")
}

pub fn transfer_pending_in_text(source: &str, count: usize) -> String {
    format!("{source}交给你的转交结果尚未确认（{count} 条）")
}

pub fn transfer_pending_correction_text() -> &'static str {
    "更正结果尚未确认"
}

/// 流程结束后的焦点：入口可用时回「交给其他角色…」，不可用时回标题（None）。
pub fn transfer_exit_focus(entry_available: bool) -> Option<FocusTarget> {
    entry_available.then_some(FocusTarget::TransferEntry)
}

/// 转交读取/列表/预览的公共错误分类与固定文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferLoadError {
    Stale,
    ClearInProgress,
    Busy,
    Unavailable,
    Unverified,
    InvalidSelection,
}

pub fn transfer_load_error_text(error: TransferLoadError) -> &'static str {
    match error {
        TransferLoadError::Stale => MEMORY_STALE_TEXT,
        TransferLoadError::ClearInProgress => ORGANIZE_CLEARING_TEXT,
        TransferLoadError::Busy => "当前有其他操作进行中，请稍后重试",
        TransferLoadError::Unavailable => "无法读取记忆，暂时不能转交",
        TransferLoadError::Unverified => PENDING_VERIFICATION_TEXT,
        TransferLoadError::InvalidSelection => "所选条目已不可转交，请重新选择",
    }
}

pub fn transfer_preview_rejection_text(rejection: TransferPreviewRejection) -> &'static str {
    match rejection {
        TransferPreviewRejection::InvalidSelection => "所选条目已不可转交，请重新选择",
        TransferPreviewRejection::TargetInvalid => "目标角色不可用或已在来源链上，请重新选择目标",
        TransferPreviewRejection::Storage => "无法生成预览，请稍后重试",
    }
}

/// 确认被拒绝后的页面去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferRejectionAction {
    Stay,
    BackToSelect,
    BackToTarget,
    Repreview,
    ExitToMain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRejectionEffect {
    pub text: String,
    pub action: TransferRejectionAction,
}

pub fn transfer_rejection_effect(
    rejection: TransferConfirmRejection,
    source: &str,
    target: &str,
) -> TransferRejectionEffect {
    let (text, action) = match rejection {
        TransferConfirmRejection::Stale => (
            MEMORY_STALE_TEXT.to_string(),
            TransferRejectionAction::ExitToMain,
        ),
        TransferConfirmRejection::ClearInProgress => (
            ORGANIZE_CLEARING_TEXT.to_string(),
            TransferRejectionAction::ExitToMain,
        ),
        TransferConfirmRejection::Busy => (
            "当前有其他操作进行中，请稍后重试".to_string(),
            TransferRejectionAction::Stay,
        ),
        TransferConfirmRejection::Unavailable => (
            "无法读取记忆，暂时不能转交".to_string(),
            TransferRejectionAction::ExitToMain,
        ),
        TransferConfirmRejection::Unverified => (
            PENDING_VERIFICATION_TEXT.to_string(),
            TransferRejectionAction::ExitToMain,
        ),
        TransferConfirmRejection::NotPreviewed => (
            "预览已失效，请重新预览".to_string(),
            TransferRejectionAction::Repreview,
        ),
        TransferConfirmRejection::SourceChanged => (
            "记忆已变化，请重新核对所选条目".to_string(),
            TransferRejectionAction::BackToSelect,
        ),
        TransferConfirmRejection::TargetChanged => (
            "目标角色或服务已变化，请重新选择目标".to_string(),
            TransferRejectionAction::BackToTarget,
        ),
        TransferConfirmRejection::TargetLocked => (
            format!("{target}的转交区正在核实，暂时不能交给它；请重新选择目标"),
            TransferRejectionAction::BackToTarget,
        ),
        TransferConfirmRejection::DuplicatesChanged => (
            format!("{target}处的副本已变化，请重新预览"),
            TransferRejectionAction::Repreview,
        ),
        TransferConfirmRejection::NothingToTransfer => (
            transfer_all_duplicates_text(target),
            TransferRejectionAction::Repreview,
        ),
        TransferConfirmRejection::InvalidSelection => (
            "所选条目已不可转交，请重新选择".to_string(),
            TransferRejectionAction::BackToSelect,
        ),
        TransferConfirmRejection::Storage => (
            transfer_not_saved_text(source, target),
            TransferRejectionAction::Stay,
        ),
    };
    TransferRejectionEffect { text, action }
}

/// 转交待核实重查结果（组件把控制器 outcome 映射到此）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferRecheckResult {
    Saved { target: String, count: usize },
    NotSaved { target: String, retryable: bool },
    StillPending { target: String, count: usize },
    Stale,
    ClearInProgress,
    Busy,
    NothingPending,
}

/// 重查所处方向：源流程（含源待核实）、目标收到转交、目标侧转交副本更正。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferRecheckSide {
    Source,
    TargetAppend,
    TargetCorrection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferRecheckAction {
    Resolved,
    Retry,
    StillPending,
    Reload,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRecheckEffect {
    pub announcement: Option<String>,
    pub text: Option<String>,
    pub action: TransferRecheckAction,
}

pub fn transfer_recheck_effect(
    result: TransferRecheckResult,
    source: &str,
) -> TransferRecheckEffect {
    match result {
        TransferRecheckResult::Saved { target, count } => TransferRecheckEffect {
            announcement: Some(transfer_success_text(&target, count)),
            text: None,
            action: TransferRecheckAction::Resolved,
        },
        TransferRecheckResult::NotSaved {
            target,
            retryable: true,
        } => TransferRecheckEffect {
            announcement: None,
            text: Some(transfer_not_saved_text(source, &target)),
            action: TransferRecheckAction::Retry,
        },
        TransferRecheckResult::NotSaved {
            target,
            retryable: false,
        } => TransferRecheckEffect {
            announcement: None,
            text: Some(transfer_not_saved_restart_text(&target)),
            action: TransferRecheckAction::Reload,
        },
        TransferRecheckResult::StillPending { target, .. } => TransferRecheckEffect {
            announcement: None,
            text: Some(transfer_pending_text(&target)),
            action: TransferRecheckAction::StillPending,
        },
        TransferRecheckResult::Stale => TransferRecheckEffect {
            announcement: None,
            text: Some(MEMORY_STALE_TEXT.to_string()),
            action: TransferRecheckAction::Reload,
        },
        TransferRecheckResult::ClearInProgress => TransferRecheckEffect {
            announcement: None,
            text: Some(ORGANIZE_CLEARING_TEXT.to_string()),
            action: TransferRecheckAction::Reload,
        },
        TransferRecheckResult::Busy => TransferRecheckEffect {
            announcement: None,
            text: Some("当前无法重新检查，请稍后重试".to_string()),
            action: TransferRecheckAction::StillPending,
        },
        TransferRecheckResult::NothingPending => TransferRecheckEffect {
            announcement: None,
            text: Some("没有待核实的转交，结果未写入或已处理；请重新读取记忆".to_string()),
            action: TransferRecheckAction::Reload,
        },
    }
}

/// 待核实 banner 的重查结果文案：按方向区分，目标侧不得显示「已交给目标」，
/// NotSaved 仅在源流程且 retryable=true 时才提示可重试旧流程。
pub fn transfer_banner_recheck_effect(
    result: TransferRecheckResult,
    side: TransferRecheckSide,
    source: &str,
) -> TransferRecheckEffect {
    match result {
        TransferRecheckResult::Saved { target, count } => {
            let announcement = match side {
                TransferRecheckSide::Source => transfer_success_text(&target, count),
                TransferRecheckSide::TargetAppend => transfer_pending_in_saved_text(source, count),
                TransferRecheckSide::TargetCorrection => MEMORY_UPDATED_ANNOUNCEMENT.to_string(),
            };
            TransferRecheckEffect {
                announcement: Some(announcement),
                text: None,
                action: TransferRecheckAction::Resolved,
            }
        }
        TransferRecheckResult::NotSaved { target, retryable } => {
            let (text, action) = match side {
                TransferRecheckSide::Source => {
                    if retryable {
                        (
                            transfer_not_saved_text(source, &target),
                            TransferRecheckAction::Retry,
                        )
                    } else {
                        (
                            transfer_not_saved_restart_text(&target),
                            TransferRecheckAction::Reload,
                        )
                    }
                }
                TransferRecheckSide::TargetAppend => (
                    transfer_pending_in_not_saved_text(source, retryable),
                    if retryable {
                        TransferRecheckAction::Retry
                    } else {
                        TransferRecheckAction::Reload
                    },
                ),
                TransferRecheckSide::TargetCorrection => (
                    CORRECTION_FAILED_TEXT.to_string(),
                    TransferRecheckAction::Retry,
                ),
            };
            TransferRecheckEffect {
                announcement: None,
                text: Some(text),
                action,
            }
        }
        TransferRecheckResult::StillPending { target, count } => {
            let text = match side {
                TransferRecheckSide::Source => transfer_pending_out_text(&target, count),
                TransferRecheckSide::TargetAppend => transfer_pending_in_text(source, count),
                TransferRecheckSide::TargetCorrection => {
                    transfer_pending_correction_text().to_string()
                }
            };
            TransferRecheckEffect {
                announcement: None,
                text: Some(text),
                action: TransferRecheckAction::StillPending,
            }
        }
        TransferRecheckResult::Stale => TransferRecheckEffect {
            announcement: None,
            text: Some(MEMORY_STALE_TEXT.to_string()),
            action: TransferRecheckAction::Reload,
        },
        TransferRecheckResult::ClearInProgress => TransferRecheckEffect {
            announcement: None,
            text: Some(ORGANIZE_CLEARING_TEXT.to_string()),
            action: TransferRecheckAction::Reload,
        },
        TransferRecheckResult::Busy => TransferRecheckEffect {
            announcement: None,
            text: Some("当前无法重新检查，请稍后重试".to_string()),
            action: TransferRecheckAction::StillPending,
        },
        TransferRecheckResult::NothingPending => TransferRecheckEffect {
            announcement: None,
            text: Some(
                if side == TransferRecheckSide::TargetCorrection {
                    "没有待核实的更正，结果未保存或已处理；请重新读取记忆"
                } else {
                    "没有待核实的转交，结果未写入或已处理；请重新读取记忆"
                }
                .to_string(),
            ),
            action: TransferRecheckAction::Reload,
        },
    }
}

/// 原生 pending 与转入 pending 同时重查时，分别保留两类播报/错误并去重合并展示。
pub fn combine_recheck_messages(
    announcements: &[String],
    errors: &[String],
) -> (Option<String>, Option<String>) {
    let mut unique_announcements: Vec<String> = Vec::new();
    for item in announcements {
        if !unique_announcements.contains(item) {
            unique_announcements.push(item.clone());
        }
    }
    let mut unique_errors: Vec<String> = Vec::new();
    for item in errors {
        if !unique_errors.contains(item) {
            unique_errors.push(item.clone());
        }
    }
    (
        if unique_announcements.is_empty() {
            None
        } else {
            Some(unique_announcements.join("；"))
        },
        if unique_errors.is_empty() {
            None
        } else {
            Some(unique_errors.join("；"))
        },
    )
}

/// 目标角色已收到待核实转交时的重查播报文案（目标侧不能误报为「已交给」自己）。
pub fn transfer_pending_in_saved_text(source: &str, count: usize) -> String {
    format!("已收到来自{source}的 {count} 条记忆")
}

pub fn transfer_pending_in_not_saved_text(source: &str, retryable: bool) -> String {
    if retryable {
        format!("来自{source}的转交没有写入，尚未收到；可回到{source}重新转交。")
    } else {
        format!("来自{source}的转交没有写入，尚未收到；当前无法重试旧预览，请返回记忆页。")
    }
}

/// 待核实副本/条目在目标页的来源链说明：原始来源、直接来源、原始形成时间、转交时间与逐跳链。
pub fn transfer_origin_lines(origin: &TransferOriginView) -> Vec<String> {
    let mut lines = vec![
        format!(
            "原始来源：{}（来源可确认：{}）",
            origin.original_role_name,
            if origin.original_source_verified {
                "是"
            } else {
                "否"
            }
        ),
        format!("直接来源：{}", origin.transferred_from_name),
        format!("原始形成时间：{}", origin.original_recorded_at),
        format!("转交时间：{}", origin.transferred_at),
    ];
    for hop in &origin.chain {
        lines.push(format!(
            "{} → {} · {} · {}",
            hop.from_role_name, hop.to_role_name, hop.transferred_at, hop.attribution
        ));
    }
    if origin.chain.is_empty() && !origin.readable.is_empty() {
        lines.push(format!("转交链：{}", origin.readable));
    }
    lines
}

/// 记忆主页的重挂载键：修订号（或角色/时间线/清除代次）变化时必须重建节点，
/// 让保存成功后等待恢复焦点的条目/已纠正区重新触发挂载认领；同修订号不重挂载。
pub fn view_remount_key(
    role_id: u64,
    timeline_generation: u64,
    clear_generation: u64,
    memory_revision: u64,
) -> String {
    format!("{role_id}-{timeline_generation}-{clear_generation}-{memory_revision}")
}

/// 当前角色视角下的整理状态：只有发起角色显示进度；其他角色只读并显示谁在整理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrganizingView {
    None,
    CurrentRole,
    OtherRole,
}

impl OrganizingView {
    pub fn is_organizing(self) -> bool {
        self != OrganizingView::None
    }

    pub fn is_current_role(self) -> bool {
        self == OrganizingView::CurrentRole
    }
}

/// 以快照的整理发起角色与当前选中角色判定页面视角；
/// 不能把 `MemoryView.organizing`（全局是否有整理）当作「当前角色在整理」。
pub fn organizing_view(organizing_role_id: Option<u64>, selected_role_id: u64) -> OrganizingView {
    match organizing_role_id {
        None => OrganizingView::None,
        Some(role_id) if role_id == selected_role_id => OrganizingView::CurrentRole,
        Some(_) => OrganizingView::OtherRole,
    }
}

/// 提案待确认横幅：发起角色整理中不显示；其他角色整理中或无整理时按角色自身提案显示。
pub fn proposal_banner_visible(proposal_pending: bool, organizing: OrganizingView) -> bool {
    proposal_pending && organizing != OrganizingView::CurrentRole
}

/// 当前 UTC 时间（ISO 8601 `YYYY-MM-DDTHH:MM:SSZ`），用于纠正「现在变了」的默认结束时刻。
pub fn current_utc_timestamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format_utc_timestamp(seconds)
}

/// Unix 秒格式化为 UTC ISO 8601；与控制器 `MemoryView.now` 的固定格式一致。
pub fn format_utc_timestamp(unix_seconds: u64) -> String {
    let days = (unix_seconds / 86_400) as i64;
    let second_of_day = unix_seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second_of_day / 3_600,
        (second_of_day % 3_600) / 60,
        second_of_day % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = (z - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    let year = year + i64::from(month <= 2);
    (year, month, day)
}

/// 保存中或「发送并整理」请求在途时忽略返回；其余按步骤回记忆页或回对话。
/// 整理已受理（organizing）时允许返回：主页与进度页直接回对话，纠正面板/确认/提案
/// 先回记忆页（提案保留在进程内）。
pub fn back_decision(
    step: PageStep,
    saving: bool,
    starting: bool,
    organizing: bool,
) -> BackDecision {
    if saving || starting {
        BackDecision::Ignore
    } else {
        match step {
            PageStep::Main => BackDecision::Close,
            PageStep::Progress if organizing => BackDecision::Close,
            PageStep::Progress | PageStep::Correct | PageStep::Confirm | PageStep::Proposal => {
                BackDecision::ReturnTo(PageStep::Main)
            }
            // 转交流程按层级返回；取消按钮直接退出流程。
            PageStep::TransferSelect => BackDecision::ReturnTo(PageStep::Main),
            PageStep::TransferTarget => BackDecision::ReturnTo(PageStep::TransferSelect),
            PageStep::TransferPreview => BackDecision::ReturnTo(PageStep::TransferTarget),
        }
    }
}

/// 系统返回/顶栏返回：结果不明（仅重新检查）的预览页允许返回源记忆页；
/// 写入中仍忽略返回。其他步骤沿用既有层级。
pub fn back_decision_for(
    step: PageStep,
    saving: bool,
    starting: bool,
    organizing: bool,
    transfer_result_pending: bool,
) -> BackDecision {
    if step == PageStep::TransferPreview && transfer_result_pending {
        if saving || starting {
            BackDecision::Ignore
        } else {
            BackDecision::ReturnTo(PageStep::Main)
        }
    } else {
        back_decision(step, saving, starting, organizing)
    }
}

/// 记忆页展示状态：加载中/空/就绪/不可用/未核实。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewState {
    Loading,
    Empty,
    Ready,
    Unavailable,
    Unverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Ready,
    Unavailable,
    Unverified,
}

pub fn view_state(availability: Availability, has_entries: bool) -> ViewState {
    match availability {
        Availability::Unavailable => ViewState::Unavailable,
        Availability::Unverified => ViewState::Unverified,
        Availability::Ready if has_entries => ViewState::Ready,
        Availability::Ready => ViewState::Empty,
    }
}

/// 记忆不可用或未核实时必须立即丢弃旧视图正文；只在 Ready 时保留/展示内容。
pub fn should_clear_stale_view(availability: Availability) -> bool {
    availability != Availability::Ready
}

/// 结果不明（待重新检查）、记忆不可用/未核实、整理进行中或正在保存时，
/// 禁止再次提交纠正/提案/整理；输入与提案保留，等待重新检查。
pub fn submission_locked(
    needs_recheck: bool,
    memory_ready: bool,
    saving: bool,
    organizing: bool,
) -> bool {
    saving || organizing || needs_recheck || !memory_ready
}

/// 纠正表单的三项选择与文案（顺序固定：之前记错了、现在变了、不再记住）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionKind {
    Mistaken,
    Changed,
    Remove,
}

impl CorrectionKind {
    pub const ALL: [CorrectionKind; 3] = [
        CorrectionKind::Mistaken,
        CorrectionKind::Changed,
        CorrectionKind::Remove,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CorrectionKind::Mistaken => "之前记错了",
            CorrectionKind::Changed => "现在变了",
            CorrectionKind::Remove => "不再记住",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            CorrectionKind::Mistaken => "当时就不是这样。这条不再作为事实，原始对话不改写。",
            CorrectionKind::Changed => "以前确实如此，现在不同了。",
            CorrectionKind::Remove => {
                "这条会从记忆里删除；以后你再次提到时，仍可能重新记住。原始对话不会改写。"
            }
        }
    }

    pub fn input_label(self) -> Option<&'static str> {
        match self {
            CorrectionKind::Mistaken => Some("我实际上……"),
            CorrectionKind::Changed => Some("现在的情况"),
            CorrectionKind::Remove => None,
        }
    }
}

/// 校验通过、可直接提交的纠正内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionDraft {
    pub kind: CorrectionKind,
    pub new_text: Option<String>,
    pub end_time: Option<String>,
}

/// 本地纠正输入校验：新情况留空视为不填写；结束时间仅「现在变了」使用，
/// 可标记时间不详。长度与时间规则直接复用 `memory` 的常量和 `past_time`/
/// `derive_correction_title`，不在这里另写一套。
pub fn validate_correction(
    kind: CorrectionKind,
    new_text: &str,
    end_time: &str,
    time_unknown: bool,
    old_time: &str,
) -> Result<CorrectionDraft, &'static str> {
    let text = if kind == CorrectionKind::Remove {
        None
    } else {
        let trimmed = new_text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    };
    let end = if kind == CorrectionKind::Changed && !time_unknown {
        let trimmed = end_time.trim();
        // 界面要求明确填写结束时间或标记时间不详，不能把空串静默当作时间不详。
        if trimmed.is_empty() {
            return Err(CORRECTION_END_TIME_INVALID_TEXT);
        }
        Some(trimmed)
    } else {
        None
    };
    // 直接复用 memory 的纯校验规则（文本上限/结束时间上限与「至今」）；不平行实现。
    validate_user_correction(kind_action(kind), text, end).map_err(|error| match error {
        MemoryError::TextTooLong => CORRECTION_TOO_LONG_TEXT,
        MemoryError::EndTimeInvalid => CORRECTION_END_TIME_INVALID_TEXT,
        _ => CORRECTION_FAILED_TEXT,
    })?;
    if kind == CorrectionKind::Changed {
        // 与 memory 写入时同源推导过去时间，确保结束表达组合后仍不超限且无「至今」。
        let past = past_time(old_time, end);
        if past.chars().count() > MAX_MEMORY_TIME_CHARS || past.contains("至今") {
            return Err(CORRECTION_END_TIME_INVALID_TEXT);
        }
    }
    Ok(CorrectionDraft {
        kind,
        new_text: text.map(str::to_string),
        end_time: end.map(str::to_string),
    })
}

fn kind_action(kind: CorrectionKind) -> UserCorrectionAction {
    match kind {
        CorrectionKind::Mistaken => UserCorrectionAction::Mistaken,
        CorrectionKind::Changed => UserCorrectionAction::Changed,
        CorrectionKind::Remove => UserCorrectionAction::Remove,
    }
}

/// 新情况对应的条目标题（与 memory 的 derive 同源），供页面预览/测试复用。
pub fn correction_preview_title(new_text: &str) -> Option<String> {
    let trimmed = new_text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(derive_correction_title(trimmed))
    }
}

/// 纠正保存结果（组件把控制器 outcome 映射到此，再取纯效应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionResult {
    Updated,
    TextTooLong,
    EndTimeInvalid,
    EntryChanged,
    Storage,
    Stale,
    Busy,
    ClearInProgress,
    ProposalPending,
    Unavailable,
    Unverified,
    PendingVerification,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionSaveEffect {
    pub close_panel: bool,
    pub refresh: bool,
    pub announcement: Option<&'static str>,
    pub error: Option<&'static str>,
    pub needs_recheck: bool,
}

pub fn correction_save_effect(result: CorrectionResult) -> CorrectionSaveEffect {
    let mut effect = CorrectionSaveEffect {
        close_panel: false,
        refresh: false,
        announcement: None,
        error: None,
        needs_recheck: false,
    };
    match result {
        CorrectionResult::Updated => {
            effect.close_panel = true;
            effect.refresh = true;
            effect.announcement = Some(MEMORY_UPDATED_ANNOUNCEMENT);
        }
        CorrectionResult::TextTooLong => effect.error = Some(CORRECTION_TOO_LONG_TEXT),
        CorrectionResult::EndTimeInvalid => effect.error = Some(CORRECTION_END_TIME_INVALID_TEXT),
        CorrectionResult::EntryChanged | CorrectionResult::Stale => {
            effect.close_panel = true;
            effect.refresh = true;
            effect.error = Some(MEMORY_STALE_TEXT);
        }
        CorrectionResult::Storage
        | CorrectionResult::Busy
        | CorrectionResult::ClearInProgress
        | CorrectionResult::ProposalPending
        | CorrectionResult::Unavailable => effect.error = Some(CORRECTION_FAILED_TEXT),
        CorrectionResult::Unverified | CorrectionResult::PendingVerification => {
            effect.error = Some(PENDING_VERIFICATION_TEXT);
            effect.needs_recheck = true;
        }
    }
    effect
}

/// 整理按钮叠加条件；返回是否可用与首个禁用原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrganizeGateInput {
    pub memory_ready: bool,
    pub can_organize: bool,
    pub configured: bool,
    pub waiting_or_streaming: bool,
    pub organizing: bool,
    pub proposal_pending: bool,
    pub saving: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrganizeGate {
    pub enabled: bool,
    pub reason: Option<&'static str>,
}

pub fn organize_gate(input: OrganizeGateInput) -> OrganizeGate {
    let reason = if !input.memory_ready {
        Some(ORGANIZE_UNAVAILABLE_TEXT)
    } else if input.organizing {
        Some(ORGANIZE_ORGANIZING_TEXT)
    } else if input.proposal_pending {
        Some(ORGANIZE_PROPOSAL_PENDING_TEXT)
    } else if input.waiting_or_streaming {
        Some(ORGANIZE_WAITING_TEXT)
    } else if !input.configured {
        Some(ORGANIZE_NOT_CONFIGURED_TEXT)
    } else if !input.can_organize {
        Some(ORGANIZE_NO_TURNS_TEXT)
    } else if input.saving {
        Some("正在保存，请稍后")
    } else {
        None
    };
    OrganizeGate {
        enabled: reason.is_none(),
        reason,
    }
}

pub fn organize_progress_text(role_name: &str) -> String {
    format!("正在整理{role_name}的记忆…")
}

/// 整理失败原因（由组件把控制器失败映射为类别，文案在纯逻辑内固定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrganizeFailureKind {
    Invalid,
    Timeout,
    Server,
    Network,
    Rejected,
    TooLarge,
    Internal,
}

pub fn organize_failure_reason(kind: OrganizeFailureKind) -> &'static str {
    match kind {
        OrganizeFailureKind::Invalid => "返回结果无效，请重试",
        OrganizeFailureKind::Timeout => "请求超时，请重试",
        OrganizeFailureKind::Server => "服务暂时不可用，请重试",
        OrganizeFailureKind::Network => "网络连接失败，请重试",
        OrganizeFailureKind::Rejected => "服务拒绝了本次请求，请检查服务与模型",
        OrganizeFailureKind::TooLarge => ORGANIZE_TOO_LARGE_TEXT,
        OrganizeFailureKind::Internal => ORGANIZE_FAILED_DEFAULT_REASON,
    }
}

pub fn organize_failure_text(kind: OrganizeFailureKind) -> String {
    format!("{ORGANIZE_FAILED_PREFIX}{}", organize_failure_reason(kind))
}

/// 整理失败固定前缀 + 控制器给出的可读原因（`MemoryOrganizeFailure::reason_text`）。
pub fn organize_failure_with_reason(reason: &str) -> String {
    let reason = reason.trim();
    if reason.is_empty() {
        format!("{ORGANIZE_FAILED_PREFIX}{ORGANIZE_FAILED_DEFAULT_REASON}")
    } else {
        format!("{ORGANIZE_FAILED_PREFIX}{reason}")
    }
}

/// 本次整理范围与剩余：`第 12–15 轮，共 4 轮；另有 2 轮待下次整理`。
pub fn organize_range_text(turns: &[u64], remaining: u32) -> String {
    if turns.is_empty() {
        return ORGANIZE_NO_TURNS_TEXT.to_string();
    }
    let base = format!("{}，共 {} 轮", turns_label(turns), turns.len());
    if remaining > 0 {
        format!("{base}；另有 {remaining} 轮待下次整理")
    } else {
        base
    }
}

/// 提案页副标题：`第 12–15 轮 · 4 项提案待确认`。
pub fn proposal_range_text(turns: &[u64], count: u32) -> String {
    if turns.is_empty() {
        format!("{count} 项提案待确认")
    } else {
        format!("{} · {count} 项提案待确认", turns_label(turns))
    }
}

/// 提案条目的来源轮次文案。
pub fn source_turns_text(turns: &[u64]) -> String {
    if turns.is_empty() {
        "来源：未注明".to_string()
    } else {
        format!("来源：{}", turns_label(turns))
    }
}

/// 整理确认页的「本次将发送」组成清单。
pub fn composition_lines(composition: &OrganizeComposition) -> Vec<String> {
    let mut lines = vec![
        "固定整理指令（含输出格式）".to_string(),
        format!("待整理对话原文（{} 轮，未整理）", composition.turn_count),
        format!(
            "当前核心记忆（{} 条）与二层索引摘要（标题/类型/时间/标签与条目 ID，{} 条）",
            composition.core_entries, composition.index_entries
        ),
        format!(
            "已纠正约束（{} 条）与已过去约束（{} 条）",
            composition.retracted_constraints, composition.past_constraints
        ),
    ];
    if composition.removed_anchor_turns > 0 {
        lines.push(format!(
            "已移除来源锚点约束（{} 轮，不含原文）",
            composition.removed_anchor_turns
        ));
    }
    lines
}

/// 整理预览结果到页面动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewResult {
    Preview,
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
pub struct PreviewEffect {
    pub open_confirm: bool,
    pub refresh: bool,
    pub error: Option<&'static str>,
}

pub fn preview_effect(result: PreviewResult) -> PreviewEffect {
    let mut effect = PreviewEffect {
        open_confirm: false,
        refresh: false,
        error: None,
    };
    match result {
        PreviewResult::Preview => effect.open_confirm = true,
        PreviewResult::NoTurns => effect.error = Some(ORGANIZE_NO_TURNS_TEXT),
        PreviewResult::TooLarge => effect.error = Some(ORGANIZE_TOO_LARGE_TEXT),
        PreviewResult::NotConfigured => effect.error = Some(ORGANIZE_NOT_CONFIGURED_TEXT),
        PreviewResult::Unavailable => effect.error = Some(ORGANIZE_UNAVAILABLE_TEXT),
        PreviewResult::Unverified => {
            effect.error = Some(PENDING_VERIFICATION_TEXT);
            effect.refresh = true;
        }
        PreviewResult::ProposalPending => effect.error = Some(ORGANIZE_PROPOSAL_PENDING_TEXT),
        PreviewResult::Stale => {
            effect.error = Some(MEMORY_STALE_TEXT);
            effect.refresh = true;
        }
        PreviewResult::ClearInProgress => effect.error = Some(ORGANIZE_CLEARING_TEXT),
        PreviewResult::Busy => effect.error = Some(ORGANIZE_BUSY_TEXT),
    }
    effect
}

/// 整理开始结果到页面动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartResult {
    Started,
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
pub struct StartEffect {
    pub enter_progress: bool,
    pub refresh: bool,
    pub error: Option<&'static str>,
}

pub fn start_effect(result: StartResult) -> StartEffect {
    let mut effect = StartEffect {
        enter_progress: false,
        refresh: false,
        error: None,
    };
    match result {
        StartResult::Started => effect.enter_progress = true,
        StartResult::Internal => {
            effect.error = Some(ORGANIZE_FAILED_INTERNAL_TEXT);
            effect.refresh = true;
        }
        StartResult::Stale => {
            effect.error = Some(MEMORY_STALE_TEXT);
            effect.refresh = true;
        }
        StartResult::Busy => effect.error = Some(ORGANIZE_BUSY_TEXT),
        StartResult::ClearInProgress => effect.error = Some(ORGANIZE_CLEARING_TEXT),
        StartResult::ProposalPending => effect.error = Some(ORGANIZE_PROPOSAL_PENDING_TEXT),
        StartResult::NotConfigured => effect.error = Some(ORGANIZE_NOT_CONFIGURED_TEXT),
        StartResult::Unavailable => effect.error = Some(ORGANIZE_UNAVAILABLE_TEXT),
        StartResult::Unverified => {
            effect.error = Some(PENDING_VERIFICATION_TEXT);
            effect.refresh = true;
        }
    }
    effect
}

/// 整理提案的勾选集合（升序索引）。
pub fn all_selected(count: usize) -> Vec<usize> {
    (0..count).collect()
}

pub fn select_all(count: usize) -> Vec<usize> {
    all_selected(count)
}

pub fn clear_selection() -> Vec<usize> {
    Vec::new()
}

pub fn toggle_selected(selected: &[usize], index: usize, count: usize) -> Vec<usize> {
    if index >= count {
        return selected.to_vec();
    }
    let mut next = selected.to_vec();
    if let Some(position) = next.iter().position(|item| *item == index) {
        next.remove(position);
    } else {
        next.push(index);
        next.sort_unstable();
    }
    next
}

pub fn all_items_selected(selected: &[usize], count: usize) -> bool {
    count > 0 && selected.len() == count
}

pub fn save_selected_label(count: usize) -> String {
    format!("保存所选（{count}）")
}

/// 提案保存结果到页面动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalSaveResult {
    Saved,
    NothingSelected,
    Stale,
    Storage,
    Invalid,
    ProposalMissing,
    Busy,
    ClearInProgress,
    Unavailable,
    Unverified,
    PendingVerification,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalSaveEffect {
    pub close_proposal: bool,
    pub refresh: bool,
    pub announcement: Option<&'static str>,
    pub error: Option<&'static str>,
    pub needs_recheck: bool,
}

pub fn proposal_save_effect(result: ProposalSaveResult) -> ProposalSaveEffect {
    let mut effect = ProposalSaveEffect {
        close_proposal: false,
        refresh: false,
        announcement: None,
        error: None,
        needs_recheck: false,
    };
    match result {
        ProposalSaveResult::Saved => {
            effect.close_proposal = true;
            effect.refresh = true;
            effect.announcement = Some(MEMORY_UPDATED_ANNOUNCEMENT);
        }
        ProposalSaveResult::NothingSelected => effect.error = Some(PROPOSAL_NOTHING_SELECTED_TEXT),
        ProposalSaveResult::Stale => {
            effect.close_proposal = true;
            effect.refresh = true;
            effect.error = Some(MEMORY_STALE_TEXT);
        }
        ProposalSaveResult::ProposalMissing => {
            effect.close_proposal = true;
            effect.refresh = true;
            effect.error = Some(PROPOSAL_MISSING_TEXT);
        }
        ProposalSaveResult::Storage
        | ProposalSaveResult::Invalid
        | ProposalSaveResult::Busy
        | ProposalSaveResult::ClearInProgress
        | ProposalSaveResult::Unavailable => effect.error = Some(PROPOSAL_SAVE_FAILED_TEXT),
        ProposalSaveResult::Unverified | ProposalSaveResult::PendingVerification => {
            effect.error = Some(PENDING_VERIFICATION_TEXT);
            effect.needs_recheck = true;
        }
    }
    effect
}

/// 提案放弃结果到页面动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscardResult {
    Discarded,
    Stale,
    ClearInProgress,
    Busy,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscardEffect {
    pub close_proposal: bool,
    pub refresh: bool,
    pub error: Option<&'static str>,
}

pub fn discard_effect(result: DiscardResult) -> DiscardEffect {
    let mut effect = DiscardEffect {
        close_proposal: false,
        refresh: false,
        error: None,
    };
    match result {
        DiscardResult::Discarded | DiscardResult::Stale | DiscardResult::None => {
            effect.close_proposal = true;
            effect.refresh = true;
        }
        DiscardResult::ClearInProgress | DiscardResult::Busy => {
            effect.error = Some(DISCARD_FAILED_TEXT)
        }
    }
    effect
}

/// 明细读取结果到页面动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailResult {
    Loaded,
    Unavailable,
    Stale,
    ClearInProgress,
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetailEffect {
    pub store: bool,
    pub refresh: bool,
    pub error: Option<&'static str>,
}

pub fn detail_effect(result: DetailResult) -> DetailEffect {
    let mut effect = DetailEffect {
        store: false,
        refresh: false,
        error: None,
    };
    match result {
        DetailResult::Loaded => effect.store = true,
        DetailResult::Unavailable | DetailResult::Busy => {
            effect.error = Some(DETAIL_UNAVAILABLE_TEXT)
        }
        DetailResult::Stale => {
            effect.error = Some(MEMORY_STALE_TEXT);
            effect.refresh = true;
        }
        DetailResult::ClearInProgress => effect.error = Some(ORGANIZE_CLEARING_TEXT),
    }
    effect
}

/// 页面 epoch：新读取/重试/离开时递增，旧 epoch 的响应一律丢弃。
pub fn next_page_epoch(current: u64) -> u64 {
    current.wrapping_add(1)
}

pub fn response_is_current(response_epoch: u64, page_epoch: u64) -> bool {
    response_epoch == page_epoch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_decision_ignores_saving_or_starting_and_handles_organizing() {
        for step in [
            PageStep::Main,
            PageStep::Correct,
            PageStep::Confirm,
            PageStep::Progress,
            PageStep::Proposal,
            PageStep::TransferSelect,
            PageStep::TransferTarget,
            PageStep::TransferPreview,
        ] {
            assert_eq!(
                back_decision(step, true, false, false),
                BackDecision::Ignore
            );
            assert_eq!(
                back_decision(step, false, true, false),
                BackDecision::Ignore
            );
            assert_eq!(back_decision(step, true, true, true), BackDecision::Ignore);
        }
        assert_eq!(
            back_decision(PageStep::Main, false, false, false),
            BackDecision::Close
        );
        for step in [PageStep::Correct, PageStep::Confirm, PageStep::Proposal] {
            assert_eq!(
                back_decision(step, false, false, false),
                BackDecision::ReturnTo(PageStep::Main)
            );
            // 整理已受理期间：纠正面板/确认/提案先回记忆页，提案保留。
            assert_eq!(
                back_decision(step, false, false, true),
                BackDecision::ReturnTo(PageStep::Main)
            );
        }
        // 转交流程返回层级：Preview→Target→Select→Main；整理中仍按层级。
        assert_eq!(
            back_decision(PageStep::TransferPreview, false, false, false),
            BackDecision::ReturnTo(PageStep::TransferTarget)
        );
        assert_eq!(
            back_decision(PageStep::TransferTarget, false, false, false),
            BackDecision::ReturnTo(PageStep::TransferSelect)
        );
        assert_eq!(
            back_decision(PageStep::TransferSelect, false, false, false),
            BackDecision::ReturnTo(PageStep::Main)
        );
        assert_eq!(
            back_decision(PageStep::TransferPreview, false, false, true),
            BackDecision::ReturnTo(PageStep::TransferTarget)
        );
        // 整理进行中的进度步骤与主页面允许直接回对话。
        assert_eq!(
            back_decision(PageStep::Progress, false, false, true),
            BackDecision::Close
        );
        assert_eq!(
            back_decision(PageStep::Main, false, false, true),
            BackDecision::Close
        );
        assert_eq!(
            back_decision(PageStep::Progress, false, false, false),
            BackDecision::ReturnTo(PageStep::Main)
        );
    }

    #[test]
    fn focus_returns_to_trigger_and_updated_entry_or_corrected_section() {
        assert_eq!(
            focus_after_correction_closed("m_1"),
            FocusTarget::EntryAction("m_1".to_string())
        );
        assert_eq!(
            focus_after_confirm_closed(None),
            FocusTarget::OrganizeButton
        );
        assert_eq!(
            focus_after_confirm_closed(Some(FocusTarget::RetryButton)),
            FocusTarget::RetryButton
        );
        // 「现在变了」保留旧条目（过去）并可回到该条目；另外两项进入已纠正区。
        assert_eq!(
            focus_after_correction_saved(CorrectionKind::Changed, "m_2"),
            FocusTarget::EntryAction("m_2".to_string())
        );
        // 保存成功后修订号变化会重建主页节点，使 onmounted 再次触发并认领焦点。
        assert_eq!(view_remount_key(1, 2, 3, 4), "1-2-3-4");
        assert_ne!(view_remount_key(1, 2, 3, 4), view_remount_key(1, 2, 3, 5));
        assert_ne!(view_remount_key(1, 2, 3, 4), view_remount_key(2, 2, 3, 4));
        for kind in [CorrectionKind::Mistaken, CorrectionKind::Remove] {
            assert_eq!(
                focus_after_correction_saved(kind, "m_2"),
                FocusTarget::CorrectedSection
            );
        }
    }

    #[test]
    fn organizing_view_distinguishes_current_and_other_roles() {
        // 无整理：B 页无进度提示，B 的提案 banner 可见。
        let none = organizing_view(None, 2);
        assert_eq!(none, OrganizingView::None);
        assert!(!none.is_organizing());
        assert!(!none.is_current_role());
        assert!(proposal_banner_visible(true, none));
        assert!(!proposal_banner_visible(false, none));

        // A 整理、查看 A：发起角色显示进度与只读，不显示「待确认」横幅。
        let a_view = organizing_view(Some(1), 1);
        assert_eq!(a_view, OrganizingView::CurrentRole);
        assert!(a_view.is_organizing());
        assert!(a_view.is_current_role());
        assert!(!proposal_banner_visible(true, a_view));

        // A 整理、查看 B：其他角色只读并显示谁在整理；B 自己的提案 banner 仍可见。
        let b_view = organizing_view(Some(1), 2);
        assert_eq!(b_view, OrganizingView::OtherRole);
        assert!(b_view.is_organizing());
        assert!(!b_view.is_current_role());
        assert!(proposal_banner_visible(true, b_view));
        assert!(!proposal_banner_visible(false, b_view));
    }

    #[test]
    fn utc_timestamp_formatting_matches_iso_8601_utc() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_timestamp(946_684_800), "2000-01-01T00:00:00Z");
        assert_eq!(format_utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc_timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
        let now = current_utc_timestamp();
        assert_eq!(now.len(), 20);
        assert!(now.ends_with('Z'));
        assert_eq!(&now[4..5], "-");
        assert_eq!(&now[7..8], "-");
        assert_eq!(&now[10..11], "T");
    }

    #[test]
    fn view_state_maps_availability_and_content() {
        assert_eq!(view_state(Availability::Ready, false), ViewState::Empty);
        assert_eq!(view_state(Availability::Ready, true), ViewState::Ready);
        assert_eq!(
            view_state(Availability::Unavailable, true),
            ViewState::Unavailable
        );
        assert_eq!(
            view_state(Availability::Unverified, true),
            ViewState::Unverified
        );
        assert!(!should_clear_stale_view(Availability::Ready));
        assert!(should_clear_stale_view(Availability::Unavailable));
        assert!(should_clear_stale_view(Availability::Unverified));
    }

    #[test]
    fn pending_verification_requires_clear_and_recheck_not_old_content() {
        // Unknown 后的 PendingVerification 只提示重新核实，不当作成功、不清输入。
        let correction = correction_save_effect(CorrectionResult::PendingVerification);
        assert!(correction.needs_recheck);
        assert!(!correction.close_panel);
        assert_eq!(correction.error, Some(PENDING_VERIFICATION_TEXT));
        let proposal = proposal_save_effect(ProposalSaveResult::PendingVerification);
        assert!(proposal.needs_recheck);
        assert!(!proposal.close_proposal);
        assert_eq!(proposal.error, Some(PENDING_VERIFICATION_TEXT));
        // 进入 Unverified 后旧视图必须清除、页面状态不得是 Ready；重新检查成功才恢复。
        assert!(should_clear_stale_view(Availability::Unverified));
        assert_eq!(
            view_state(Availability::Unverified, true),
            ViewState::Unverified
        );
        assert!(!should_clear_stale_view(Availability::Ready));
        assert_eq!(view_state(Availability::Ready, true), ViewState::Ready);
        // 结果不明/未核实期间提交锁定，但重新检查入口仍可用。
        assert!(submission_locked(true, true, false, false));
        assert!(submission_locked(false, false, false, false));
        assert!(submission_locked(false, true, false, true));
        assert!(submission_locked(false, true, true, false));
        assert!(!submission_locked(false, true, false, false));
    }

    #[test]
    fn organize_gate_layers_reasons_in_fixed_order() {
        let base = OrganizeGateInput {
            memory_ready: true,
            can_organize: true,
            configured: true,
            waiting_or_streaming: false,
            organizing: false,
            proposal_pending: false,
            saving: false,
        };
        assert_eq!(
            organize_gate(base),
            OrganizeGate {
                enabled: true,
                reason: None
            }
        );
        let cases = [
            (
                OrganizeGateInput {
                    memory_ready: false,
                    ..base
                },
                ORGANIZE_UNAVAILABLE_TEXT,
            ),
            (
                OrganizeGateInput {
                    organizing: true,
                    ..base
                },
                ORGANIZE_ORGANIZING_TEXT,
            ),
            (
                OrganizeGateInput {
                    proposal_pending: true,
                    ..base
                },
                ORGANIZE_PROPOSAL_PENDING_TEXT,
            ),
            (
                OrganizeGateInput {
                    waiting_or_streaming: true,
                    ..base
                },
                ORGANIZE_WAITING_TEXT,
            ),
            (
                OrganizeGateInput {
                    configured: false,
                    ..base
                },
                ORGANIZE_NOT_CONFIGURED_TEXT,
            ),
            (
                OrganizeGateInput {
                    can_organize: false,
                    ..base
                },
                ORGANIZE_NO_TURNS_TEXT,
            ),
            (
                OrganizeGateInput {
                    saving: true,
                    ..base
                },
                "正在保存，请稍后",
            ),
        ];
        for (input, reason) in cases {
            let gate = organize_gate(input);
            assert!(!gate.enabled);
            assert_eq!(gate.reason, Some(reason));
        }
    }

    #[test]
    fn correction_validation_uses_memory_limits_and_time_rules() {
        let old_time = "2026-12-30 至今";
        assert_eq!(
            validate_correction(CorrectionKind::Mistaken, "   ", "", false, old_time),
            Ok(CorrectionDraft {
                kind: CorrectionKind::Mistaken,
                new_text: None,
                end_time: None,
            })
        );
        assert_eq!(
            validate_correction(CorrectionKind::Mistaken, " 新的情况 ", "", false, old_time),
            Ok(CorrectionDraft {
                kind: CorrectionKind::Mistaken,
                new_text: Some("新的情况".to_string()),
                end_time: None,
            })
        );
        assert_eq!(
            validate_correction(
                CorrectionKind::Changed,
                &"字".repeat(300),
                "2026-12-31",
                false,
                old_time,
            )
            .map(|draft| draft.new_text.map(|text| text.chars().count())),
            Ok(Some(300))
        );
        assert_eq!(
            validate_correction(
                CorrectionKind::Changed,
                &"字".repeat(301),
                "2026-12-31",
                false,
                old_time,
            ),
            Err(CORRECTION_TOO_LONG_TEXT)
        );

        // 「现在变了」未标记时间不详时必须给出有效结束时间。
        assert_eq!(
            validate_correction(CorrectionKind::Changed, "", "  ", false, old_time),
            Err(CORRECTION_END_TIME_INVALID_TEXT)
        );
        assert_eq!(
            validate_correction(CorrectionKind::Changed, "", "至今", false, old_time),
            Err(CORRECTION_END_TIME_INVALID_TEXT)
        );
        assert_eq!(
            validate_correction(
                CorrectionKind::Changed,
                "现在在北京",
                "2026-12-31",
                false,
                old_time,
            ),
            Ok(CorrectionDraft {
                kind: CorrectionKind::Changed,
                new_text: Some("现在在北京".to_string()),
                end_time: Some("2026-12-31".to_string()),
            })
        );
        assert_eq!(
            validate_correction(CorrectionKind::Changed, "", "", true, old_time),
            Ok(CorrectionDraft {
                kind: CorrectionKind::Changed,
                new_text: None,
                end_time: None,
            })
        );
        assert_eq!(
            validate_correction(
                CorrectionKind::Changed,
                "",
                &"日".repeat(81),
                false,
                old_time,
            ),
            Err(CORRECTION_END_TIME_INVALID_TEXT)
        );

        // 不再记住忽略输入与结束时间。
        assert_eq!(
            validate_correction(
                CorrectionKind::Remove,
                "不应保存",
                "2026-12-31",
                false,
                old_time
            ),
            Ok(CorrectionDraft {
                kind: CorrectionKind::Remove,
                new_text: None,
                end_time: None,
            })
        );
        assert!(correction_preview_title("  新情况  ").is_some_and(|title| !title.is_empty()));
        assert_eq!(correction_preview_title("   "), None);
    }

    #[test]
    fn correction_save_effect_covers_success_errors_stale_and_pending() {
        let updated = correction_save_effect(CorrectionResult::Updated);
        assert!(updated.close_panel);
        assert!(updated.refresh);
        assert_eq!(updated.announcement, Some(MEMORY_UPDATED_ANNOUNCEMENT));
        assert!(updated.error.is_none());
        assert!(!updated.needs_recheck);

        let too_long = correction_save_effect(CorrectionResult::TextTooLong);
        assert!(!too_long.close_panel);
        assert_eq!(too_long.error, Some(CORRECTION_TOO_LONG_TEXT));
        let end = correction_save_effect(CorrectionResult::EndTimeInvalid);
        assert_eq!(end.error, Some(CORRECTION_END_TIME_INVALID_TEXT));

        for result in [
            CorrectionResult::Storage,
            CorrectionResult::Busy,
            CorrectionResult::ClearInProgress,
            CorrectionResult::ProposalPending,
            CorrectionResult::Unavailable,
        ] {
            let effect = correction_save_effect(result);
            assert!(!effect.close_panel, "{result:?}");
            assert_eq!(effect.error, Some(CORRECTION_FAILED_TEXT), "{result:?}");
            assert!(!effect.needs_recheck, "{result:?}");
        }
        for result in [CorrectionResult::EntryChanged, CorrectionResult::Stale] {
            let effect = correction_save_effect(result);
            assert!(effect.close_panel);
            assert!(effect.refresh);
            assert_eq!(effect.error, Some(MEMORY_STALE_TEXT));
        }
        for result in [
            CorrectionResult::Unverified,
            CorrectionResult::PendingVerification,
        ] {
            let effect = correction_save_effect(result);
            assert_eq!(effect.error, Some(PENDING_VERIFICATION_TEXT));
            assert!(effect.needs_recheck);
            assert!(!effect.close_panel);
        }
    }

    #[test]
    fn preview_and_start_effects_map_all_outcomes() {
        let preview = preview_effect(PreviewResult::Preview);
        assert!(preview.open_confirm);
        assert!(preview.error.is_none());
        assert_eq!(
            preview_effect(PreviewResult::NoTurns).error,
            Some(ORGANIZE_NO_TURNS_TEXT)
        );
        assert_eq!(
            preview_effect(PreviewResult::TooLarge).error,
            Some(ORGANIZE_TOO_LARGE_TEXT)
        );
        assert_eq!(
            preview_effect(PreviewResult::NotConfigured).error,
            Some(ORGANIZE_NOT_CONFIGURED_TEXT)
        );
        let stale = preview_effect(PreviewResult::Stale);
        assert!(stale.refresh);
        assert_eq!(stale.error, Some(MEMORY_STALE_TEXT));
        let unverified = preview_effect(PreviewResult::Unverified);
        assert!(unverified.refresh);
        assert_eq!(unverified.error, Some(PENDING_VERIFICATION_TEXT));

        assert!(start_effect(StartResult::Started).enter_progress);
        let internal = start_effect(StartResult::Internal);
        assert!(!internal.enter_progress);
        assert!(internal.refresh);
        assert_eq!(internal.error, Some(ORGANIZE_FAILED_INTERNAL_TEXT));
        let stale_start = start_effect(StartResult::Stale);
        assert!(stale_start.refresh);
        assert_eq!(stale_start.error, Some(MEMORY_STALE_TEXT));
        assert_eq!(
            start_effect(StartResult::Busy).error,
            Some(ORGANIZE_BUSY_TEXT)
        );
        assert_eq!(
            start_effect(StartResult::ClearInProgress).error,
            Some(ORGANIZE_CLEARING_TEXT)
        );
        assert_eq!(
            start_effect(StartResult::ProposalPending).error,
            Some(ORGANIZE_PROPOSAL_PENDING_TEXT)
        );
    }

    #[test]
    fn proposal_selection_defaults_all_toggles_and_labels() {
        assert_eq!(all_selected(3), vec![0, 1, 2]);
        assert_eq!(clear_selection(), Vec::<usize>::new());
        assert!(all_items_selected(&all_selected(3), 3));
        assert!(!all_items_selected(&all_selected(3), 4));
        assert!(!all_items_selected(&[], 0));

        let mut selected = all_selected(3);
        selected = toggle_selected(&selected, 1, 3);
        assert_eq!(selected, vec![0, 2]);
        selected = toggle_selected(&selected, 1, 3);
        assert_eq!(selected, vec![0, 1, 2]);
        // 越界索引不改动。
        assert_eq!(toggle_selected(&selected, 5, 3), selected);
        assert_eq!(save_selected_label(0), "保存所选（0）");
        assert_eq!(save_selected_label(3), "保存所选（3）");
    }

    #[test]
    fn proposal_save_and_discard_effects_and_detail() {
        let saved = proposal_save_effect(ProposalSaveResult::Saved);
        assert!(saved.close_proposal);
        assert!(saved.refresh);
        assert_eq!(saved.announcement, Some(MEMORY_UPDATED_ANNOUNCEMENT));
        assert!(saved.error.is_none());

        let nothing = proposal_save_effect(ProposalSaveResult::NothingSelected);
        assert!(!nothing.close_proposal);
        assert_eq!(nothing.error, Some(PROPOSAL_NOTHING_SELECTED_TEXT));
        for result in [
            ProposalSaveResult::Storage,
            ProposalSaveResult::Invalid,
            ProposalSaveResult::Busy,
            ProposalSaveResult::ClearInProgress,
            ProposalSaveResult::Unavailable,
        ] {
            let effect = proposal_save_effect(result);
            assert!(!effect.close_proposal, "{result:?}");
            assert_eq!(effect.error, Some(PROPOSAL_SAVE_FAILED_TEXT), "{result:?}");
        }
        for result in [
            ProposalSaveResult::Unverified,
            ProposalSaveResult::PendingVerification,
        ] {
            let effect = proposal_save_effect(result);
            assert_eq!(effect.error, Some(PENDING_VERIFICATION_TEXT));
            assert!(effect.needs_recheck);
        }
        let stale = proposal_save_effect(ProposalSaveResult::Stale);
        assert!(stale.close_proposal);
        assert!(stale.refresh);
        let missing = proposal_save_effect(ProposalSaveResult::ProposalMissing);
        assert!(missing.close_proposal);
        assert_eq!(missing.error, Some(PROPOSAL_MISSING_TEXT));

        assert!(discard_effect(DiscardResult::Discarded).close_proposal);
        assert!(discard_effect(DiscardResult::None).refresh);
        assert_eq!(
            discard_effect(DiscardResult::Busy).error,
            Some(DISCARD_FAILED_TEXT)
        );
        assert!(detail_effect(DetailResult::Loaded).store);
        assert_eq!(
            detail_effect(DetailResult::Unavailable).error,
            Some(DETAIL_UNAVAILABLE_TEXT)
        );
        let stale_detail = detail_effect(DetailResult::Stale);
        assert!(stale_detail.refresh);
        assert_eq!(stale_detail.error, Some(MEMORY_STALE_TEXT));
    }

    #[test]
    fn page_epoch_and_failure_texts() {
        assert_eq!(next_page_epoch(1), 2);
        assert!(response_is_current(2, 2));
        assert!(!response_is_current(1, 2));
        assert_eq!(organize_progress_text("阿禾"), "正在整理阿禾的记忆…");
        assert_eq!(
            organize_failure_text(OrganizeFailureKind::Invalid),
            "整理失败，记忆没有改变：返回结果无效，请重试"
        );
        assert_eq!(
            organize_failure_text(OrganizeFailureKind::Internal),
            "整理失败，记忆没有改变：请稍后重试"
        );
        assert_eq!(
            organize_failure_reason(OrganizeFailureKind::Rejected),
            "服务拒绝了本次请求，请检查服务与模型"
        );
        assert_eq!(
            organize_failure_with_reason("网络连接失败"),
            "整理失败，记忆没有改变：网络连接失败"
        );
        assert_eq!(
            organize_failure_with_reason("  "),
            "整理失败，记忆没有改变：请稍后重试"
        );
        assert_eq!(
            organize_range_text(&[12, 13, 14, 15], 2),
            "第 12–15 轮，共 4 轮；另有 2 轮待下次整理"
        );
        assert_eq!(organize_range_text(&[7], 0), "第 7 轮，共 1 轮");
        assert_eq!(organize_range_text(&[], 0), ORGANIZE_NO_TURNS_TEXT);
        assert_eq!(
            proposal_range_text(&[12, 13, 14, 15], 4),
            "第 12–15 轮 · 4 项提案待确认"
        );
        assert_eq!(source_turns_text(&[9]), "来源：第 9 轮");
        assert_eq!(source_turns_text(&[]), "来源：未注明");
        let composition = OrganizeComposition {
            turn_count: 4,
            remaining: 2,
            core_entries: 3,
            index_entries: 5,
            retracted_constraints: 1,
            past_constraints: 2,
            removed_anchor_turns: 1,
        };
        let lines = composition_lines(&composition);
        assert_eq!(lines.len(), 5);
        assert!(lines[1].contains("4 轮"));
        assert!(lines[2].contains("3 条"));
        assert!(lines[2].contains("5 条"));
        assert!(lines[3].contains("1 条"));
        assert!(lines[3].contains("2 条"));
        assert!(lines[4].contains("1 轮"));
        let without_removed = OrganizeComposition {
            removed_anchor_turns: 0,
            ..composition
        };
        assert_eq!(composition_lines(&without_removed).len(), 4);
        for kind in CorrectionKind::ALL {
            assert!(!kind.label().is_empty());
            assert!(!kind.description().is_empty());
        }
    }

    #[test]
    fn transfer_entry_gate_and_selection_rules() {
        let base = TransferEntryGateInput {
            memory_ready: true,
            transferable_count: 2,
            organizing: false,
            request_in_flight: false,
            clear_locked: false,
            saving: false,
            needs_recheck: false,
        };
        assert_eq!(
            transfer_entry_gate(base),
            TransferEntryGate {
                enabled: true,
                reason: None
            }
        );
        let cases = [
            (
                TransferEntryGateInput {
                    memory_ready: false,
                    ..base
                },
                "记忆不可用或未核实，暂时不能转交",
            ),
            (
                TransferEntryGateInput {
                    clear_locked: true,
                    ..base
                },
                ORGANIZE_CLEARING_TEXT,
            ),
            (
                TransferEntryGateInput {
                    organizing: true,
                    ..base
                },
                "正在整理记忆，结束后可再转交",
            ),
            (
                TransferEntryGateInput {
                    request_in_flight: true,
                    ..base
                },
                "等待回复结束后可转交",
            ),
            (
                TransferEntryGateInput {
                    needs_recheck: true,
                    ..base
                },
                PENDING_VERIFICATION_TEXT,
            ),
            (
                TransferEntryGateInput {
                    saving: true,
                    ..base
                },
                "正在保存，请稍后",
            ),
            (
                TransferEntryGateInput {
                    transferable_count: 0,
                    ..base
                },
                TRANSFER_NO_MORE_TEXT,
            ),
        ];
        for (input, reason) in cases {
            let gate = transfer_entry_gate(input);
            assert!(!gate.enabled);
            assert_eq!(gate.reason, Some(reason));
        }

        // 流程令牌变化作废旧流程；结果不明期间保留待重查预览。
        let token = MemoryScopeToken {
            role_id: 1,
            timeline_generation: 2,
            clear_generation: 3,
            memory_revision: 4,
            native_revision: 5,
        };
        let mut changed = token;
        changed.memory_revision = 6;
        assert!(!should_drop_transfer_flow(None, token, false));
        assert!(!should_drop_transfer_flow(Some(token), token, false));
        assert!(should_drop_transfer_flow(Some(token), changed, false));
        assert!(!should_drop_transfer_flow(Some(token), changed, true));

        let ids = vec!["m_1".to_string(), "m_2".to_string()];
        let mut selected = transfer_all_entry_ids(&ids);
        assert_eq!(selected, ids);
        assert!(transfer_all_selected(&selected, 2));
        selected = transfer_toggle_entry(&selected, "m_1");
        assert_eq!(selected, vec!["m_2".to_string()]);
        assert_eq!(transfer_selection_label(selected.len()), "已选 1 条");
        assert!(transfer_next_enabled(&selected, false));
        assert!(!transfer_next_enabled(&selected, true));
        assert!(!transfer_next_enabled(&transfer_clear_selection(), false));
        selected = transfer_toggle_entry(&selected, "m_1");
        assert_eq!(
            transfer_toggle_entry(&selected, "m_3"),
            vec!["m_2".to_string(), "m_1".to_string(), "m_3".to_string()]
        );
    }

    #[test]
    fn transfer_service_labels_empty_states_and_confirm_notes() {
        assert_eq!(service_category_label(None), "尚未配置");
        assert_eq!(
            service_category_label(Some(ServiceCategory::Official)),
            "官方服务"
        );
        assert_eq!(
            service_category_label(Some(ServiceCategory::Custom)),
            "自定义服务"
        );
        assert_eq!(
            transfer_targets_empty_text(0),
            "还没有其他角色。先在角色列表新建角色，再回来交给它。"
        );
        assert_eq!(transfer_targets_empty_text(2), "没有可用的转交目标");

        let notes = transfer_confirm_notes("小满", "阿禾", 2, Some(ServiceCategory::Custom));
        assert_eq!(notes.len(), 7);
        assert!(notes[0].contains("只复制上面选中的 2 条记忆"));
        assert!(notes[0].contains("小满"));
        assert!(notes[1].contains("阿禾得到独立副本"));
        assert!(notes[2].contains("清除小满不会删除阿禾已收到的副本"));
        assert!(notes[3].contains("不自动传播"));
        assert!(notes[4].contains("不会写入共享档案"));
        assert!(notes[5].contains("不让阿禾访问小满的聊天或索引"));
        assert!(notes[6].contains("当前：自定义服务"));
        assert!(notes[6].contains("无法撤回"));
        let unconfigured = transfer_confirm_notes("小满", "阿禾", 1, None);
        assert!(unconfigured[6].starts_with("阿禾尚未配置模型服务"));
        assert!(unconfigured[6].contains("可能随请求发送"));
    }

    #[test]
    fn transfer_duplicate_result_pending_and_error_texts() {
        assert_eq!(
            transfer_unverified_notice(),
            "来源不可确认；目标不会把它当作事实"
        );
        assert_eq!(
            transfer_duplicate_text("阿禾", false),
            "阿禾已有相同内容与原始归属的副本，保留已有副本，不重复复制"
        );
        assert!(transfer_duplicate_text("阿禾", true).contains("来源链不同"));
        assert_eq!(
            transfer_all_duplicates_text("阿禾"),
            "所选记忆在阿禾处都已存在，无需重复转交"
        );
        assert!(!transfer_confirm_enabled(true, false));
        assert!(!transfer_confirm_enabled(false, true));
        assert!(transfer_confirm_enabled(false, false));
        assert_eq!(transfer_confirm_label("阿禾"), "确认交给阿禾");
        assert_eq!(transfer_writing_text("阿禾"), "正在交给阿禾…");
        assert_eq!(transfer_success_text("阿禾", 3), "已交给阿禾 3 条记忆");
        assert_eq!(
            transfer_not_saved_text("小满", "阿禾"),
            "未写入：小满和阿禾都没有改变，可重试。"
        );
        assert_eq!(transfer_pending_text("阿禾"), "暂时无法确认是否已交给阿禾");
        assert_eq!(
            transfer_pending_out_text("阿禾", 2),
            "交给阿禾的转交结果尚未确认（2 条）"
        );
        assert_eq!(
            transfer_pending_in_text("小满", 2),
            "小满交给你的转交结果尚未确认（2 条）"
        );
        assert_eq!(transfer_pending_correction_text(), "更正结果尚未确认");
        assert_eq!(
            transfer_pending_in_saved_text("小满", 2),
            "已收到来自小满的 2 条记忆"
        );
        assert!(transfer_pending_in_not_saved_text("小满", true).contains("可回到小满重新转交"));
        assert!(transfer_pending_in_not_saved_text("小满", false).contains("无法重试旧预览"));
        assert_eq!(transfer_state_label(MemoryState::Current), "当前");
        assert_eq!(transfer_state_label(MemoryState::Past), "过去（已变化）");
        assert_eq!(transfer_source_verified_text(true), "来源可确认：是");
        assert_eq!(transfer_source_verified_text(false), "来源可确认：否");
        assert!(transfer_not_sync_text("小满").contains("不会同步"));

        let load_cases = [
            (TransferLoadError::Stale, MEMORY_STALE_TEXT),
            (TransferLoadError::ClearInProgress, ORGANIZE_CLEARING_TEXT),
            (TransferLoadError::Busy, "当前有其他操作进行中，请稍后重试"),
            (TransferLoadError::Unavailable, "无法读取记忆，暂时不能转交"),
            (TransferLoadError::Unverified, PENDING_VERIFICATION_TEXT),
            (
                TransferLoadError::InvalidSelection,
                "所选条目已不可转交，请重新选择",
            ),
        ];
        for (error, text) in load_cases {
            assert_eq!(transfer_load_error_text(error), text);
        }
        assert_eq!(
            transfer_preview_rejection_text(TransferPreviewRejection::InvalidSelection),
            "所选条目已不可转交，请重新选择"
        );
        assert!(
            transfer_preview_rejection_text(TransferPreviewRejection::TargetInvalid)
                .contains("重新选择目标")
        );
        assert_eq!(
            transfer_preview_rejection_text(TransferPreviewRejection::Storage),
            "无法生成预览，请稍后重试"
        );
    }

    #[test]
    fn transfer_confirm_rejection_and_recheck_mappings() {
        let effect =
            transfer_rejection_effect(TransferConfirmRejection::SourceChanged, "小满", "阿禾");
        assert_eq!(effect.action, TransferRejectionAction::BackToSelect);
        assert!(effect.text.contains("重新核对"));
        let effect =
            transfer_rejection_effect(TransferConfirmRejection::TargetChanged, "小满", "阿禾");
        assert_eq!(effect.action, TransferRejectionAction::BackToTarget);
        assert!(effect.text.contains("重新选择目标"));
        let effect =
            transfer_rejection_effect(TransferConfirmRejection::TargetLocked, "小满", "阿禾");
        assert_eq!(effect.action, TransferRejectionAction::BackToTarget);
        assert!(effect.text.contains("阿禾的转交区正在核实"));
        for rejection in [
            TransferConfirmRejection::NotPreviewed,
            TransferConfirmRejection::DuplicatesChanged,
            TransferConfirmRejection::NothingToTransfer,
        ] {
            assert_eq!(
                transfer_rejection_effect(rejection, "小满", "阿禾").action,
                TransferRejectionAction::Repreview
            );
        }
        let effect = transfer_rejection_effect(TransferConfirmRejection::Storage, "小满", "阿禾");
        assert_eq!(effect.action, TransferRejectionAction::Stay);
        assert_eq!(effect.text, "未写入：小满和阿禾都没有改变，可重试。");
        for rejection in [
            TransferConfirmRejection::Busy,
            TransferConfirmRejection::NotPreviewed,
            TransferConfirmRejection::Stale,
            TransferConfirmRejection::ClearInProgress,
            TransferConfirmRejection::Unavailable,
            TransferConfirmRejection::Unverified,
        ] {
            let effect = transfer_rejection_effect(rejection, "小满", "阿禾");
            assert!(!effect.text.is_empty(), "{rejection:?}");
        }

        let saved = transfer_recheck_effect(
            TransferRecheckResult::Saved {
                target: "阿禾".to_string(),
                count: 2,
            },
            "小满",
        );
        assert_eq!(saved.action, TransferRecheckAction::Resolved);
        assert_eq!(saved.announcement.as_deref(), Some("已交给阿禾 2 条记忆"));
        assert!(saved.text.is_none());
        let not_saved = transfer_recheck_effect(
            TransferRecheckResult::NotSaved {
                target: "阿禾".to_string(),
                retryable: true,
            },
            "小满",
        );
        assert_eq!(not_saved.action, TransferRecheckAction::Retry);
        assert_eq!(
            not_saved.text.as_deref(),
            Some("未写入：小满和阿禾都没有改变，可重试。")
        );
        let not_saved_restart = transfer_recheck_effect(
            TransferRecheckResult::NotSaved {
                target: "阿禾".to_string(),
                retryable: false,
            },
            "小满",
        );
        assert_eq!(not_saved_restart.action, TransferRecheckAction::Reload);
        assert!(not_saved_restart
            .text
            .as_deref()
            .is_some_and(|text| text.contains("无法重试旧预览")));
        let pending = transfer_recheck_effect(
            TransferRecheckResult::StillPending {
                target: "阿禾".to_string(),
                count: 2,
            },
            "小满",
        );
        assert_eq!(pending.action, TransferRecheckAction::StillPending);
        assert_eq!(pending.text.as_deref(), Some("暂时无法确认是否已交给阿禾"));
        for result in [
            TransferRecheckResult::Stale,
            TransferRecheckResult::ClearInProgress,
            TransferRecheckResult::Busy,
            TransferRecheckResult::NothingPending,
        ] {
            let effect = transfer_recheck_effect(result, "小满");
            assert!(effect.text.is_some());
            assert!(effect.announcement.is_none());
        }

        // 目标侧成功不得误报「已交给目标」；NotSaved 方向区分；correction 用纠正文案。
        let target_saved = transfer_banner_recheck_effect(
            TransferRecheckResult::Saved {
                target: "阿禾".to_string(),
                count: 2,
            },
            TransferRecheckSide::TargetAppend,
            "小满",
        );
        assert_eq!(target_saved.action, TransferRecheckAction::Resolved);
        assert_eq!(
            target_saved.announcement.as_deref(),
            Some("已收到来自小满的 2 条记忆")
        );
        assert!(!target_saved
            .announcement
            .as_deref()
            .unwrap()
            .contains("已交给"));
        let source_saved = transfer_banner_recheck_effect(
            TransferRecheckResult::Saved {
                target: "阿禾".to_string(),
                count: 2,
            },
            TransferRecheckSide::Source,
            "小满",
        );
        assert_eq!(
            source_saved.announcement.as_deref(),
            Some("已交给阿禾 2 条记忆")
        );
        let correction_saved = transfer_banner_recheck_effect(
            TransferRecheckResult::Saved {
                target: "阿禾".to_string(),
                count: 1,
            },
            TransferRecheckSide::TargetCorrection,
            "阿禾",
        );
        assert_eq!(
            correction_saved.announcement.as_deref(),
            Some(MEMORY_UPDATED_ANNOUNCEMENT)
        );
        let target_not_saved_retry = transfer_banner_recheck_effect(
            TransferRecheckResult::NotSaved {
                target: "阿禾".to_string(),
                retryable: true,
            },
            TransferRecheckSide::TargetAppend,
            "小满",
        );
        assert_eq!(target_not_saved_retry.action, TransferRecheckAction::Retry);
        assert!(target_not_saved_retry
            .text
            .as_deref()
            .is_some_and(|text| text.contains("尚未收到")));
        let target_not_saved_restart = transfer_banner_recheck_effect(
            TransferRecheckResult::NotSaved {
                target: "阿禾".to_string(),
                retryable: false,
            },
            TransferRecheckSide::TargetAppend,
            "小满",
        );
        assert_eq!(
            target_not_saved_restart.action,
            TransferRecheckAction::Reload
        );
        assert!(target_not_saved_restart
            .text
            .as_deref()
            .is_some_and(|text| text.contains("无法重试旧预览")));
        let source_not_saved_restart = transfer_banner_recheck_effect(
            TransferRecheckResult::NotSaved {
                target: "阿禾".to_string(),
                retryable: false,
            },
            TransferRecheckSide::Source,
            "小满",
        );
        assert_eq!(
            source_not_saved_restart.action,
            TransferRecheckAction::Reload
        );
        assert!(source_not_saved_restart
            .text
            .as_deref()
            .is_some_and(|text| text.contains("没有保留") && !text.contains("没有改变")));
        let correction_not_saved = transfer_banner_recheck_effect(
            TransferRecheckResult::NotSaved {
                target: "阿禾".to_string(),
                retryable: false,
            },
            TransferRecheckSide::TargetCorrection,
            "阿禾",
        );
        assert_eq!(
            correction_not_saved.text.as_deref(),
            Some(CORRECTION_FAILED_TEXT)
        );
        let pending_in = transfer_banner_recheck_effect(
            TransferRecheckResult::StillPending {
                target: "阿禾".to_string(),
                count: 3,
            },
            TransferRecheckSide::TargetAppend,
            "小满",
        );
        assert_eq!(
            pending_in.text.as_deref(),
            Some("小满交给你的转交结果尚未确认（3 条）")
        );
        let pending_correction = transfer_banner_recheck_effect(
            TransferRecheckResult::StillPending {
                target: "阿禾".to_string(),
                count: 1,
            },
            TransferRecheckSide::TargetCorrection,
            "阿禾",
        );
        assert_eq!(pending_correction.text.as_deref(), Some("更正结果尚未确认"));
        let nothing_correction = transfer_banner_recheck_effect(
            TransferRecheckResult::NothingPending,
            TransferRecheckSide::TargetCorrection,
            "阿禾",
        );
        assert!(nothing_correction
            .text
            .as_deref()
            .is_some_and(|text| text.contains("更正")));

        // 原生与转入 pending 同时存在时分别保留两类结果并去重合并。
        let (announcement, error) = combine_recheck_messages(
            &[
                MEMORY_UPDATED_ANNOUNCEMENT.to_string(),
                MEMORY_UPDATED_ANNOUNCEMENT.to_string(),
            ],
            &[],
        );
        assert_eq!(announcement.as_deref(), Some(MEMORY_UPDATED_ANNOUNCEMENT));
        assert!(error.is_none());
        let (announcement, error) = combine_recheck_messages(
            &["已交给阿禾 1 条记忆".to_string()],
            &[
                MEMORY_CHANGE_NOT_SAVED_TEXT.to_string(),
                MEMORY_CHANGE_NOT_SAVED_TEXT.to_string(),
            ],
        );
        assert_eq!(announcement.as_deref(), Some("已交给阿禾 1 条记忆"));
        assert_eq!(error.as_deref(), Some(MEMORY_CHANGE_NOT_SAVED_TEXT));
        let (announcement, error) = combine_recheck_messages(
            &["A".to_string(), "B".to_string()],
            &["E1".to_string(), "E2".to_string()],
        );
        assert_eq!(announcement.as_deref(), Some("A；B"));
        assert_eq!(error.as_deref(), Some("E1；E2"));
    }

    #[test]
    fn transfer_origin_lines_and_focus_targets() {
        let origin = TransferOriginView {
            label: "来自角色『小满』的记忆（迁移）".to_string(),
            readable: "小满 → 阿禾".to_string(),
            original_role_name: "小满".to_string(),
            original_source_verified: false,
            original_recorded_at: "2026-12-20".to_string(),
            transferred_from_name: "阿禾".to_string(),
            transferred_at: "2026-12-31".to_string(),
            chain: vec![
                crate::chat::controller::TransferHopView {
                    from_role_name: "小满".to_string(),
                    to_role_name: "阿禾".to_string(),
                    transferred_at: "2026-12-31".to_string(),
                    attribution: "转交",
                },
                crate::chat::controller::TransferHopView {
                    from_role_name: "阿禾".to_string(),
                    to_role_name: "阿星".to_string(),
                    transferred_at: "2027-01-01".to_string(),
                    attribution: "更正并转交",
                },
            ],
        };
        let lines = transfer_origin_lines(&origin);
        assert!(lines[0].contains("小满（来源可确认：否）"));
        assert_eq!(lines[1], "直接来源：阿禾");
        assert_eq!(lines[2], "原始形成时间：2026-12-20");
        assert_eq!(lines[3], "转交时间：2026-12-31");
        assert!(lines[4].contains("小满 → 阿禾"));
        assert!(lines[5].contains("更正并转交"));
        assert_eq!(lines.len(), 6);

        assert_eq!(
            focus_after_correction_saved_scoped(CorrectionKind::Mistaken, "t_1", true),
            FocusTarget::TransferCorrectedSection
        );
        assert_eq!(
            focus_after_correction_saved_scoped(CorrectionKind::Changed, "t_1", true),
            FocusTarget::EntryAction("t_1".to_string())
        );
        assert_eq!(
            focus_after_correction_saved_scoped(CorrectionKind::Remove, "m_1", false),
            FocusTarget::CorrectedSection
        );
        assert_eq!(transfer_exit_focus(true), Some(FocusTarget::TransferEntry));
        assert_eq!(transfer_exit_focus(false), None);

        // 来源提示区分链/归属无效与原始来源未确认，可同时出现。
        assert!(transfer_source_notices(true, true).is_empty());
        assert_eq!(
            transfer_source_notices(false, true),
            vec![TRANSFER_UNVERIFIED_NOTICE]
        );
        assert_eq!(
            transfer_source_notices(true, false),
            vec![TRANSFER_ORIGIN_INVALID_NOTICE]
        );
        assert_eq!(
            transfer_source_notices(false, false),
            vec![TRANSFER_ORIGIN_INVALID_NOTICE, TRANSFER_UNVERIFIED_NOTICE]
        );
        assert_eq!(transfer_copy_verified_text(true, true), "来源可确认：是");
        assert_eq!(transfer_copy_verified_text(false, true), "来源可确认：否");
        assert_eq!(
            transfer_copy_verified_text(true, false),
            "来源可确认：否（来源链或归属无法确认）"
        );
        assert!(MEMORY_CHANGE_NOT_SAVED_TEXT.contains("本角色记忆"));
        assert!(TRANSFER_STALE_FLOW_TEXT.contains("旧预览已作废"));

        // 结果不明时返回源记忆页仍可用，写入中忽略；非结果不明沿用层级。
        assert_eq!(
            back_decision_for(PageStep::TransferPreview, false, false, false, true),
            BackDecision::ReturnTo(PageStep::Main)
        );
        assert_eq!(
            back_decision_for(PageStep::TransferPreview, true, false, false, true),
            BackDecision::Ignore
        );
        assert_eq!(
            back_decision_for(PageStep::TransferPreview, false, false, false, false),
            BackDecision::ReturnTo(PageStep::TransferTarget)
        );
    }

    #[test]
    fn transfer_discard_plans_and_late_preview_cleanup() {
        use TransferDiscardPlan::{All, Nothing, Target};

        // 取消/退出/返回改选：有目标带目标（已知 preview_id 带 id）；无目标清全部。
        assert_eq!(
            transfer_discard_plan(PageStep::Main, Some(2), Some(10)),
            Nothing
        );
        assert_eq!(
            transfer_discard_plan(PageStep::TransferSelect, None, None),
            All
        );
        assert_eq!(
            transfer_discard_plan(PageStep::TransferTarget, Some(2), None),
            Target {
                target_role_id: 2,
                preview_id: None
            }
        );
        assert_eq!(
            transfer_discard_plan(PageStep::TransferPreview, Some(2), Some(10)),
            Target {
                target_role_id: 2,
                preview_id: Some(10)
            }
        );
        // 离页/重建/角色/epoch 切换清当前角色全部预览。
        assert_eq!(transfer_leave_discard_plan(), All);

        // 迟到响应：epoch 已变即按该响应 preview_id 清理；即使同目标已有 P2，
        // 仍返回旧 P1 的清理计划（控制器按 id 精确处理，P1 已被替换则 Nothing，不误删 P2）。
        assert_eq!(transfer_late_preview_discard(3, 3, 2, 10), None);
        assert_eq!(transfer_late_preview_discard(2, 3, 2, 10), Some((2, 10)));
        // P1(10) 与 P2(11) 清理计划各自带 id，不互相覆盖。
        assert_eq!(
            transfer_discard_plan(PageStep::TransferPreview, Some(2), Some(10)),
            Target {
                target_role_id: 2,
                preview_id: Some(10)
            }
        );
        assert_eq!(
            transfer_discard_plan(PageStep::TransferPreview, Some(2), Some(11)),
            Target {
                target_role_id: 2,
                preview_id: Some(11)
            }
        );

        // 多目标独立：A→B 与 A→C 的 pending/重查文案互不混用。
        let saved_b = transfer_banner_recheck_effect(
            TransferRecheckResult::Saved {
                target: "B".to_string(),
                count: 1,
            },
            TransferRecheckSide::Source,
            "A",
        );
        let saved_c = transfer_banner_recheck_effect(
            TransferRecheckResult::Saved {
                target: "C".to_string(),
                count: 1,
            },
            TransferRecheckSide::Source,
            "A",
        );
        assert_eq!(saved_b.announcement.as_deref(), Some("已交给B 1 条记忆"));
        assert_eq!(saved_c.announcement.as_deref(), Some("已交给C 1 条记忆"));
        let pending_b = transfer_banner_recheck_effect(
            TransferRecheckResult::StillPending {
                target: "B".to_string(),
                count: 1,
            },
            TransferRecheckSide::Source,
            "A",
        );
        let pending_c = transfer_banner_recheck_effect(
            TransferRecheckResult::StillPending {
                target: "C".to_string(),
                count: 1,
            },
            TransferRecheckSide::Source,
            "A",
        );
        assert_eq!(
            pending_b.text.as_deref(),
            Some("交给B的转交结果尚未确认（1 条）")
        );
        assert_eq!(
            pending_c.text.as_deref(),
            Some("交给C的转交结果尚未确认（1 条）")
        );
        assert_ne!(pending_b.text, pending_c.text);

        // retryable=false：动作不是 Retry，不提供旧预览重试。
        let non_retry = transfer_recheck_effect(
            TransferRecheckResult::NotSaved {
                target: "B".to_string(),
                retryable: false,
            },
            "A",
        );
        assert_eq!(non_retry.action, TransferRecheckAction::Reload);
        assert_ne!(non_retry.action, TransferRecheckAction::Retry);
        let retry = transfer_recheck_effect(
            TransferRecheckResult::NotSaved {
                target: "B".to_string(),
                retryable: true,
            },
            "A",
        );
        assert_eq!(retry.action, TransferRecheckAction::Retry);
    }
}
