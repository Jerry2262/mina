//! 进程内记忆整理请求记录（#26 记忆整理）：与对话尝试分开计数、互不挤占。
//! 仅内存，不持久化、不写日志/诊断/导出；记录实际最终请求体、来源范围、阶段证据与结果。

use std::collections::{HashMap, VecDeque};

use super::conversation::ErrorCode;
use super::memory_organize::OrganizeComposition;
use super::requests::{allocate_request_id, HandoverState, RequestId, ServiceCategory, TimelineId};

/// 每个角色/时间线保留的记忆整理请求上限（与对话尝试分开计数）。
pub const MAX_MEMORY_EXTRACTIONS_PER_TIMELINE: usize = 10;

/// 记忆整理阶段沿用 #26 的最强证据归并。
pub use super::requests::SendStage as MemoryExtractionStage;

/// 记忆整理请求的终态结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryExtractionResult {
    ProposalGenerated,
    Failed(ErrorCode),
    Invalid,
}

impl MemoryExtractionResult {
    /// 终态可佐证收到响应。
    fn proves_response(self) -> bool {
        match self {
            MemoryExtractionResult::ProposalGenerated | MemoryExtractionResult::Invalid => true,
            MemoryExtractionResult::Failed(code) => matches!(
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
            MemoryExtractionResult::Failed(
                ErrorCode::Busy | ErrorCode::Config | ErrorCode::NotConfigured
            )
        )
    }
}

/// 本次整理的来源范围；`turns` 为本批处理的完整轮次号（升序）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryExtractionSource {
    pub turns: Vec<u64>,
    pub first_turn: u64,
    pub last_turn: u64,
    pub turn_count: u32,
    pub remaining_turns: u32,
}

impl MemoryExtractionSource {
    /// 从批次轮次与剩余可整理轮数构造；空批次返回 None。
    pub fn new(turns: Vec<u64>, remaining_turns: u32) -> Option<Self> {
        let first_turn = *turns.first()?;
        let last_turn = *turns.last()?;
        let turn_count = turns.len() as u32;
        Some(Self {
            turns,
            first_turn,
            last_turn,
            turn_count,
            remaining_turns,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryExtractionSummary {
    pub id: RequestId,
    pub accepted_order: u64,
    pub first_turn: u64,
    pub last_turn: u64,
    pub turns: Vec<u64>,
    pub turn_count: u32,
    pub remaining_turns: u32,
    pub model: String,
    pub service: ServiceCategory,
    pub stage: MemoryExtractionStage,
    pub written: bool,
    pub result: Option<MemoryExtractionResult>,
}

/// 单条记忆整理记录详情；包含交给传输层的同一份最终请求体与组成摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryExtractionRecordView {
    pub id: RequestId,
    pub accepted_order: u64,
    pub source: MemoryExtractionSource,
    pub service: ServiceCategory,
    pub model: String,
    pub stream: bool,
    pub body: Option<String>,
    pub composition: Option<OrganizeComposition>,
    pub handover: HandoverState,
    pub pre_write_rejected: bool,
    pub written: bool,
    pub response_received: bool,
    pub stage: MemoryExtractionStage,
    pub result: Option<MemoryExtractionResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryExtractionList {
    pub has_evicted: bool,
    pub entries: Vec<MemoryExtractionSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryExtractionListView {
    pub role_id: u64,
    pub timeline_generation: u64,
    pub clear_generation: u64,
    pub memory_extraction_revision: u64,
    pub list: Vec<MemoryExtractionSummary>,
    pub has_evicted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryExtractionDetailView {
    pub role_id: u64,
    pub timeline_generation: u64,
    pub clear_generation: u64,
    pub memory_extraction_revision: u64,
    pub id: u64,
    pub record: Option<MemoryExtractionRecordView>,
}

#[derive(Debug, Clone)]
struct MemoryExtractionRecord {
    id: RequestId,
    accepted_order: u64,
    source: MemoryExtractionSource,
    service: ServiceCategory,
    model: String,
    body: Option<String>,
    composition: Option<OrganizeComposition>,
    handover: HandoverState,
    pre_write_rejected: bool,
    written: bool,
    response_received: bool,
    result: Option<MemoryExtractionResult>,
}

impl MemoryExtractionRecord {
    fn send_stage(&self) -> MemoryExtractionStage {
        if self.response_received
            || self
                .result
                .is_some_and(MemoryExtractionResult::proves_response)
        {
            return MemoryExtractionStage::ResponseReceived;
        }
        if self.written {
            return MemoryExtractionStage::Written;
        }
        if self.pre_write_rejected
            || self
                .result
                .is_some_and(MemoryExtractionResult::proves_not_sent)
        {
            return MemoryExtractionStage::NotSent;
        }
        match self.result {
            None => {
                if self.handover == HandoverState::Handed {
                    MemoryExtractionStage::Sending
                } else {
                    MemoryExtractionStage::Preparing
                }
            }
            Some(_) => {
                if self.handover == HandoverState::NotHanded {
                    MemoryExtractionStage::NotSent
                } else {
                    MemoryExtractionStage::Unknown
                }
            }
        }
    }

    fn summary(&self) -> MemoryExtractionSummary {
        MemoryExtractionSummary {
            id: self.id,
            accepted_order: self.accepted_order,
            first_turn: self.source.first_turn,
            last_turn: self.source.last_turn,
            turns: self.source.turns.clone(),
            turn_count: self.source.turn_count,
            remaining_turns: self.source.remaining_turns,
            model: self.model.clone(),
            service: self.service,
            stage: self.send_stage(),
            written: self.written,
            result: self.result,
        }
    }

    fn view(&self) -> MemoryExtractionRecordView {
        MemoryExtractionRecordView {
            id: self.id,
            accepted_order: self.accepted_order,
            source: self.source.clone(),
            service: self.service,
            model: self.model.clone(),
            stream: false,
            body: self.body.clone(),
            composition: self.composition.clone(),
            handover: self.handover,
            pre_write_rejected: self.pre_write_rejected,
            written: self.written,
            response_received: self.response_received,
            stage: self.send_stage(),
            result: self.result,
        }
    }
}

#[derive(Debug)]
struct ExtractionTimelineState {
    records: VecDeque<MemoryExtractionRecord>,
    next_order: u64,
    revision: u64,
    has_evicted: bool,
}

impl ExtractionTimelineState {
    fn new() -> Self {
        Self {
            records: VecDeque::new(),
            next_order: 0,
            revision: 0,
            has_evicted: false,
        }
    }
}

/// 按角色/时间线隔离的记忆整理记录集；每时间线最近 10 条独立计数。
#[derive(Debug)]
pub struct MemoryExtractionLog {
    timelines: HashMap<TimelineId, ExtractionTimelineState>,
}

impl MemoryExtractionLog {
    pub fn new() -> Self {
        Self {
            timelines: HashMap::new(),
        }
    }

    /// 受理一次记忆整理请求并建立记录；返回全局不复用的请求标识。
    pub fn accept(
        &mut self,
        role_id: u64,
        source: MemoryExtractionSource,
        service: ServiceCategory,
        model: String,
        body: String,
        composition: Option<OrganizeComposition>,
    ) -> RequestId {
        let id = allocate_request_id();
        let state = self
            .timelines
            .entry(TimelineId::new(role_id))
            .or_insert_with(ExtractionTimelineState::new);
        state.next_order += 1;
        let accepted_order = state.next_order;
        state.records.push_back(MemoryExtractionRecord {
            id,
            accepted_order,
            source,
            service,
            model,
            body: Some(body),
            composition,
            handover: HandoverState::NotHanded,
            pre_write_rejected: false,
            written: false,
            response_received: false,
            result: None,
        });
        if state.records.len() > MAX_MEMORY_EXTRACTIONS_PER_TIMELINE {
            state.records.pop_front();
            state.has_evicted = true;
        }
        state.revision += 1;
        id
    }

    pub fn mark_handed(&mut self, id: RequestId) -> bool {
        self.update(id, |record| {
            if record.handover == HandoverState::Handed {
                return false;
            }
            record.handover = HandoverState::Handed;
            true
        })
    }

    pub fn mark_pre_write_rejected(&mut self, id: RequestId) -> bool {
        self.update(id, |record| {
            if record.pre_write_rejected {
                return false;
            }
            record.pre_write_rejected = true;
            true
        })
    }

    pub fn mark_written(&mut self, id: RequestId) -> bool {
        self.update(id, |record| {
            if record.written {
                return false;
            }
            record.written = true;
            true
        })
    }

    pub fn mark_response(&mut self, id: RequestId) -> bool {
        self.update(id, |record| {
            if record.response_received {
                return false;
            }
            record.response_received = true;
            true
        })
    }

    /// 记录终态结果；终态只接受一次，重复或已失效标识忽略。
    pub fn mark_result(&mut self, id: RequestId, result: MemoryExtractionResult) -> bool {
        self.update(id, |record| {
            if record.result.is_some() {
                return false;
            }
            record.result = Some(result);
            true
        })
    }

    pub fn list(&self, role_id: u64) -> MemoryExtractionList {
        let Some(state) = self.timelines.get(&TimelineId::new(role_id)) else {
            return MemoryExtractionList {
                has_evicted: false,
                entries: Vec::new(),
            };
        };
        MemoryExtractionList {
            has_evicted: state.has_evicted,
            entries: state
                .records
                .iter()
                .rev()
                .map(MemoryExtractionRecord::summary)
                .collect(),
        }
    }

    pub fn detail(&self, role_id: u64, id: RequestId) -> Option<MemoryExtractionRecordView> {
        self.timelines
            .get(&TimelineId::new(role_id))?
            .records
            .iter()
            .find(|record| record.id == id)
            .map(MemoryExtractionRecord::view)
    }

    /// 失效整个角色/时间线的记录与待回传关联；旧请求标识之后不再命中。
    pub fn invalidate_timeline(&mut self, role_id: u64) -> bool {
        let Some(state) = self.timelines.get_mut(&TimelineId::new(role_id)) else {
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

    /// 当前角色时间线的记录集修订号；受理、阶段、结果、淘汰或失效时递增。
    pub fn revision(&self, role_id: u64) -> u64 {
        self.timelines
            .get(&TimelineId::new(role_id))
            .map_or(0, |state| state.revision)
    }

    fn update(
        &mut self,
        id: RequestId,
        change: impl FnOnce(&mut MemoryExtractionRecord) -> bool,
    ) -> bool {
        for state in self.timelines.values_mut() {
            let Some(index) = state.records.iter().position(|record| record.id == id) else {
                continue;
            };
            if !change(&mut state.records[index]) {
                return false;
            }
            state.revision += 1;
            return true;
        }
        false
    }
}

impl Default for MemoryExtractionLog {
    fn default() -> Self {
        Self::new()
    }
}

/// 请求种类固定标签。
pub fn kind_label() -> &'static str {
    "记忆整理"
}

pub fn service_label(service: ServiceCategory) -> &'static str {
    match service {
        ServiceCategory::Official => "官方",
        ServiceCategory::Custom => "自定义",
    }
}

pub fn retention_text() -> &'static str {
    "记忆整理只保留本次运行中最近 10 次"
}

pub fn stage_text(
    stage: MemoryExtractionStage,
    written: bool,
) -> (&'static str, Option<&'static str>) {
    match stage {
        MemoryExtractionStage::Preparing => ("准备中", None),
        MemoryExtractionStage::Sending => ("发送中", Some("未确认写出")),
        MemoryExtractionStage::NotSent => ("未发出", None),
        MemoryExtractionStage::Written => ("已写出", Some("未确认收到响应")),
        MemoryExtractionStage::ResponseReceived => {
            if written {
                ("收到响应", Some("已写出"))
            } else {
                ("收到响应", Some("已写出无法确认"))
            }
        }
        MemoryExtractionStage::Unknown => ("是否发出无法确认", Some("无法确认完整写出")),
    }
}

/// 详情页“内容状态”文案：只在已写出/收到响应时称“已发送”。
/// 未交接、只有交接或写前负确认/无法确认时按证据保守显示，不推断为已发送。
pub fn content_status_text(
    stage: MemoryExtractionStage,
    handover: HandoverState,
    pre_write_rejected: bool,
) -> &'static str {
    match stage {
        MemoryExtractionStage::Written | MemoryExtractionStage::ResponseReceived => "已发送",
        MemoryExtractionStage::NotSent => "未发出",
        MemoryExtractionStage::Unknown => "是否发出无法确认",
        MemoryExtractionStage::Sending => {
            if pre_write_rejected {
                "未发出"
            } else if handover == HandoverState::Handed {
                "已交接，未确认写出"
            } else {
                "发送中"
            }
        }
        MemoryExtractionStage::Preparing => {
            if pre_write_rejected {
                "未发出"
            } else {
                "发送中"
            }
        }
    }
}

pub fn result_text(result: Option<MemoryExtractionResult>) -> &'static str {
    match result {
        None => "等待",
        Some(MemoryExtractionResult::ProposalGenerated) => "已生成提案",
        Some(MemoryExtractionResult::Invalid) => "结果无效",
        Some(MemoryExtractionResult::Failed(code)) => match code {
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

pub fn range_text(first_turn: u64, last_turn: u64) -> String {
    if first_turn == last_turn {
        format!("第 {first_turn} 轮")
    } else {
        format!("第 {first_turn}–{last_turn} 轮")
    }
}

/// 整理范围与剩余轮次文案；用于记忆页确认/记录详情。
pub fn source_range_text(source: &MemoryExtractionSource) -> String {
    let range = range_text(source.first_turn, source.last_turn);
    if source.remaining_turns > 0 {
        format!(
            "{range}，共 {} 轮；另有 {} 轮待下次整理",
            source.turn_count, source.remaining_turns
        )
    } else {
        format!("{range}，共 {} 轮", source.turn_count)
    }
}

pub fn list_empty_text() -> &'static str {
    "暂无记忆整理记录"
}

pub fn list_retention_text() -> &'static str {
    "应用进程结束后，旧请求详情无法恢复。"
}

pub fn list_evicted_text() -> &'static str {
    "更早的记忆整理记录已不可用"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::requests::SendStage;

    fn source(first: u64, last: u64, count: u32, remaining: u32) -> MemoryExtractionSource {
        MemoryExtractionSource {
            turns: (first..=last).collect(),
            first_turn: first,
            last_turn: last,
            turn_count: count,
            remaining_turns: remaining,
        }
    }

    fn accept(log: &mut MemoryExtractionLog, role_id: u64, first: u64, last: u64) -> RequestId {
        log.accept(
            role_id,
            source(first, last, (last - first + 1) as u32, 0),
            ServiceCategory::Official,
            "deepseek-flash".to_string(),
            "{\"body\":\"final\"}".to_string(),
            None,
        )
    }

    #[test]
    fn accept_keeps_ten_per_role_timeline_and_tracks_eviction() {
        let mut log = MemoryExtractionLog::new();
        let mut last_id = RequestId::new(0);
        for index in 0..12 {
            last_id = accept(&mut log, 1, index + 1, index + 1);
        }
        let list = log.list(1);
        assert_eq!(list.entries.len(), 10);
        assert!(list.has_evicted);
        assert_eq!(list.entries.first().unwrap().id, last_id);
        assert_eq!(list.entries.first().unwrap().accepted_order, 12);
        assert_eq!(list.entries.last().unwrap().accepted_order, 3);
        assert_eq!(log.list(2).entries.len(), 0);
        assert_eq!(log.detail(1, last_id).unwrap().accepted_order, 12);
        assert!(log.detail(1, RequestId::new(1)).is_none());
        assert_eq!(log.revision(1), 12);
        assert_eq!(log.revision(2), 0);
    }

    #[test]
    fn stage_evidence_is_strongest_and_terminal_result_once() {
        let mut log = MemoryExtractionLog::new();
        let id = accept(&mut log, 3, 4, 5);
        assert_eq!(log.detail(3, id).unwrap().stage, SendStage::Preparing);
        assert!(log.mark_handed(id));
        assert!(!log.mark_handed(id));
        assert_eq!(log.detail(3, id).unwrap().stage, SendStage::Sending);
        assert!(log.mark_written(id));
        assert_eq!(log.detail(3, id).unwrap().stage, SendStage::Written);
        assert!(log.mark_response(id));
        assert_eq!(
            log.detail(3, id).unwrap().stage,
            SendStage::ResponseReceived
        );
        assert!(log.mark_result(id, MemoryExtractionResult::ProposalGenerated));
        assert!(!log.mark_result(id, MemoryExtractionResult::Invalid));
        let record = log.detail(3, id).unwrap();
        assert_eq!(
            record.result,
            Some(MemoryExtractionResult::ProposalGenerated)
        );
        assert_eq!(record.stage, SendStage::ResponseReceived);
        assert_eq!(record.body.as_deref(), Some("{\"body\":\"final\"}"));
        assert_eq!(record.stream, false);
        assert_eq!(record.source.turns, vec![4, 5]);
        assert_eq!(log.revision(3), 5);
    }

    #[test]
    fn pre_write_rejected_marks_not_sent_and_invalidation_hides_records() {
        let mut log = MemoryExtractionLog::new();
        let id = accept(&mut log, 1, 1, 1);
        assert!(log.mark_pre_write_rejected(id));
        assert_eq!(log.detail(1, id).unwrap().stage, SendStage::NotSent);
        assert!(log.invalidate_timeline(1));
        assert!(!log.invalidate_timeline(1));
        assert!(log.list(1).entries.is_empty());
        assert!(!log.list(1).has_evicted);
        assert!(log.detail(1, id).is_none());
        assert_eq!(log.revision(1), 3);
    }

    #[test]
    fn result_stage_and_fixed_texts() {
        let mut log = MemoryExtractionLog::new();
        let id = accept(&mut log, 1, 1, 1);
        log.mark_handed(id);
        log.mark_result(id, MemoryExtractionResult::Invalid);
        assert_eq!(
            log.detail(1, id).unwrap().stage,
            SendStage::ResponseReceived
        );
        assert_eq!(stage_text(SendStage::Preparing, false), ("准备中", None));
        assert_eq!(
            stage_text(SendStage::Sending, false),
            ("发送中", Some("未确认写出"))
        );
        assert_eq!(
            stage_text(SendStage::Written, false),
            ("已写出", Some("未确认收到响应"))
        );
        assert_eq!(
            stage_text(SendStage::ResponseReceived, true),
            ("收到响应", Some("已写出"))
        );
        assert_eq!(
            stage_text(SendStage::ResponseReceived, false),
            ("收到响应", Some("已写出无法确认"))
        );
        assert_eq!(
            stage_text(SendStage::Unknown, false),
            ("是否发出无法确认", Some("无法确认完整写出"))
        );
        assert_eq!(result_text(None), "等待");
        assert_eq!(
            result_text(Some(MemoryExtractionResult::ProposalGenerated)),
            "已生成提案"
        );
        assert_eq!(
            result_text(Some(MemoryExtractionResult::Invalid)),
            "结果无效"
        );
        assert_eq!(
            result_text(Some(MemoryExtractionResult::Failed(ErrorCode::Timeout))),
            "中断"
        );
        assert_eq!(
            result_text(Some(MemoryExtractionResult::Failed(ErrorCode::Server))),
            "失败"
        );
        assert_eq!(kind_label(), "记忆整理");
        assert_eq!(service_label(ServiceCategory::Official), "官方");
        assert_eq!(service_label(ServiceCategory::Custom), "自定义");
        assert_eq!(retention_text(), "记忆整理只保留本次运行中最近 10 次");
        assert_eq!(list_empty_text(), "暂无记忆整理记录");
        assert_eq!(
            list_retention_text(),
            "应用进程结束后，旧请求详情无法恢复。"
        );
        assert_eq!(list_evicted_text(), "更早的记忆整理记录已不可用");
        assert_eq!(range_text(3, 3), "第 3 轮");
        assert_eq!(range_text(2, 5), "第 2–5 轮");
        assert_eq!(
            source_range_text(&source(2, 5, 4, 3)),
            "第 2–5 轮，共 4 轮；另有 3 轮待下次整理"
        );
        assert_eq!(source_range_text(&source(2, 5, 4, 0)), "第 2–5 轮，共 4 轮");
    }

    #[test]
    fn content_status_never_claims_sent_without_written_or_response_evidence() {
        use crate::chat::requests::HandoverState;

        let stages = [
            MemoryExtractionStage::Preparing,
            MemoryExtractionStage::Sending,
            MemoryExtractionStage::NotSent,
            MemoryExtractionStage::Written,
            MemoryExtractionStage::ResponseReceived,
            MemoryExtractionStage::Unknown,
        ];
        for stage in stages {
            for handover in [HandoverState::NotHanded, HandoverState::Handed] {
                for pre_write_rejected in [false, true] {
                    let text = content_status_text(stage, handover, pre_write_rejected);
                    let claims_sent = text == "已发送";
                    assert_eq!(
                        claims_sent,
                        matches!(
                            stage,
                            MemoryExtractionStage::Written
                                | MemoryExtractionStage::ResponseReceived
                        ),
                        "{stage:?}/{handover:?}/{pre_write_rejected}"
                    );
                }
            }
        }
        assert_eq!(
            content_status_text(
                MemoryExtractionStage::Preparing,
                HandoverState::NotHanded,
                false
            ),
            "发送中"
        );
        assert_eq!(
            content_status_text(MemoryExtractionStage::Sending, HandoverState::Handed, false),
            "已交接，未确认写出"
        );
        assert_eq!(
            content_status_text(
                MemoryExtractionStage::Sending,
                HandoverState::NotHanded,
                false
            ),
            "发送中"
        );
        assert_eq!(
            content_status_text(MemoryExtractionStage::Unknown, HandoverState::Handed, false),
            "是否发出无法确认"
        );
        assert_eq!(
            content_status_text(
                MemoryExtractionStage::NotSent,
                HandoverState::NotHanded,
                true
            ),
            "未发出"
        );
        assert_eq!(
            content_status_text(
                MemoryExtractionStage::Preparing,
                HandoverState::NotHanded,
                true
            ),
            "未发出"
        );
        assert_eq!(
            content_status_text(MemoryExtractionStage::Written, HandoverState::Handed, false),
            "已发送"
        );
        assert_eq!(
            content_status_text(
                MemoryExtractionStage::ResponseReceived,
                HandoverState::Handed,
                false
            ),
            "已发送"
        );
    }
}
