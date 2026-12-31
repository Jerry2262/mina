//! 角色记忆页（#31）的纯状态决定与文案辅助：不依赖界面、平台或异步运行时。
//! 真实组件 `ui::memory::MemoryPage` 与主机单测共用这些判定；
//! 记忆读写、整理请求、提案与权威校验在控制器、记忆模块与原生层。
//! 记忆正文、提案与请求体只用于页面显示，不写入日志或诊断。

use super::memory::{
    derive_correction_title, past_time, validate_user_correction, MemoryError,
    UserCorrectionAction, MAX_MEMORY_TIME_CHARS,
};
use super::memory_organize::{turns_label, OrganizeComposition};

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackDecision {
    Ignore,
    ReturnToMain,
    Close,
}

/// 页内焦点目标：关闭纠正表单/整理确认或保存成功后回到原来的触发位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusTarget {
    OrganizeButton,
    RetryButton,
    EntryAction(String),
    CorrectedSection,
}

/// 纠正保存成功后的焦点：现在变了仍留在原条目（可再纠正/查看），
/// 记错了或不再记住的旧条目进入「已纠正」区。
pub fn focus_after_correction_saved(kind: CorrectionKind, entry_id: &str) -> FocusTarget {
    match kind {
        CorrectionKind::Changed => FocusTarget::EntryAction(entry_id.to_string()),
        CorrectionKind::Mistaken | CorrectionKind::Remove => FocusTarget::CorrectedSection,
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
            PageStep::Correct | PageStep::Confirm | PageStep::Proposal | PageStep::Progress => {
                BackDecision::ReturnToMain
            }
        }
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
                BackDecision::ReturnToMain
            );
            // 整理已受理期间：纠正面板/确认/提案先回记忆页，提案保留。
            assert_eq!(
                back_decision(step, false, false, true),
                BackDecision::ReturnToMain
            );
        }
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
            BackDecision::ReturnToMain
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
}
