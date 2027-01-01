//! 单对话模块装配：规则、协议、存储、控制器常驻；界面与 JNI 只在 Android 目标编译。

pub mod clear;
pub mod clear_ui;
pub mod context_selection;
pub mod controller;
pub mod conversation;
pub mod memory;
pub mod memory_extract;
pub mod memory_organize;
pub mod memory_store;
pub mod memory_transfer;
pub mod memory_ui;
pub mod profile_ui;
pub mod protocol;
pub mod requests;
pub mod settings_ui;
pub mod store;
pub mod transfer_store;

pub use self::clear::{
    ClearAction, ClearBlockReason, ClearOutcome, ClearResult, ClearScope, ClearScopeKind,
    ClearState,
};
pub use self::controller::{
    ChatSnapshot, MemoryAvailability, MemoryDetailOutcome, MemoryOrganizeFailure,
    MemoryOrganizePreview, MemoryOrganizePreviewOutcome, MemoryOrganizeStartOutcome,
    MemoryOrganizeStartRejection, MemoryProposalDiscardOutcome, MemoryProposalEntryView,
    MemoryProposalItemOp, MemoryProposalItemView, MemoryProposalOldEntry, MemoryProposalOutcome,
    MemoryProposalSaveOutcome, MemoryProposalSaveRejection, MemoryProposalView,
    MemoryRecheckOutcome, MemoryResolution, MemoryScopeToken, MemoryView, MemoryViewOutcome,
    MemoryWriteOutcome, MemoryWriteRejection, ProfileReadOutcome, ProfileSaveOutcome,
    ProfileSaveRejection, RecheckRolesOutcome, RetryOutcome, RetryRejection, RoleSaveOutcome,
    RoleSaveRejection, SendOutcome, SendRejection, SwitchOutcome, SwitchRejection,
    TransferCandidateView, TransferCandidatesOutcome, TransferConfirmOutcome,
    TransferConfirmRejection, TransferCopyView, TransferDiscardOutcome, TransferDuplicateView,
    TransferGroupView, TransferHopView, TransferOriginView, TransferPendingView, TransferPreview,
    TransferPreviewItemView, TransferPreviewOutcome, TransferPreviewRejection,
    TransferRecheckOutcome, TransferTargetView, TransferTargetsOutcome,
};
pub use self::memory::{
    MemoryEntry, MemoryEntrySummary, MemoryEntryView, MemoryError, MemoryKind, MemoryLinks,
    MemoryProposalDraft, MemoryScope, MemorySnapshot, MemorySource, MemorySourceKind, MemoryState,
    MemoryTopicView, ProposedEntry, SourceRef, UserCorrectionAction,
};
pub use self::memory_extract::{
    MemoryExtractionDetailView, MemoryExtractionList, MemoryExtractionListView,
    MemoryExtractionLog, MemoryExtractionRecordView, MemoryExtractionResult,
    MemoryExtractionSource, MemoryExtractionStage, MemoryExtractionSummary,
};
pub use self::memory_organize::{
    OrganizeComposition, OrganizeError, OrganizeParseError, OrganizePlan, OrganizeTurn,
};
pub use self::memory_store::{
    MemoryClearOutcome, MemoryCommit, MemoryLoad, MemoryStore, MemoryUnavailableReason,
};
pub use self::protocol::{
    Avatar, ProfileError, ProfileRead, ReasoningEffort, RoleSaveDraft, RoleSummary,
    SaveProfileError, SaveSettingsError, ServiceChoice, ServiceSummary, SettingsError,
    SettingsState, SettingsSummary,
};
pub use self::requests::{
    ContextBudget, RelatedHistory, RequestContent, RequestScopeToken, UnselectedItem,
};

/// 最近请求列表查询结果，带当前角色/时间线/清除代次令牌供界面丢弃旧查询。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestListView {
    pub token: RequestScopeToken,
    pub list: requests::RequestList,
}

/// 最近请求详情查询结果，带令牌与请求标识供界面匹配。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestDetailView {
    pub token: RequestScopeToken,
    pub id: u64,
    pub record: Option<requests::RequestRecord>,
}

/// 最近请求页的纯展示逻辑：轮次/尝试分组、参数与阶段文案。
/// 不依赖界面，可在主机直接测试；数据只来自 `requests` 的只读查询结果。
pub mod recent {
    use super::context_selection::{Omitted, Reason, Status};
    use super::conversation::{ErrorCode, PlannedMessage, Role, UnselectedReason, UnselectedTurns};
    use super::protocol::ReasoningEffort;
    use super::requests::{
        AttemptSequence, HandoverState, RequestContent, RequestList, RequestParams, RequestRecord,
        RequestResult, RequestSummary, SendStage, ServiceCategory, UnselectedItem,
        MAX_REQUESTS_PER_TIMELINE,
    };

    /// 当前选中的尝试；保留轮次与受理时固定的尝试序号，供记录不可用时继续显示。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Selection {
        pub turn_number: u64,
        pub request_id: u64,
        pub sequence: AttemptSequence,
    }

    /// 一个轮次及其按尝试顺序（从旧到新）排列的尝试摘要。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TurnGroup {
        pub turn_number: u64,
        pub snippet: Option<String>,
        pub attempts: Vec<RequestSummary>,
    }

    /// 同页尝试切换项；已选尝试不在列表时仍保留为不可用项。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AttemptOption {
        pub request_id: u64,
        pub turn_number: u64,
        pub sequence: AttemptSequence,
        pub selected: bool,
        pub available: bool,
        pub over_budget: bool,
    }

    /// 概览行与适用性说明；不包含基础地址或主机。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Overview {
        pub line: String,
        pub note: Option<&'static str>,
    }

    pub fn retention_text() -> String {
        format!("仅保留本次运行中最近 {MAX_REQUESTS_PER_TIMELINE} 次尝试")
    }

    /// 轮内尝试标签：受理时固定，淘汰不重排。
    pub fn attempt_label(sequence: AttemptSequence) -> String {
        match sequence {
            AttemptSequence::First => "首次".to_string(),
            AttemptSequence::Retry(n) => format!("重试 {n}"),
            AttemptSequence::RetryUnknown => "重试（序号无法确认）".to_string(),
        }
    }

    pub fn range_label(first: u64, last: u64) -> String {
        if first == last {
            format!("第 {first} 轮")
        } else {
            format!("第 {first}–{last} 轮")
        }
    }

    fn collapse_whitespace(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    pub fn turn_label(turn_number: u64, snippet: Option<&str>) -> String {
        match snippet
            .map(collapse_whitespace)
            .filter(|text| !text.is_empty())
        {
            Some(text) => format!("第 {turn_number} 轮 · {text}"),
            None => format!("第 {turn_number} 轮"),
        }
    }

    /// #26 共享档案来源的显示三态（未设置/已选入/未选入）；排除原因区分
    /// 预算不足与来源无法确认，不读取当前设置，只依据请求记录的实发内容。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ProfileSourceKind {
        NotSet,
        Included,
        ExcludedBudget,
        ExcludedUnverified,
    }

    pub fn profile_source(content: &RequestContent) -> ProfileSourceKind {
        if content.profile.is_some() {
            ProfileSourceKind::Included
        } else if content.profile_excluded {
            ProfileSourceKind::ExcludedBudget
        } else if content.unselected.iter().any(|item| {
            matches!(item.source, Omitted::Profile)
                && !matches!(item.reason, Reason::Budget | Reason::BudgetStop)
        }) {
            ProfileSourceKind::ExcludedUnverified
        } else {
            ProfileSourceKind::NotSet
        }
    }

    pub fn profile_source_label() -> &'static str {
        "共享档案（system）"
    }

    pub fn profile_excluded_reason() -> &'static str {
        "预算不足"
    }

    pub fn selection_for(summary: &RequestSummary) -> Selection {
        Selection {
            turn_number: summary.turn_number,
            request_id: summary.id.get(),
            sequence: summary.sequence,
        }
    }

    pub fn default_selection(list: &RequestList) -> Option<Selection> {
        list.entries.first().map(selection_for)
    }

    /// 空列表清空选择；已有选择保持不变（记录不可用也不自动改选）；否则选最新尝试。
    pub fn reconcile_selection(
        list: &RequestList,
        current: Option<Selection>,
    ) -> Option<Selection> {
        if list.entries.is_empty() {
            return None;
        }
        current.or_else(|| default_selection(list))
    }

    /// 按最近尝试倒序排列轮次；同轮尝试按受理顺序（从旧到新）排列。
    pub fn group_turns(list: &RequestList) -> Vec<TurnGroup> {
        let mut groups: Vec<TurnGroup> = Vec::new();
        for summary in &list.entries {
            if let Some(group) = groups
                .iter_mut()
                .find(|group| group.turn_number == summary.turn_number)
            {
                if group.snippet.is_none() {
                    group.snippet = summary.snippet.clone();
                }
                group.attempts.push(summary.clone());
            } else {
                groups.push(TurnGroup {
                    turn_number: summary.turn_number,
                    snippet: summary.snippet.clone(),
                    attempts: vec![summary.clone()],
                });
            }
        }
        for group in &mut groups {
            group.attempts.reverse();
        }
        groups
    }

    /// 选中轮次的尝试切换项；已选尝试缺失时作为不可用项保留在最前（最旧）且不自动改选。
    pub fn attempt_options(
        groups: &[TurnGroup],
        selection: Option<Selection>,
    ) -> Vec<AttemptOption> {
        let Some(selection) = selection else {
            return Vec::new();
        };
        let mut options = Vec::new();
        let mut selected_present = false;
        if let Some(group) = groups
            .iter()
            .find(|group| group.turn_number == selection.turn_number)
        {
            for summary in &group.attempts {
                let selected = summary.id.get() == selection.request_id;
                selected_present |= selected;
                options.push(AttemptOption {
                    request_id: summary.id.get(),
                    turn_number: summary.turn_number,
                    sequence: summary.sequence,
                    selected,
                    available: true,
                    over_budget: summary.over_budget,
                });
            }
        }
        if !selected_present {
            options.insert(
                0,
                AttemptOption {
                    request_id: selection.request_id,
                    turn_number: selection.turn_number,
                    sequence: selection.sequence,
                    selected: true,
                    available: false,
                    over_budget: false,
                },
            );
        }
        options
    }

    pub fn selected_turn_label(groups: &[TurnGroup], selection: Option<Selection>) -> String {
        let Some(selection) = selection else {
            return "选择轮次".to_string();
        };
        match groups
            .iter()
            .find(|group| group.turn_number == selection.turn_number)
        {
            Some(group) => turn_label(group.turn_number, group.snippet.as_deref()),
            None => turn_label(selection.turn_number, None),
        }
    }

    pub fn speaker_label(role: Role) -> &'static str {
        match role {
            Role::User => "你/user",
            Role::Assistant => "mina/assistant",
        }
    }

    pub struct HistoryTurn<'a> {
        pub turn_number: u64,
        pub messages: Vec<&'a PlannedMessage>,
    }

    pub fn history_turns(history: &[PlannedMessage]) -> Vec<HistoryTurn<'_>> {
        let mut turns: Vec<HistoryTurn<'_>> = Vec::new();
        for message in history {
            match turns.last_mut() {
                Some(last) if last.turn_number == message.turn_number => {
                    last.messages.push(message);
                }
                _ => turns.push(HistoryTurn {
                    turn_number: message.turn_number,
                    messages: vec![message],
                }),
            }
        }
        turns
    }

    fn merged_ranges(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for (first, last) in ranges {
            match merged.last_mut() {
                Some((_, previous_last)) if first <= previous_last.saturating_add(1) => {
                    *previous_last = (*previous_last).max(last);
                }
                _ => merged.push((first, last)),
            }
        }
        merged
    }

    fn ranges_label(ranges: Vec<(u64, u64)>) -> Option<String> {
        if ranges.is_empty() {
            return None;
        }
        Some(
            merged_ranges(ranges)
                .into_iter()
                .map(|(first, last)| range_label(first, last))
                .collect::<Vec<_>>()
                .join("、"),
        )
    }

    pub fn history_range(history: &[PlannedMessage]) -> Option<String> {
        ranges_label(
            history
                .iter()
                .map(|message| (message.turn_number, message.turn_number))
                .collect(),
        )
    }

    pub fn history_status(history: &[PlannedMessage]) -> String {
        history_range(history).unwrap_or_else(|| "无历史".to_string())
    }

    pub fn memory_source_status(content: &RequestContent) -> String {
        match content.memory_status {
            Status::Included => format!("已选入 {} 条", content.memory.len()),
            Status::Empty => "无记忆".to_string(),
            Status::NoMatch => "无匹配".to_string(),
            Status::Excluded => "未选入".to_string(),
            Status::MemoryUnavailable => "记忆不可用，更正关系无法核对".to_string(),
        }
    }

    pub fn history_source_status(content: &RequestContent) -> String {
        match content.history_status {
            Status::Included => ranges_label(
                content
                    .related_history
                    .iter()
                    .map(|entry| (entry.turn_number, entry.turn_number))
                    .collect(),
            )
            .unwrap_or_else(|| "无较早历史".to_string()),
            Status::Empty => "无较早历史".to_string(),
            Status::NoMatch => "无匹配".to_string(),
            Status::Excluded => "未选入".to_string(),
            Status::MemoryUnavailable => "记忆不可用，更正关系无法核对".to_string(),
        }
    }

    pub fn recent_source_status(content: &RequestContent) -> String {
        if !content.recent.is_empty() {
            return ranges_label(
                content
                    .recent
                    .iter()
                    .map(|message| (message.turn_number, message.turn_number))
                    .collect(),
            )
            .unwrap_or_else(|| "无".to_string());
        }
        if content
            .unselected
            .iter()
            .any(|item| matches!(item.source, Omitted::Recent { .. }))
        {
            "未选入".to_string()
        } else {
            "无".to_string()
        }
    }

    pub fn unselected_item_label(item: &UnselectedItem) -> String {
        match item.source {
            Omitted::Profile => "共享档案".to_string(),
            Omitted::Memory { count } => format!("角色记忆 {count} 条"),
            Omitted::History { turn } => format!("相关历史 第 {turn} 轮"),
            Omitted::Recent { first, last } => format!("近期对话 {}", range_label(first, last)),
        }
    }

    pub fn unselected_reason(source: Omitted, reason: Reason) -> &'static str {
        match (source, reason) {
            (_, Reason::Budget) => "预算不足",
            (_, Reason::BudgetStop) => "超出预算，停止选取",
            (_, Reason::Unverified) => "来源无法确认",
            (_, Reason::Corrected) => "已更正/被取代",
            (_, Reason::Removed) => "已移除（不再记住）",
            (_, Reason::Conflict) => "含已更正/不再记住内容未带入",
            (_, Reason::IncompleteReply) => "未获完整回复，失败残文不收录",
            (_, Reason::NotChecked) => "未再检查",
        }
    }

    pub fn has_budget_omission(content: &RequestContent) -> bool {
        content.over_budget
            || content
                .unselected
                .iter()
                .any(|item| matches!(item.reason, Reason::Budget | Reason::BudgetStop))
    }

    pub fn budget_summary(content: &RequestContent) -> String {
        format!(
            "上限 {} 字 · 已用 {} 字 · 剩余 {} 字 · 角色设定另计",
            content.budget.limit, content.budget.used, content.budget.remaining
        )
    }

    pub fn budget_omission_marker() -> &'static str {
        "有内容未带入"
    }

    pub fn unselected_reason_text(reason: UnselectedReason) -> &'static str {
        match reason {
            UnselectedReason::IncompleteReply => "未获完整回复，跳过并继续向前",
            UnselectedReason::BudgetStop => "超出预算，停止选取",
            UnselectedReason::NotChecked => "未再检查",
        }
    }

    pub fn unselected_range(unselected: &[UnselectedTurns]) -> Option<String> {
        ranges_label(
            unselected
                .iter()
                .map(|entry| (entry.first_turn, entry.last_turn))
                .collect(),
        )
    }

    pub fn unselected_status(unselected: &[UnselectedTurns]) -> String {
        unselected_range(unselected).unwrap_or_else(|| "无".to_string())
    }

    fn effort_label(effort: ReasoningEffort) -> &'static str {
        match effort {
            ReasoningEffort::Low => "低",
            ReasoningEffort::High => "高",
            ReasoningEffort::Max => "最高",
        }
    }

    pub fn reasoning_text(params: &RequestParams) -> String {
        if params.model.trim().is_empty() {
            return "无法确认".to_string();
        }
        match params.reasoning_effort {
            Some(effort) => format!("思考{}（{}）", effort_label(effort), effort.as_str()),
            None if params.reasoning_applicable() => "思考默认（未传参数）".to_string(),
            None => "思考不适用（未传参数）".to_string(),
        }
    }

    pub fn overview(params: &RequestParams) -> Overview {
        let model = if params.model.trim().is_empty() {
            "无法确认".to_string()
        } else {
            params.model.trim().to_string()
        };
        let service = match params.service {
            ServiceCategory::Official => "官方",
            ServiceCategory::Custom => "自定义",
        };
        let stream = if params.stream {
            "流式开"
        } else {
            "流式关"
        };
        let reasoning = reasoning_text(params);
        let line = format!("{model} · {stream} · {reasoning} · {service}");
        let note = if params.model.trim().is_empty() {
            None
        } else if params.reasoning_effort.is_none() && !params.reasoning_applicable() {
            Some("仅官方服务 + deepseek-flash 适用")
        } else {
            None
        };
        Overview { line, note }
    }

    /// 尚未交接且已有组成内容时只作预览；不标为已发出。
    pub fn is_preview(record: &RequestRecord) -> bool {
        record.handover == HandoverState::NotHanded && record.content.is_some()
    }

    /// 发送阶段主文案与补充证据说明；按最强可证实状态显示，不并列矛盾状态。
    pub fn stage_text(record: &RequestRecord) -> (&'static str, Option<&'static str>) {
        match record.send_stage() {
            SendStage::Preparing => ("准备中", None),
            SendStage::Sending => ("发送中", Some("未确认写出")),
            SendStage::NotSent => ("未发出", None),
            SendStage::Written => ("已写出", Some("未确认收到响应")),
            SendStage::ResponseReceived => {
                if record.written {
                    ("收到响应", Some("已写出"))
                } else {
                    ("收到响应", Some("已写出无法确认"))
                }
            }
            SendStage::Unknown => ("是否发出无法确认", Some("无法确认完整写出")),
        }
    }

    /// 回复栏结果：等待、成功、被拒绝、中断或失败；与发送阶段独立。
    pub fn reply_text(record: &RequestRecord) -> &'static str {
        match record.result {
            None => "等待",
            Some(RequestResult::Succeeded) => "成功",
            Some(RequestResult::Failed(code)) => match code {
                ErrorCode::Rejected
                | ErrorCode::Auth
                | ErrorCode::RateLimited
                | ErrorCode::Filtered
                | ErrorCode::Busy
                | ErrorCode::Config
                | ErrorCode::NotConfigured => "被拒绝",
                ErrorCode::Network
                | ErrorCode::Timeout
                | ErrorCode::Interrupted
                | ErrorCode::Truncated => "中断",
                _ => "失败",
            },
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::chat::context_selection::{Omitted, Reason, Status};
        use crate::chat::conversation::{ErrorCode, PlannedMessage, Role, UnselectedReason};
        use crate::chat::protocol::ReasoningEffort;
        use crate::chat::requests::{
            AttemptSequence, ContextBudget, HandoverState, RelatedHistory, RequestContent,
            RequestId, RequestParams, RequestRecord, RequestResult, RequestSummary, SendStage,
            ServiceCategory, UnselectedItem,
        };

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

        fn summary(
            id: u64,
            turn: u64,
            sequence: AttemptSequence,
            snippet: Option<&str>,
        ) -> RequestSummary {
            RequestSummary {
                id: RequestId::new(id),
                version: 1,
                turn_number: turn,
                sequence,
                snippet: snippet.map(str::to_string),
                stage: SendStage::ResponseReceived,
                result: None,
                over_budget: false,
            }
        }

        fn content() -> RequestContent {
            RequestContent {
                system: Some("先问我一句。".to_string()),
                profile: None,
                profile_excluded: false,
                memory: Vec::new(),
                memory_status: Status::Empty,
                related_history: Vec::new(),
                history_status: Status::Empty,
                recent: Vec::new(),
                current_input: PlannedMessage {
                    role: Role::User,
                    content: "那明天呢？".to_string(),
                    turn_number: 6,
                },
                unselected: Vec::new(),
                budget: ContextBudget {
                    limit: 6000,
                    used: 0,
                    remaining: 6000,
                },
                over_budget: false,
            }
        }

        fn base_record() -> RequestRecord {
            RequestRecord {
                id: RequestId::new(1),
                turn_number: 6,
                attempt_id: 1,
                sequence: AttemptSequence::First,
                accepted_order: 1,
                params: params("deepseek-flash", ServiceCategory::Official, true, None),
                content: None,
                body: None,
                handover: HandoverState::NotHanded,
                pre_write_rejected: false,
                written: false,
                response_received: false,
                result: None,
                version: 1,
            }
        }

        fn message(role: Role, text: &str, turn_number: u64) -> PlannedMessage {
            PlannedMessage {
                role,
                content: text.to_string(),
                turn_number,
            }
        }

        #[test]
        fn attempt_labels_are_fixed() {
            assert_eq!(attempt_label(AttemptSequence::First), "首次");
            assert_eq!(attempt_label(AttemptSequence::Retry(1)), "重试 1");
            assert_eq!(attempt_label(AttemptSequence::Retry(2)), "重试 2");
            assert_eq!(
                attempt_label(AttemptSequence::RetryUnknown),
                "重试（序号无法确认）"
            );
        }

        #[test]
        fn turn_and_range_labels() {
            assert_eq!(range_label(4, 4), "第 4 轮");
            assert_eq!(range_label(4, 5), "第 4–5 轮");
            assert_eq!(turn_label(6, Some("那明天呢？")), "第 6 轮 · 那明天呢？");
            assert_eq!(
                turn_label(6, Some("  那明天呢？\n ")),
                "第 6 轮 · 那明天呢？"
            );
            assert_eq!(turn_label(6, None), "第 6 轮");
            assert_eq!(turn_label(6, Some("   ")), "第 6 轮");
        }

        #[test]
        fn turns_are_recent_first_and_attempts_oldest_first() {
            let list = RequestList {
                has_evicted: true,
                entries: vec![
                    summary(4, 6, AttemptSequence::Retry(1), Some("那明天呢？")),
                    summary(3, 6, AttemptSequence::First, Some("那明天呢？")),
                    summary(2, 5, AttemptSequence::First, Some("今晚散步，去哪儿好？")),
                    summary(1, 4, AttemptSequence::First, Some("再去河边看看？")),
                ],
            };
            let groups = group_turns(&list);
            assert_eq!(
                groups
                    .iter()
                    .map(|group| group.turn_number)
                    .collect::<Vec<_>>(),
                vec![6, 5, 4]
            );
            assert_eq!(
                groups[0]
                    .attempts
                    .iter()
                    .map(|attempt| attempt.id.get())
                    .collect::<Vec<_>>(),
                vec![3, 4]
            );
            assert_eq!(
                groups[0]
                    .attempts
                    .iter()
                    .map(|attempt| attempt_label(attempt.sequence))
                    .collect::<Vec<_>>(),
                vec!["首次", "重试 1"]
            );
            assert_eq!(groups[0].snippet.as_deref(), Some("那明天呢？"));
            assert_eq!(groups[1].attempts.len(), 1);
        }

        #[test]
        fn selection_defaults_to_latest_and_keeps_existing() {
            let list = RequestList {
                has_evicted: false,
                entries: vec![
                    summary(4, 6, AttemptSequence::Retry(1), Some("那明天呢？")),
                    summary(2, 5, AttemptSequence::First, Some("今晚散步，去哪儿好？")),
                ],
            };
            let latest = default_selection(&list).unwrap();
            assert_eq!(
                latest,
                Selection {
                    turn_number: 6,
                    request_id: 4,
                    sequence: AttemptSequence::Retry(1),
                }
            );
            assert_eq!(reconcile_selection(&list, None), Some(latest));
            let stale = Selection {
                turn_number: 1,
                request_id: 99,
                sequence: AttemptSequence::First,
            };
            assert_eq!(reconcile_selection(&list, Some(stale)), Some(stale));
            let empty = RequestList {
                has_evicted: false,
                entries: Vec::new(),
            };
            assert_eq!(reconcile_selection(&empty, Some(stale)), None);
        }

        #[test]
        fn attempt_options_keep_unavailable_selection() {
            let list = RequestList {
                has_evicted: true,
                entries: vec![
                    summary(4, 6, AttemptSequence::Retry(1), Some("那明天呢？")),
                    summary(3, 6, AttemptSequence::First, Some("那明天呢？")),
                    summary(2, 5, AttemptSequence::First, Some("今晚散步，去哪儿好？")),
                ],
            };
            let groups = group_turns(&list);
            let options = attempt_options(
                &groups,
                Some(Selection {
                    turn_number: 6,
                    request_id: 3,
                    sequence: AttemptSequence::First,
                }),
            );
            assert_eq!(options.len(), 2);
            assert_eq!(options[0].request_id, 3);
            assert!(options[0].selected && options[0].available);
            assert_eq!(options[1].request_id, 4);
            assert!(!options[1].selected && options[1].available);

            let missing = Selection {
                turn_number: 6,
                request_id: 99,
                sequence: AttemptSequence::Retry(2),
            };
            let options = attempt_options(&groups, Some(missing));
            assert_eq!(options.len(), 3);
            assert_eq!(options[0].request_id, 99);
            assert!(options[0].selected && !options[0].available);
            assert_eq!(options[0].sequence, AttemptSequence::Retry(2));
            assert_eq!(options[1].request_id, 3);
            assert_eq!(options[2].request_id, 4);

            let missing_turn = Selection {
                turn_number: 9,
                request_id: 100,
                sequence: AttemptSequence::RetryUnknown,
            };
            let options = attempt_options(&groups, Some(missing_turn));
            assert_eq!(options.len(), 1);
            assert_eq!(options[0].request_id, 100);
            assert!(options[0].selected && !options[0].available);
            assert!(attempt_options(&groups, None).is_empty());
        }

        #[test]
        fn selected_turn_label_uses_snippet_or_number() {
            let list = RequestList {
                has_evicted: false,
                entries: vec![
                    summary(4, 6, AttemptSequence::Retry(1), Some("那明天呢？")),
                    summary(3, 6, AttemptSequence::First, Some("那明天呢？")),
                ],
            };
            let groups = group_turns(&list);
            assert_eq!(
                selected_turn_label(
                    &groups,
                    Some(Selection {
                        turn_number: 6,
                        request_id: 4,
                        sequence: AttemptSequence::Retry(1),
                    })
                ),
                "第 6 轮 · 那明天呢？"
            );
            assert_eq!(
                selected_turn_label(
                    &groups,
                    Some(Selection {
                        turn_number: 9,
                        request_id: 100,
                        sequence: AttemptSequence::First,
                    })
                ),
                "第 9 轮"
            );
            assert_eq!(selected_turn_label(&groups, None), "选择轮次");
        }

        #[test]
        fn overview_shows_model_service_stream_and_reasoning() {
            let official = overview(&params(
                "deepseek-flash",
                ServiceCategory::Official,
                true,
                None,
            ));
            assert_eq!(
                official.line,
                "deepseek-flash · 流式开 · 思考默认（未传参数） · 官方"
            );
            assert_eq!(official.note, None);

            let high = overview(&params(
                "deepseek-flash",
                ServiceCategory::Official,
                true,
                Some(ReasoningEffort::High),
            ));
            assert_eq!(high.line, "deepseek-flash · 流式开 · 思考高（high） · 官方");
            assert_eq!(high.note, None);

            let low = overview(&params(
                "deepseek-flash",
                ServiceCategory::Official,
                false,
                Some(ReasoningEffort::Low),
            ));
            assert_eq!(low.line, "deepseek-flash · 流式关 · 思考低（low） · 官方");

            let max = overview(&params(
                "deepseek-flash",
                ServiceCategory::Official,
                true,
                Some(ReasoningEffort::Max),
            ));
            assert_eq!(max.line, "deepseek-flash · 流式开 · 思考最高（max） · 官方");

            let custom = overview(&params(
                "deepseek-flash",
                ServiceCategory::Custom,
                true,
                None,
            ));
            assert_eq!(
                custom.line,
                "deepseek-flash · 流式开 · 思考不适用（未传参数） · 自定义"
            );
            assert_eq!(custom.note, Some("仅官方服务 + deepseek-flash 适用"));

            let other_model = overview(&params(
                "deepseek-chat",
                ServiceCategory::Official,
                true,
                None,
            ));
            assert_eq!(
                other_model.line,
                "deepseek-chat · 流式开 · 思考不适用（未传参数） · 官方"
            );
            assert_eq!(other_model.note, Some("仅官方服务 + deepseek-flash 适用"));

            let unknown = overview(&params("", ServiceCategory::Official, true, None));
            assert_eq!(unknown.line, "无法确认 · 流式开 · 无法确认 · 官方");
            assert_eq!(unknown.note, None);
        }

        #[test]
        fn stage_text_follows_strongest_evidence() {
            let mut record = base_record();
            assert_eq!(stage_text(&record), ("准备中", None));
            assert!(!is_preview(&record));
            record.content = Some(content());
            assert!(is_preview(&record));
            record.handover = HandoverState::Handed;
            assert_eq!(stage_text(&record), ("发送中", Some("未确认写出")));
            assert!(!is_preview(&record));
            record.written = true;
            assert_eq!(stage_text(&record), ("已写出", Some("未确认收到响应")));
            record.response_received = true;
            assert_eq!(stage_text(&record), ("收到响应", Some("已写出")));
            record.response_received = false;
            record.written = false;
            record.result = Some(RequestResult::Succeeded);
            assert_eq!(stage_text(&record), ("收到响应", Some("已写出无法确认")));

            let mut record = base_record();
            record.handover = HandoverState::Handed;
            record.result = Some(RequestResult::Failed(ErrorCode::Network));
            assert_eq!(
                stage_text(&record),
                ("是否发出无法确认", Some("无法确认完整写出"))
            );

            let mut record = base_record();
            record.result = Some(RequestResult::Failed(ErrorCode::Internal));
            assert_eq!(stage_text(&record), ("未发出", None));
            record.content = Some(content());
            assert!(is_preview(&record));

            let mut record = base_record();
            record.content = Some(content());
            record.handover = HandoverState::Handed;
            record.pre_write_rejected = true;
            assert_eq!(stage_text(&record), ("未发出", None));
            assert!(!is_preview(&record));

            let mut record = base_record();
            record.handover = HandoverState::Handed;
            record.result = Some(RequestResult::Failed(ErrorCode::Busy));
            assert_eq!(stage_text(&record), ("未发出", None));

            let mut record = base_record();
            record.handover = HandoverState::Handed;
            record.result = Some(RequestResult::Failed(ErrorCode::Rejected));
            assert_eq!(stage_text(&record), ("收到响应", Some("已写出无法确认")));
        }

        #[test]
        fn reply_text_maps_results() {
            let mut record = base_record();
            assert_eq!(reply_text(&record), "等待");
            record.result = Some(RequestResult::Succeeded);
            assert_eq!(reply_text(&record), "成功");
            for code in [
                ErrorCode::Rejected,
                ErrorCode::Auth,
                ErrorCode::RateLimited,
                ErrorCode::Filtered,
                ErrorCode::Busy,
                ErrorCode::Config,
                ErrorCode::NotConfigured,
            ] {
                record.result = Some(RequestResult::Failed(code));
                assert_eq!(reply_text(&record), "被拒绝", "{code:?}");
            }
            for code in [
                ErrorCode::Network,
                ErrorCode::Timeout,
                ErrorCode::Interrupted,
                ErrorCode::Truncated,
            ] {
                record.result = Some(RequestResult::Failed(code));
                assert_eq!(reply_text(&record), "中断", "{code:?}");
            }
            for code in [
                ErrorCode::NotFound,
                ErrorCode::Server,
                ErrorCode::Redirect,
                ErrorCode::TooLarge,
                ErrorCode::InvalidResponse,
                ErrorCode::Storage,
                ErrorCode::Internal,
            ] {
                record.result = Some(RequestResult::Failed(code));
                assert_eq!(reply_text(&record), "失败", "{code:?}");
            }
        }

        #[test]
        fn history_turns_and_status() {
            let history = vec![
                message(Role::User, "u4", 4),
                message(Role::Assistant, "a4", 4),
                message(Role::User, "u5", 5),
                message(Role::Assistant, "a5", 5),
            ];
            let turns = history_turns(&history);
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[0].turn_number, 4);
            assert_eq!(turns[0].messages.len(), 2);
            assert_eq!(turns[0].messages[0].content, "u4");
            assert_eq!(turns[0].messages[1].role, Role::Assistant);
            assert_eq!(turns[1].turn_number, 5);
            assert_eq!(history_status(&history), "第 4–5 轮");
            assert_eq!(history_status(&[message(Role::User, "u6", 6)]), "第 6 轮");
            assert_eq!(
                history_status(&[
                    message(Role::User, "u2", 2),
                    message(Role::User, "u4", 4),
                    message(Role::Assistant, "a4", 4),
                    message(Role::User, "u5", 5),
                ]),
                "第 2 轮、第 4–5 轮"
            );
            assert_eq!(history_status(&[]), "无历史");
            assert_eq!(speaker_label(Role::User), "你/user");
            assert_eq!(speaker_label(Role::Assistant), "mina/assistant");
        }

        #[test]
        fn unselected_ranges_and_reasons() {
            let unselected = vec![
                UnselectedTurns {
                    first_turn: 3,
                    last_turn: 3,
                    reason: UnselectedReason::BudgetStop,
                },
                UnselectedTurns {
                    first_turn: 1,
                    last_turn: 2,
                    reason: UnselectedReason::NotChecked,
                },
            ];
            assert_eq!(unselected_range(&unselected).as_deref(), Some("第 1–3 轮"));
            assert_eq!(unselected_status(&unselected), "第 1–3 轮");
            assert_eq!(unselected_status(&[]), "无");
            let non_contiguous = vec![
                UnselectedTurns {
                    first_turn: 4,
                    last_turn: 4,
                    reason: UnselectedReason::IncompleteReply,
                },
                UnselectedTurns {
                    first_turn: 1,
                    last_turn: 2,
                    reason: UnselectedReason::NotChecked,
                },
            ];
            assert_eq!(
                unselected_range(&non_contiguous).as_deref(),
                Some("第 1–2 轮、第 4 轮")
            );
            assert_eq!(
                unselected_reason_text(UnselectedReason::IncompleteReply),
                "未获完整回复，跳过并继续向前"
            );
            assert_eq!(
                unselected_reason_text(UnselectedReason::BudgetStop),
                "超出预算，停止选取"
            );
            assert_eq!(
                unselected_reason_text(UnselectedReason::NotChecked),
                "未再检查"
            );
        }

        #[test]
        fn retention_text_uses_limit() {
            assert_eq!(retention_text(), "仅保留本次运行中最近 10 次尝试");
        }

        #[test]
        fn profile_source_distinguishes_not_set_included_and_excluded() {
            assert_eq!(profile_source(&content()), ProfileSourceKind::NotSet);
            let mut included = content();
            included.profile = Some("档案正文".to_string());
            assert_eq!(profile_source(&included), ProfileSourceKind::Included);
            let mut excluded = content();
            excluded.profile = None;
            excluded.profile_excluded = true;
            assert_eq!(profile_source(&excluded), ProfileSourceKind::ExcludedBudget);
            assert_eq!(profile_source_label(), "共享档案（system）");
            assert_eq!(profile_excluded_reason(), "预算不足");
            assert_eq!(
                unselected_reason(Omitted::Profile, Reason::Unverified),
                "来源无法确认"
            );
            assert!(!format!("{excluded:?}").contains("档案正文"));

            // invalid/超限档案：profile=None 且 profile_excluded=false，
            // 但 omitted 中有 (Profile, Unverified)，不得误判为 NotSet。
            let mut invalid = content();
            invalid.profile = None;
            invalid.profile_excluded = false;
            invalid.unselected = vec![UnselectedItem {
                source: Omitted::Profile,
                reason: Reason::Unverified,
            }];
            assert_eq!(
                profile_source(&invalid),
                ProfileSourceKind::ExcludedUnverified
            );
            assert_ne!(profile_source(&invalid), ProfileSourceKind::NotSet);
            assert!(!format!("{invalid:?}").contains("档案正文"));
        }

        #[test]
        fn memory_history_and_recent_source_statuses() {
            let mut c = content();
            c.memory = vec!["记忆一".to_string(), "记忆二".to_string()];
            c.memory_status = Status::Included;
            assert_eq!(memory_source_status(&c), "已选入 2 条");
            for (status, expected) in [
                (Status::Empty, "无记忆"),
                (Status::NoMatch, "无匹配"),
                (Status::Excluded, "未选入"),
                (Status::MemoryUnavailable, "记忆不可用，更正关系无法核对"),
            ] {
                c.memory_status = status;
                assert_eq!(memory_source_status(&c), expected);
            }

            c.related_history = vec![
                RelatedHistory {
                    turn_number: 1,
                    quote: "旧原文一".to_string(),
                },
                RelatedHistory {
                    turn_number: 3,
                    quote: "旧原文三".to_string(),
                },
            ];
            c.history_status = Status::Included;
            assert_eq!(history_source_status(&c), "第 1 轮、第 3 轮");
            for (status, expected) in [
                (Status::Empty, "无较早历史"),
                (Status::NoMatch, "无匹配"),
                (Status::Excluded, "未选入"),
                (Status::MemoryUnavailable, "记忆不可用，更正关系无法核对"),
            ] {
                c.history_status = status;
                assert_eq!(history_source_status(&c), expected);
            }

            c.recent = vec![
                message(Role::User, "u4", 4),
                message(Role::Assistant, "a4", 4),
                message(Role::User, "u5", 5),
            ];
            assert_eq!(recent_source_status(&c), "第 4–5 轮");
            c.recent.clear();
            assert_eq!(recent_source_status(&c), "无");
            c.unselected = vec![UnselectedItem {
                source: Omitted::Recent { first: 2, last: 3 },
                reason: Reason::BudgetStop,
            }];
            assert_eq!(recent_source_status(&c), "未选入");
        }

        #[test]
        fn unselected_labels_reasons_budget_helpers_and_attempt_marker() {
            let items = [
                (
                    UnselectedItem {
                        source: Omitted::Profile,
                        reason: Reason::Budget,
                    },
                    "共享档案",
                ),
                (
                    UnselectedItem {
                        source: Omitted::Memory { count: 2 },
                        reason: Reason::Budget,
                    },
                    "角色记忆 2 条",
                ),
                (
                    UnselectedItem {
                        source: Omitted::History { turn: 3 },
                        reason: Reason::Budget,
                    },
                    "相关历史 第 3 轮",
                ),
                (
                    UnselectedItem {
                        source: Omitted::Recent { first: 1, last: 2 },
                        reason: Reason::Budget,
                    },
                    "近期对话 第 1–2 轮",
                ),
            ];
            for (item, label) in &items {
                assert_eq!(unselected_item_label(item), *label);
            }
            assert_eq!(
                unselected_reason(Omitted::Profile, Reason::Budget),
                "预算不足"
            );
            assert_eq!(
                unselected_reason(Omitted::Recent { first: 1, last: 1 }, Reason::BudgetStop),
                "超出预算，停止选取"
            );
            assert_eq!(
                unselected_reason(Omitted::Memory { count: 1 }, Reason::Unverified),
                "来源无法确认"
            );
            assert_eq!(
                unselected_reason(Omitted::History { turn: 1 }, Reason::Corrected),
                "已更正/被取代"
            );
            assert_eq!(
                unselected_reason(Omitted::Memory { count: 1 }, Reason::Removed),
                "已移除（不再记住）"
            );
            assert_eq!(
                unselected_reason(Omitted::Recent { first: 1, last: 1 }, Reason::Conflict),
                "含已更正/不再记住内容未带入"
            );
            assert_eq!(
                unselected_reason(
                    Omitted::Recent { first: 1, last: 1 },
                    Reason::IncompleteReply
                ),
                "未获完整回复，失败残文不收录"
            );
            assert_eq!(
                unselected_reason(Omitted::Recent { first: 1, last: 1 }, Reason::NotChecked),
                "未再检查"
            );

            let mut c = content();
            c.budget = ContextBudget {
                limit: 6000,
                used: 1234,
                remaining: 4766,
            };
            assert_eq!(
                budget_summary(&c),
                "上限 6000 字 · 已用 1234 字 · 剩余 4766 字 · 角色设定另计"
            );
            assert_eq!(budget_omission_marker(), "有内容未带入");
            assert!(!has_budget_omission(&c));
            c.unselected = vec![UnselectedItem {
                source: Omitted::Memory { count: 1 },
                reason: Reason::Corrected,
            }];
            assert!(!has_budget_omission(&c));
            c.unselected.push(UnselectedItem {
                source: Omitted::Recent { first: 1, last: 1 },
                reason: Reason::Budget,
            });
            assert!(has_budget_omission(&c));
            c.over_budget = true;
            assert!(has_budget_omission(&c));

            let mut first = summary(10, 2, AttemptSequence::First, Some("q1"));
            first.over_budget = true;
            let second = summary(11, 2, AttemptSequence::Retry(1), Some("q1"));
            let list = RequestList {
                has_evicted: false,
                entries: vec![second, first],
            };
            let groups = group_turns(&list);
            let selection = default_selection(&list).unwrap();
            let options = attempt_options(&groups, Some(selection));
            assert_eq!(options.len(), 2);
            assert!(options[0].over_budget);
            assert!(!options[1].over_budget);
            let missing = Selection {
                turn_number: 2,
                request_id: 99,
                sequence: AttemptSequence::Retry(2),
            };
            let options = attempt_options(&groups, Some(missing));
            assert_eq!(options.len(), 3);
            assert!(!options[0].available);
            assert!(!options[0].over_budget);
        }
    }
}

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod ui;

#[cfg(target_os = "android")]
pub use ui::{ChatPage, MemoryPage, ProfilePage, RecentRequestsPage, SettingsPage};

#[cfg(target_os = "android")]
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(target_os = "android")]
use tokio::sync::{mpsc, oneshot};

#[cfg(target_os = "android")]
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

#[cfg(target_os = "android")]
use self::clear::ClearStep;
#[cfg(target_os = "android")]
use self::controller::{ChatController, SwitchStep};
#[cfg(target_os = "android")]
use self::requests::RequestId;
#[cfg(target_os = "android")]
use self::store::Store;

#[cfg(target_os = "android")]
enum Command {
    Send {
        text: String,
        role_id: u64,
        timeline_generation: u64,
        clear_generation: u64,
        reply: oneshot::Sender<SendOutcome>,
    },
    Retry {
        role_id: u64,
        timeline_generation: u64,
        clear_generation: u64,
        reply: oneshot::Sender<RetryOutcome>,
    },
    SwitchRole {
        target: u64,
        timeline_generation: u64,
        clear_generation: u64,
        reply: oneshot::Sender<SwitchOutcome>,
    },
    RecheckRoles {
        reply: oneshot::Sender<RecheckRolesOutcome>,
    },
    SaveRole {
        draft: RoleSaveDraft,
        reply: oneshot::Sender<RoleSaveOutcome>,
    },
    Profile {
        reply: oneshot::Sender<ProfileReadOutcome>,
    },
    SaveProfile {
        text: String,
        reply: oneshot::Sender<ProfileSaveOutcome>,
    },
    MemoryView {
        token: MemoryScopeToken,
        reply: oneshot::Sender<MemoryViewOutcome>,
    },
    MemoryDetail {
        token: MemoryScopeToken,
        ids: Vec<String>,
        reply: oneshot::Sender<MemoryDetailOutcome>,
    },
    MemoryCorrect {
        token: MemoryScopeToken,
        entry_id: String,
        action: UserCorrectionAction,
        new_text: Option<String>,
        end_time: Option<String>,
        reply: oneshot::Sender<MemoryWriteOutcome>,
    },
    MemoryRecheck {
        token: MemoryScopeToken,
        reply: oneshot::Sender<MemoryRecheckOutcome>,
    },
    MemoryOrganizePreview {
        token: MemoryScopeToken,
        reply: oneshot::Sender<MemoryOrganizePreviewOutcome>,
    },
    MemoryOrganizeStart {
        token: MemoryScopeToken,
        preview_id: u64,
        reply: oneshot::Sender<MemoryOrganizeStartOutcome>,
    },
    MemoryProposal {
        token: MemoryScopeToken,
        reply: oneshot::Sender<MemoryProposalOutcome>,
    },
    MemoryProposalSave {
        token: MemoryScopeToken,
        selected: Vec<usize>,
        reply: oneshot::Sender<MemoryProposalSaveOutcome>,
    },
    MemoryProposalDiscard {
        token: MemoryScopeToken,
        reply: oneshot::Sender<MemoryProposalDiscardOutcome>,
    },
    MemoryTransferCandidates {
        token: MemoryScopeToken,
        reply: oneshot::Sender<TransferCandidatesOutcome>,
    },
    MemoryTransferTargets {
        token: MemoryScopeToken,
        entry_ids: Vec<String>,
        reply: oneshot::Sender<TransferTargetsOutcome>,
    },
    MemoryTransferPreview {
        token: MemoryScopeToken,
        entry_ids: Vec<String>,
        target_role_id: u64,
        reply: oneshot::Sender<TransferPreviewOutcome>,
    },
    MemoryTransferConfirm {
        token: MemoryScopeToken,
        preview_id: u64,
        reply: oneshot::Sender<TransferConfirmOutcome>,
    },
    MemoryTransferRecheck {
        token: MemoryScopeToken,
        target_role_id: u64,
        reply: oneshot::Sender<TransferRecheckOutcome>,
    },
    MemoryTransferDiscard {
        token: MemoryScopeToken,
        target_role_id: Option<u64>,
        preview_id: Option<u64>,
        reply: oneshot::Sender<TransferDiscardOutcome>,
    },
    MemoryExtractionList {
        token: RequestScopeToken,
        reply: oneshot::Sender<MemoryExtractionListView>,
    },
    MemoryExtractionDetail {
        id: u64,
        token: RequestScopeToken,
        reply: oneshot::Sender<MemoryExtractionDetailView>,
    },
    Clear {
        action: ClearAction,
        scope_kind: ClearScopeKind,
        role_id: u64,
        timeline_generation: u64,
        clear_generation: u64,
        reply: oneshot::Sender<ClearOutcome>,
    },
    StreamData {
        request_id: u64,
        data: String,
    },
    FlushStream {
        request_id: u64,
    },
    Result {
        request_id: u64,
        result_json: String,
    },
    Stage {
        request_id: u64,
        stage: String,
    },
    Expire {
        request_id: u64,
    },
    RequestList {
        token: RequestScopeToken,
        reply: oneshot::Sender<RequestListView>,
    },
    RequestDetail {
        id: u64,
        token: RequestScopeToken,
        reply: oneshot::Sender<RequestDetailView>,
    },
}

/// 快照订阅枢纽：保留最新快照并广播给所有当前订阅者。
/// 新订阅立即获得当前快照；页面重建后重新订阅不会丢失初始或当前状态。
#[cfg(target_os = "android")]
#[derive(Default)]
struct SnapshotHub {
    latest: Option<ChatSnapshot>,
    subscribers: Vec<mpsc::UnboundedSender<ChatSnapshot>>,
}

#[cfg(target_os = "android")]
impl SnapshotHub {
    fn publish(&mut self, snapshot: ChatSnapshot) {
        self.latest = Some(snapshot.clone());
        self.subscribers
            .retain(|sender| sender.send(snapshot.clone()).is_ok());
    }

    fn subscribe(&mut self) -> mpsc::UnboundedReceiver<ChatSnapshot> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.subscribers.retain(|sender| !sender.is_closed());
        if let Some(latest) = &self.latest {
            let _ = sender.send(latest.clone());
        }
        self.subscribers.push(sender);
        receiver
    }
}

#[cfg(target_os = "android")]
struct Runtime {
    cmd_tx: mpsc::UnboundedSender<Command>,
    hub: Arc<Mutex<SnapshotHub>>,
}

#[cfg(target_os = "android")]
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// 首次进入对话页时启动进程内工作线程并读取本机对话与配置；只启动一次。
/// 冷启动直接进入对话主界面，因此启动时会读取本机配置摘要（不发起网络请求）。
#[cfg(target_os = "android")]
fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let hub = Arc::new(Mutex::new(SnapshotHub::default()));
        let worker_hub = hub.clone();
        let worker_cmd_tx = cmd_tx.clone();
        let store = Store::new(crate::platform::no_backup_dir().join("chat"));
        let _ = std::thread::Builder::new()
            .name("mina-chat".to_string())
            .spawn(move || worker_loop(store, cmd_rx, worker_hub, worker_cmd_tx));
        Runtime { cmd_tx, hub }
    })
}

/// 注册新的快照订阅；可重复调用（页面重建后重新订阅），立即取得当前快照。
#[cfg(target_os = "android")]
pub fn start() -> Option<mpsc::UnboundedReceiver<ChatSnapshot>> {
    let runtime = runtime();
    runtime.hub.lock().ok().map(|mut hub| hub.subscribe())
}

#[cfg(target_os = "android")]
fn worker_loop(
    store: Store,
    mut cmd_rx: mpsc::UnboundedReceiver<Command>,
    hub: Arc<Mutex<SnapshotHub>>,
    cmd_tx: mpsc::UnboundedSender<Command>,
) {
    let mut controller = ChatController::new(
        store,
        MemoryStore::new(crate::platform::no_backup_dir().join("memory")),
        transfer_store::TransferStore::new(&crate::platform::no_backup_dir()),
        Box::new(android::AndroidSettingsGateway),
        Box::new(android::AndroidTransportGateway),
    );
    let initial = controller.load();
    hub_publish(&hub, initial.clone());
    let mut last_sent = initial;
    let mut last_stream_emit: Option<Instant> = None;
    let mut flush_pending: Option<u64> = None;
    while let Some(command) = cmd_rx.blocking_recv() {
        match command {
            Command::Send {
                text,
                role_id,
                timeline_generation,
                clear_generation,
                reply,
            } => {
                let outcome = controller.send_message_with_token(
                    &text,
                    role_id,
                    timeline_generation,
                    clear_generation,
                );
                if let SendOutcome::Accepted { .. } = outcome {
                    last_stream_emit = None;
                    flush_pending = None;
                    if let Some(request_id) = controller.current_request_id() {
                        schedule_expiry(
                            cmd_tx.clone(),
                            request_id.get(),
                            controller.pending_stream_enabled(),
                        );
                    }
                }
                publish_snapshot(&hub, &mut last_sent, &controller);
                let _ = reply.send(outcome);
            }
            Command::Retry {
                role_id,
                timeline_generation,
                clear_generation,
                reply,
            } => {
                let outcome =
                    controller.retry_with_token(role_id, timeline_generation, clear_generation);
                if let RetryOutcome::Accepted { .. } = outcome {
                    last_stream_emit = None;
                    flush_pending = None;
                    if let Some(request_id) = controller.current_request_id() {
                        schedule_expiry(
                            cmd_tx.clone(),
                            request_id.get(),
                            controller.pending_stream_enabled(),
                        );
                    }
                }
                publish_snapshot(&hub, &mut last_sent, &controller);
                let _ = reply.send(outcome);
            }
            Command::SwitchRole {
                target,
                timeline_generation,
                clear_generation,
                reply,
            } => match controller.switch_begin(target, timeline_generation, clear_generation) {
                SwitchStep::Finished(outcome) => {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                    let _ = reply.send(outcome);
                }
                SwitchStep::Started => {
                    // 两阶段：先发布 role_loading=true，再提交选中并读取目标角色。
                    publish_snapshot(&hub, &mut last_sent, &controller);
                    let outcome = controller.switch_continue();
                    publish_snapshot(&hub, &mut last_sent, &controller);
                    let _ = reply.send(outcome);
                }
            },
            Command::RecheckRoles { reply } => {
                let outcome = controller.request_recheck_roles();
                publish_snapshot(&hub, &mut last_sent, &controller);
                let _ = reply.send(outcome);
            }
            Command::SaveRole { draft, reply } => {
                let outcome = controller.request_save_role(draft);
                publish_snapshot(&hub, &mut last_sent, &controller);
                let _ = reply.send(outcome);
            }
            Command::Profile { reply } => {
                let outcome = controller.request_profile();
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::SaveProfile { text, reply } => {
                let outcome = controller.request_save_profile(text);
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::MemoryView { token, reply } => {
                let outcome = controller.request_memory_view(token);
                let _ = reply.send(outcome);
            }
            Command::MemoryDetail { token, ids, reply } => {
                let outcome = controller.request_memory_detail(token, ids);
                let _ = reply.send(outcome);
            }
            Command::MemoryCorrect {
                token,
                entry_id,
                action,
                new_text,
                end_time,
                reply,
            } => {
                let outcome =
                    controller.request_memory_correct(token, entry_id, action, new_text, end_time);
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::MemoryRecheck { token, reply } => {
                let outcome = controller.request_memory_recheck(token);
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::MemoryOrganizePreview { token, reply } => {
                let outcome = controller.request_memory_organize_preview(token);
                let _ = reply.send(outcome);
            }
            Command::MemoryOrganizeStart {
                token,
                preview_id,
                reply,
            } => {
                let outcome = controller.request_memory_organize_start(token, preview_id);
                if let MemoryOrganizeStartOutcome::Started { request_id } = outcome {
                    schedule_expiry(cmd_tx.clone(), request_id, false);
                }
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::MemoryProposal { token, reply } => {
                let outcome = controller.request_memory_proposal(token);
                let _ = reply.send(outcome);
            }
            Command::MemoryProposalSave {
                token,
                selected,
                reply,
            } => {
                let outcome = controller.request_memory_proposal_save(token, selected);
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::MemoryProposalDiscard { token, reply } => {
                let outcome = controller.request_memory_proposal_discard(token);
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::MemoryTransferCandidates { token, reply } => {
                let _ = reply.send(controller.request_memory_transfer_candidates(token));
            }
            Command::MemoryTransferTargets {
                token,
                entry_ids,
                reply,
            } => {
                let _ = reply.send(controller.request_memory_transfer_targets(token, entry_ids));
            }
            Command::MemoryTransferPreview {
                token,
                entry_ids,
                target_role_id,
                reply,
            } => {
                let _ = reply.send(controller.request_memory_transfer_preview(
                    token,
                    entry_ids,
                    target_role_id,
                ));
            }
            Command::MemoryTransferConfirm {
                token,
                preview_id,
                reply,
            } => {
                let outcome = controller.request_memory_transfer_confirm(token, preview_id);
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::MemoryTransferRecheck {
                token,
                target_role_id,
                reply,
            } => {
                let outcome = controller.request_memory_transfer_recheck(token, target_role_id);
                if controller.snapshot() != last_sent {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
                let _ = reply.send(outcome);
            }
            Command::MemoryTransferDiscard {
                token,
                target_role_id,
                preview_id,
                reply,
            } => {
                let outcome =
                    controller.request_memory_transfer_discard(token, target_role_id, preview_id);
                let _ = reply.send(outcome);
            }
            Command::MemoryExtractionList { token, reply } => {
                let _ = reply.send(controller.request_memory_extraction_list(token));
            }
            Command::MemoryExtractionDetail { id, token, reply } => {
                let _ = reply.send(controller.request_memory_extraction_detail(id, token));
            }
            Command::Clear {
                action,
                scope_kind,
                role_id,
                timeline_generation,
                clear_generation,
                reply,
            } => {
                match controller.begin_clear(
                    action,
                    scope_kind,
                    role_id,
                    timeline_generation,
                    clear_generation,
                ) {
                    ClearStep::Finished(outcome) => {
                        publish_snapshot(&hub, &mut last_sent, &controller);
                        let _ = reply.send(outcome);
                    }
                    ClearStep::Started => {
                        // 阻塞工作前先发布 Clearing，让页面立即遮蔽旧内容。
                        publish_snapshot(&hub, &mut last_sent, &controller);
                        let outcome = controller.clear_continue();
                        publish_snapshot(&hub, &mut last_sent, &controller);
                        let _ = reply.send(outcome);
                    }
                }
            }
            Command::StreamData { request_id, data } => {
                controller.on_request_stream_data(RequestId::new(request_id), &data);
                let snapshot = controller.snapshot();
                if snapshot != last_sent {
                    let now = Instant::now();
                    let due = last_stream_emit.map_or(true, |last| {
                        now.duration_since(last) >= STREAM_FLUSH_INTERVAL
                    });
                    if due {
                        hub_publish(&hub, snapshot.clone());
                        last_sent = snapshot;
                        last_stream_emit = Some(now);
                        flush_pending = None;
                    } else if flush_pending != Some(request_id) {
                        schedule_flush(cmd_tx.clone(), request_id);
                        flush_pending = Some(request_id);
                    }
                }
            }
            Command::FlushStream { request_id } => {
                let due = last_stream_emit.map_or(true, |last| {
                    Instant::now().duration_since(last) >= STREAM_FLUSH_INTERVAL
                });
                if due && flush_pending == Some(request_id) {
                    flush_pending = None;
                    let snapshot = controller.snapshot();
                    if snapshot != last_sent {
                        hub_publish(&hub, snapshot.clone());
                        last_sent = snapshot;
                        last_stream_emit = Some(Instant::now());
                    }
                }
            }
            Command::Result {
                request_id,
                result_json,
            } => {
                controller.on_request_result(RequestId::new(request_id), &result_json);
                if !controller.pending_stream_enabled() {
                    last_stream_emit = None;
                    flush_pending = None;
                }
                publish_snapshot(&hub, &mut last_sent, &controller);
            }
            Command::Stage { request_id, stage } => {
                if controller.on_request_stage(RequestId::new(request_id), &stage) {
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
            }
            Command::Expire { request_id } => {
                if controller.expire_request(RequestId::new(request_id)) {
                    last_stream_emit = None;
                    flush_pending = None;
                    publish_snapshot(&hub, &mut last_sent, &controller);
                }
            }
            Command::RequestList { token, reply } => {
                let _ = reply.send(controller.request_list_view(token));
            }
            Command::RequestDetail { id, token, reply } => {
                let _ = reply.send(controller.request_detail_view(id, token));
            }
        }
    }
}

/// 兜底计时：非流式 100 秒（传输层 90 秒 + 余量）；流式 310 秒（总时限 300 秒 + 余量）。
#[cfg(target_os = "android")]
fn schedule_expiry(cmd_tx: mpsc::UnboundedSender<Command>, request_id: u64, streaming: bool) {
    let wait = if streaming { 310 } else { 100 };
    let _ = std::thread::Builder::new()
        .name("mina-chat-timer".to_string())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(wait));
            let _ = cmd_tx.send(Command::Expire { request_id });
        });
}

/// 合并高频流式增量：约 50ms 发一次刷新，首段与终态立即刷新。
#[cfg(target_os = "android")]
fn schedule_flush(cmd_tx: mpsc::UnboundedSender<Command>, request_id: u64) {
    let _ = std::thread::Builder::new()
        .name("mina-chat-flush".to_string())
        .spawn(move || {
            std::thread::sleep(STREAM_FLUSH_INTERVAL);
            let _ = cmd_tx.send(Command::FlushStream { request_id });
        });
}

#[cfg(target_os = "android")]
fn hub_publish(hub: &Mutex<SnapshotHub>, snapshot: ChatSnapshot) {
    if let Ok(mut hub) = hub.lock() {
        hub.publish(snapshot);
    }
}

#[cfg(target_os = "android")]
fn publish_snapshot(
    hub: &Mutex<SnapshotHub>,
    last_sent: &mut ChatSnapshot,
    controller: &ChatController,
) {
    let snapshot = controller.snapshot();
    hub_publish(hub, snapshot.clone());
    *last_sent = snapshot;
}

#[cfg(target_os = "android")]
/// 只读查询当前角色时间线的最近请求摘要；token 不匹配时返回空列表与当前 token。
pub fn request_list(token: RequestScopeToken) -> oneshot::Receiver<RequestListView> {
    let (reply, rx) = oneshot::channel();
    let runtime = runtime();
    let _ = runtime.cmd_tx.send(Command::RequestList { token, reply });
    rx
}

#[cfg(target_os = "android")]
/// 只读查询当前角色时间线某条请求的详情；不可用或 token 过期返回 None。
pub fn request_detail(id: u64, token: RequestScopeToken) -> oneshot::Receiver<RequestDetailView> {
    let (reply, rx) = oneshot::channel();
    let runtime = runtime();
    let _ = runtime
        .cmd_tx
        .send(Command::RequestDetail { id, token, reply });
    rx
}

#[cfg(target_os = "android")]
pub fn request_send(
    text: String,
    role_id: u64,
    timeline_generation: u64,
    clear_generation: u64,
) -> oneshot::Receiver<SendOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::Send {
                text,
                role_id,
                timeline_generation,
                clear_generation,
                reply,
            });
        }
        None => {
            let _ = reply.send(SendOutcome::Rejected(SendRejection::Unavailable));
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_retry(
    role_id: u64,
    timeline_generation: u64,
    clear_generation: u64,
) -> oneshot::Receiver<RetryOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::Retry {
                role_id,
                timeline_generation,
                clear_generation,
                reply,
            });
        }
        None => {
            let _ = reply.send(RetryOutcome::Rejected(RetryRejection::Unavailable));
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_switch_role(
    target: u64,
    timeline_generation: u64,
    clear_generation: u64,
) -> oneshot::Receiver<SwitchOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::SwitchRole {
                target,
                timeline_generation,
                clear_generation,
                reply,
            });
        }
        None => {
            let _ = reply.send(SwitchOutcome::Rejected(SwitchRejection::Busy));
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_recheck_roles() -> oneshot::Receiver<RecheckRolesOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::RecheckRoles { reply });
        }
        None => {
            let _ = reply.send(RecheckRolesOutcome::Unreadable);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_save_role(draft: RoleSaveDraft) -> oneshot::Receiver<RoleSaveOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::SaveRole { draft, reply });
        }
        None => {
            let _ = reply.send(RoleSaveOutcome::Rejected(RoleSaveRejection::Busy));
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_profile() -> oneshot::Receiver<ProfileReadOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::Profile { reply });
        }
        None => {
            let _ = reply.send(ProfileReadOutcome::Unavailable);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_save_profile(text: String) -> oneshot::Receiver<ProfileSaveOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::SaveProfile { text, reply });
        }
        None => {
            let _ = reply.send(ProfileSaveOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_view(token: MemoryScopeToken) -> oneshot::Receiver<MemoryViewOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryView { token, reply });
        }
        None => {
            let _ = reply.send(MemoryViewOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_detail(
    token: MemoryScopeToken,
    ids: Vec<String>,
) -> oneshot::Receiver<MemoryDetailOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime
                .cmd_tx
                .send(Command::MemoryDetail { token, ids, reply });
        }
        None => {
            let _ = reply.send(MemoryDetailOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_correct(
    token: MemoryScopeToken,
    entry_id: String,
    action: UserCorrectionAction,
    new_text: Option<String>,
    end_time: Option<String>,
) -> oneshot::Receiver<MemoryWriteOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryCorrect {
                token,
                entry_id,
                action,
                new_text,
                end_time,
                reply,
            });
        }
        None => {
            let _ = reply.send(MemoryWriteOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_recheck(token: MemoryScopeToken) -> oneshot::Receiver<MemoryRecheckOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryRecheck { token, reply });
        }
        None => {
            let _ = reply.send(MemoryRecheckOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_organize_preview(
    token: MemoryScopeToken,
) -> oneshot::Receiver<MemoryOrganizePreviewOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime
                .cmd_tx
                .send(Command::MemoryOrganizePreview { token, reply });
        }
        None => {
            let _ = reply.send(MemoryOrganizePreviewOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_organize_start(
    token: MemoryScopeToken,
    preview_id: u64,
) -> oneshot::Receiver<MemoryOrganizeStartOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryOrganizeStart {
                token,
                preview_id,
                reply,
            });
        }
        None => {
            let _ = reply.send(MemoryOrganizeStartOutcome::Rejected(
                MemoryOrganizeStartRejection::Busy,
            ));
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_proposal(
    token: MemoryScopeToken,
) -> oneshot::Receiver<MemoryProposalOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime
                .cmd_tx
                .send(Command::MemoryProposal { token, reply });
        }
        None => {
            let _ = reply.send(MemoryProposalOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_proposal_save(
    token: MemoryScopeToken,
    selected: Vec<usize>,
) -> oneshot::Receiver<MemoryProposalSaveOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryProposalSave {
                token,
                selected,
                reply,
            });
        }
        None => {
            let _ = reply.send(MemoryProposalSaveOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_proposal_discard(
    token: MemoryScopeToken,
) -> oneshot::Receiver<MemoryProposalDiscardOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime
                .cmd_tx
                .send(Command::MemoryProposalDiscard { token, reply });
        }
        None => {
            let _ = reply.send(MemoryProposalDiscardOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_transfer_candidates(
    token: MemoryScopeToken,
) -> oneshot::Receiver<TransferCandidatesOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime
                .cmd_tx
                .send(Command::MemoryTransferCandidates { token, reply });
        }
        None => {
            let _ = reply.send(TransferCandidatesOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_transfer_targets(
    token: MemoryScopeToken,
    entry_ids: Vec<String>,
) -> oneshot::Receiver<TransferTargetsOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryTransferTargets {
                token,
                entry_ids,
                reply,
            });
        }
        None => {
            let _ = reply.send(TransferTargetsOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_transfer_preview(
    token: MemoryScopeToken,
    entry_ids: Vec<String>,
    target_role_id: u64,
) -> oneshot::Receiver<TransferPreviewOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryTransferPreview {
                token,
                entry_ids,
                target_role_id,
                reply,
            });
        }
        None => {
            let _ = reply.send(TransferPreviewOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_transfer_confirm(
    token: MemoryScopeToken,
    preview_id: u64,
) -> oneshot::Receiver<TransferConfirmOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryTransferConfirm {
                token,
                preview_id,
                reply,
            });
        }
        None => {
            let _ = reply.send(TransferConfirmOutcome::Rejected(
                TransferConfirmRejection::Busy,
            ));
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_transfer_recheck(
    token: MemoryScopeToken,
    target_role_id: u64,
) -> oneshot::Receiver<TransferRecheckOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryTransferRecheck {
                token,
                target_role_id,
                reply,
            });
        }
        None => {
            let _ = reply.send(TransferRecheckOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_transfer_discard(
    token: MemoryScopeToken,
    target_role_id: Option<u64>,
    preview_id: Option<u64>,
) -> oneshot::Receiver<TransferDiscardOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::MemoryTransferDiscard {
                token,
                target_role_id,
                preview_id,
                reply,
            });
        }
        None => {
            let _ = reply.send(TransferDiscardOutcome::Busy);
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_extraction_list(
    token: RequestScopeToken,
) -> oneshot::Receiver<MemoryExtractionListView> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime
                .cmd_tx
                .send(Command::MemoryExtractionList { token, reply });
        }
        None => {
            let _ = reply.send(MemoryExtractionListView {
                role_id: token.role_id,
                timeline_generation: token.timeline_generation,
                clear_generation: token.clear_generation,
                memory_extraction_revision: 0,
                list: Vec::new(),
                has_evicted: false,
            });
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_memory_extraction_detail(
    id: u64,
    token: RequestScopeToken,
) -> oneshot::Receiver<MemoryExtractionDetailView> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime
                .cmd_tx
                .send(Command::MemoryExtractionDetail { id, token, reply });
        }
        None => {
            let _ = reply.send(MemoryExtractionDetailView {
                role_id: token.role_id,
                timeline_generation: token.timeline_generation,
                clear_generation: token.clear_generation,
                memory_extraction_revision: 0,
                id,
                record: None,
            });
        }
    }
    rx
}

#[cfg(target_os = "android")]
fn request_clear_action(
    action: ClearAction,
    scope_kind: ClearScopeKind,
    role_id: u64,
    timeline_generation: u64,
    clear_generation: u64,
) -> oneshot::Receiver<ClearOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::Clear {
                action,
                scope_kind,
                role_id,
                timeline_generation,
                clear_generation,
                reply,
            });
        }
        None => {
            let _ = reply.send(ClearOutcome {
                clear_generation,
                result: ClearResult::Blocked,
                scope: None,
            });
        }
    }
    rx
}

#[cfg(target_os = "android")]
/// 开始新的清除；token 与当前快照一致才能开始。
pub fn request_clear(
    scope_kind: ClearScopeKind,
    role_id: u64,
    timeline_generation: u64,
    clear_generation: u64,
) -> oneshot::Receiver<ClearOutcome> {
    request_clear_action(
        ClearAction::Start,
        scope_kind,
        role_id,
        timeline_generation,
        clear_generation,
    )
}

#[cfg(target_os = "android")]
/// 继续未完成的清除；仅未完成状态可用，范围由标记冻结。
pub fn request_retry_clear(
    role_id: u64,
    timeline_generation: u64,
    clear_generation: u64,
) -> oneshot::Receiver<ClearOutcome> {
    request_clear_action(
        ClearAction::Retry,
        ClearScopeKind::Current,
        role_id,
        timeline_generation,
        clear_generation,
    )
}

#[cfg(target_os = "android")]
/// 重新检查待核实状态；仅待核实状态可用，范围由标记冻结。
pub fn request_recheck_clear(
    role_id: u64,
    timeline_generation: u64,
    clear_generation: u64,
) -> oneshot::Receiver<ClearOutcome> {
    request_clear_action(
        ClearAction::Recheck,
        ClearScopeKind::Current,
        role_id,
        timeline_generation,
        clear_generation,
    )
}

/// Kotlin 流式数据回调只快速入队；工作线程按顺序合并刷新。
#[cfg(target_os = "android")]
pub(super) fn enqueue_stream_data(request_id: u64, data: String) {
    if let Some(runtime) = RUNTIME.get() {
        let _ = runtime
            .cmd_tx
            .send(Command::StreamData { request_id, data });
    }
}

/// Kotlin 传输回调只快速入队；工作线程按顺序处理，不阻塞、不碰界面。
#[cfg(target_os = "android")]
pub(super) fn enqueue_result(request_id: u64, result_json: String) {
    if let Some(runtime) = RUNTIME.get() {
        let _ = runtime.cmd_tx.send(Command::Result {
            request_id,
            result_json,
        });
    }
}

/// Kotlin 阶段证据回调只快速入队；不携带正文或密钥。
#[cfg(target_os = "android")]
pub(super) fn enqueue_stage(request_id: u64, stage: String) {
    if let Some(runtime) = RUNTIME.get() {
        let _ = runtime.cmd_tx.send(Command::Stage { request_id, stage });
    }
}
