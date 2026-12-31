//! 角色长期记忆模型：条目/来源/链接/状态、纯校验与纠正/提案保存操作、视图与 Markdown 派生。
//! 本模块不做文件 IO、不依赖界面或平台；快照提交与存储见 `memory_store`。

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// 记忆快照格式版本。
pub const MEMORY_VERSION: u32 = 1;
/// 条目标题上限（Unicode 标量）。
pub const MAX_MEMORY_TITLE_CHARS: usize = 80;
/// 条目正文上限（Unicode 标量）。
pub const MAX_MEMORY_BODY_CHARS: usize = 300;
/// 语义时间字段上限（Unicode 标量）。
pub const MAX_MEMORY_TIME_CHARS: usize = 80;
/// 单条记忆参与者数量上限。
pub const MAX_MEMORY_PARTICIPANTS: usize = 8;
/// 单个参与者标签长度上限（Unicode 标量）。
pub const MAX_MEMORY_PARTICIPANT_CHARS: usize = 40;
/// 单条记忆标签数量上限。
pub const MAX_MEMORY_TAGS: usize = 8;
/// 单个标签长度上限（Unicode 标量）。
pub const MAX_MEMORY_TAG_CHARS: usize = 32;
/// 角色内条目总数上限。
pub const MAX_MEMORY_ENTRIES: usize = 500;
/// 核心条目正文合计目标（Unicode 标量）；超过时最早的当前/过去核心条目移入明细。
pub const CORE_TARGET_CHARS: usize = 1000;
/// 一次整理返回的提案数量上限。
pub const MAX_ORGANIZE_PROPOSALS: usize = 32;
/// 用户更正来源的可读标签。
pub const SOURCE_LABEL_USER_CORRECTION: &str = "你的更正";
/// 整理来源标签前缀；完整形式为 `对话整理（第…轮）`。
pub const SOURCE_LABEL_ORGANIZE_PREFIX: &str = "对话整理（";
/// 用户参与者的可读标签。
pub const USER_PARTICIPANT: &str = "你";
/// 语义时间「现在」的固定写法。
pub const CURRENT_TIME_LABEL: &str = "现在";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    UserStatement,
    RoleInference,
    SharedExperience,
}

impl MemoryKind {
    pub fn label(self) -> &'static str {
        match self {
            MemoryKind::UserStatement => "用户陈述",
            MemoryKind::RoleInference => "角色推断",
            MemoryKind::SharedExperience => "共同经历",
        }
    }
}

/// 类型的中文可读标签。
pub fn kind_label(kind: MemoryKind) -> &'static str {
    kind.label()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryState {
    Current,
    Past,
    Retracted,
    Removed,
}

impl MemoryState {
    /// 可作为事实/进入核心、明细、索引与检索的状态。
    pub fn is_fact(self) -> bool {
        matches!(self, MemoryState::Current | MemoryState::Past)
    }

    pub fn label(self) -> &'static str {
        match self {
            MemoryState::Current => "现在",
            MemoryState::Past => "过去",
            MemoryState::Retracted => "已纠正",
            MemoryState::Removed => "已移除",
        }
    }
}

/// 状态的中文可读标签。
pub fn state_label(state: MemoryState) -> &'static str {
    state.label()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryScope {
    Core,
    Detail,
    /// #33 目标角色转交区副本；不进入原生核心、索引、整理或原生视图。
    Transfer,
}

impl MemoryScope {
    pub fn label(self) -> &'static str {
        match self {
            MemoryScope::Core => "核心",
            MemoryScope::Detail => "明细",
            MemoryScope::Transfer => "转交",
        }
    }
}

/// 范围的中文可读标签。
pub fn scope_label(scope: MemoryScope) -> &'static str {
    scope.label()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySourceKind {
    Organize,
    UserCorrection,
    /// #33 迁移来源；label、verified 与链由转交区条目校验。
    Transfer,
}

/// 组合有效记忆修订号：高 32 位为原生 `memory_revision`，低 32 位为转交 revision。
/// 任一部分超过 `u32::MAX` 返回 `None`（fail-closed，不回绕、不复用）。
/// 原生 proposal/preview/correction 仍只绑定原生快照 revision 与条目 version；
/// 转交预览/确认、#32 选取/请求记录、同时展示转交区的页面/令牌使用本组合值或同时核对转交 revision。
pub fn combined_memory_revision(
    native_memory_revision: u64,
    transfer_revision: u64,
) -> Option<u64> {
    (native_memory_revision <= u32::MAX as u64 && transfer_revision <= u32::MAX as u64)
        .then(|| (native_memory_revision << 32) | transfer_revision)
}

/// 内部来源锚点；指向同角色对话时间线的轮次与消息。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub turn_number: u64,
    pub message_id: u64,
    pub fingerprint: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySource {
    pub label: String,
    pub kind: MemorySourceKind,
    #[serde(default)]
    pub refs: Vec<SourceRef>,
    pub verified: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryLinks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrects: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrected_by: Option<String>,
}

impl MemoryLinks {
    pub fn is_empty(&self) -> bool {
        self.supersedes.is_none()
            && self.superseded_by.is_none()
            && self.corrects.is_none()
            && self.corrected_by.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryEntry {
    pub id: String,
    pub version: u64,
    pub title: String,
    pub body: String,
    pub kind: MemoryKind,
    pub state: MemoryState,
    pub time: String,
    pub recorded_at: String,
    pub participants: Vec<String>,
    pub source: MemorySource,
    pub tags: Vec<String>,
    pub links: MemoryLinks,
    pub scope: MemoryScope,
    /// 原生写入/更正时由 `transferable_content(title, tags, body)` 判定并持久化；
    /// 只读与视图原样返回、不重算；缺失字段的旧 JSON 不会被接受。
    pub transferable: bool,
}

impl MemoryEntry {
    pub fn is_fact(&self) -> bool {
        self.state.is_fact()
    }

    /// 供界面/查询使用的视图；已移除条目不含正文、标题、标签、参与者与链接。
    pub fn view(&self) -> MemoryEntryView {
        if self.state == MemoryState::Removed {
            MemoryEntryView {
                id: self.id.clone(),
                version: self.version,
                title: String::new(),
                body: String::new(),
                kind: self.kind,
                state: self.state,
                time: self.time.clone(),
                recorded_at: self.recorded_at.clone(),
                participants: Vec::new(),
                source_label: self.source.label.clone(),
                source_verified: self.source.verified,
                tags: Vec::new(),
                scope: self.scope,
                links: MemoryLinks::default(),
                transferable: self.transferable,
            }
        } else {
            MemoryEntryView {
                id: self.id.clone(),
                version: self.version,
                title: self.title.clone(),
                body: self.body.clone(),
                kind: self.kind,
                state: self.state,
                time: self.time.clone(),
                recorded_at: self.recorded_at.clone(),
                participants: self.participants.clone(),
                source_label: self.source.label.clone(),
                source_verified: self.source.verified,
                tags: self.tags.clone(),
                scope: self.scope,
                links: self.links.clone(),
                transferable: self.transferable,
            }
        }
    }

    pub fn summary(&self) -> MemoryEntrySummary {
        MemoryEntrySummary {
            id: self.id.clone(),
            version: self.version,
            title: self.title.clone(),
            kind: self.kind,
            state: self.state,
            time: self.time.clone(),
            tags: self.tags.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySnapshot {
    pub version: u32,
    pub memory_revision: u64,
    pub native_revision: u64,
    pub next_entry_seq: u64,
    pub organized_turns: Vec<u64>,
    pub entries: Vec<MemoryEntry>,
}

impl MemorySnapshot {
    /// 空记忆：版本 1、修订号 0、无条目与整理进度。
    pub fn empty() -> Self {
        Self {
            version: MEMORY_VERSION,
            memory_revision: 0,
            native_revision: 0,
            next_entry_seq: 0,
            organized_turns: Vec::new(),
            entries: Vec::new(),
        }
    }

    pub fn entry(&self, id: &str) -> Option<&MemoryEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// 视图：核心且可作为事实的条目，按存储顺序。
    pub fn core_view(&self) -> Vec<MemoryEntryView> {
        self.entries
            .iter()
            .filter(|entry| entry.scope == MemoryScope::Core && entry.is_fact())
            .map(MemoryEntry::view)
            .collect()
    }

    /// 视图：明细且可作为事实的条目，按首个标签分组；组按首次出现顺序，组内按存储顺序。
    pub fn detail_topics(&self) -> Vec<MemoryTopicView> {
        let mut topics: Vec<MemoryTopicView> = Vec::new();
        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.scope == MemoryScope::Detail && entry.is_fact())
        {
            let topic = entry
                .tags
                .first()
                .cloned()
                .unwrap_or_else(|| "其他".to_string());
            let summary = entry.summary();
            match topics.iter_mut().find(|view| view.topic == topic) {
                Some(view) => view.entries.push(summary),
                None => topics.push(MemoryTopicView {
                    topic,
                    entries: vec![summary],
                }),
            }
        }
        topics
    }

    /// 视图：已纠正与已移除记录，按存储顺序。
    pub fn corrected_view(&self) -> Vec<MemoryEntryView> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.scope != MemoryScope::Transfer
                    && matches!(entry.state, MemoryState::Retracted | MemoryState::Removed)
            })
            .map(MemoryEntry::view)
            .collect()
    }

    /// 按给定 ID 顺序返回明细条目视图；任一项不存在、非明细或非当前/过去时返回 None。
    pub fn detail_views(&self, ids: &[String]) -> Option<Vec<MemoryEntryView>> {
        let mut views = Vec::with_capacity(ids.len());
        for id in ids {
            let entry = self.entries.iter().find(|entry| entry.id == *id)?;
            if entry.scope != MemoryScope::Detail || !entry.is_fact() {
                return None;
            }
            views.push(entry.view());
        }
        Some(views)
    }

    /// 已移除条目的全部来源锚点（不含正文），用于整理时整轮排除。
    pub fn removed_refs(&self) -> Vec<SourceRef> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.scope != MemoryScope::Transfer && entry.state == MemoryState::Removed
            })
            .flat_map(|entry| entry.source.refs.iter().copied())
            .collect()
    }

    /// 可作为事实的全部条目（当前/过去，核心与明细），按存储顺序。
    pub fn fact_entries(&self) -> Vec<MemoryEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.scope != MemoryScope::Transfer && entry.is_fact())
            .cloned()
            .collect()
    }

    fn allocate_entry_id(&mut self) -> String {
        loop {
            let sequence = self.next_entry_seq;
            self.next_entry_seq = sequence.saturating_add(1);
            let id = format!("m_{sequence:x}");
            if !self.entries.iter().any(|entry| entry.id == id) {
                return id;
            }
        }
    }

    fn entry_index(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }
}

impl Default for MemorySnapshot {
    fn default() -> Self {
        Self::empty()
    }
}

/// 界面用条目视图；不包含内部来源锚点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntryView {
    pub id: String,
    pub version: u64,
    pub title: String,
    pub body: String,
    pub kind: MemoryKind,
    pub state: MemoryState,
    pub time: String,
    pub recorded_at: String,
    pub participants: Vec<String>,
    pub source_label: String,
    pub source_verified: bool,
    pub tags: Vec<String>,
    pub scope: MemoryScope,
    pub links: MemoryLinks,
    /// 原样返回持久化的转移资格，不在视图层重算。
    pub transferable: bool,
}

/// 索引摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntrySummary {
    pub id: String,
    pub version: u64,
    pub title: String,
    pub kind: MemoryKind,
    pub state: MemoryState,
    pub time: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTopicView {
    pub topic: String,
    pub entries: Vec<MemoryEntrySummary>,
}

/// 用户更正/移除动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserCorrectionAction {
    Mistaken,
    Changed,
    Remove,
}

/// 整理提案中的一个新增条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedEntry {
    pub title: String,
    pub body: String,
    pub kind: MemoryKind,
    pub time: String,
    pub participants: Vec<String>,
    pub tags: Vec<String>,
    pub source_turns: Vec<u64>,
}

/// 整理提案草稿：仅新增或替换当前条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum MemoryProposalDraft {
    Add {
        entry: ProposedEntry,
    },
    Change {
        target_id: String,
        new_entry: ProposedEntry,
    },
}

/// 记忆纯操作错误；失败时调用方旧快照保持不变。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryError {
    InvalidSnapshot,
    EntryNotFound,
    EntryNotEditable,
    TextTooLong,
    EndTimeInvalid,
    EmptySelection,
    SelectionOutOfRange,
    TurnOutOfBatch,
    TargetNotCurrent,
    AnchorMissing,
    TooManyEntries,
    InvalidEntry,
}

/// 条目 ID 序号：仅接受 `m_<规范小写十六进制>`（无前导零）。
fn entry_sequence(id: &str) -> Option<u64> {
    let hex = id.strip_prefix("m_")?;
    if hex.is_empty()
        || !hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    let value = u64::from_str_radix(hex, 16).ok()?;
    if format!("{value:x}") != hex {
        return None;
    }
    Some(value)
}

pub fn is_valid_entry_id(id: &str) -> bool {
    entry_sequence(id).is_some()
}

fn scalar_len(text: &str) -> usize {
    text.chars().count()
}

fn has_past_semantics(time: &str) -> bool {
    !time.contains("至今")
        && ["至", "结束", "过去", "以前", "不详"]
            .iter()
            .any(|keyword| time.contains(keyword))
}

fn validate_source(source: &MemorySource) -> Result<(), MemoryError> {
    if source.label.trim().is_empty() {
        return Err(MemoryError::InvalidSnapshot);
    }
    match source.kind {
        MemorySourceKind::UserCorrection => {
            if source.label != SOURCE_LABEL_USER_CORRECTION
                || !source.verified
                || !source.refs.is_empty()
            {
                return Err(MemoryError::InvalidSnapshot);
            }
        }
        MemorySourceKind::Organize => {
            if !source.verified
                || !source.label.starts_with(SOURCE_LABEL_ORGANIZE_PREFIX)
                || !source.label.ends_with('）')
            {
                return Err(MemoryError::InvalidSnapshot);
            }
            let mut seen = HashSet::new();
            for reference in &source.refs {
                if reference.turn_number == 0
                    || !seen.insert((reference.turn_number, reference.message_id))
                {
                    return Err(MemoryError::InvalidSnapshot);
                }
            }
        }
        MemorySourceKind::Transfer => {
            // 迁移来源的 label 由转交链生成，verified 保留原始值；这里只约束不携带源锚点。
            if !source.refs.is_empty() {
                return Err(MemoryError::InvalidSnapshot);
            }
        }
    }
    Ok(())
}

pub(super) fn validate_entry_fields(entry: &MemoryEntry) -> Result<(), MemoryError> {
    if entry.version == 0 {
        return Err(MemoryError::InvalidSnapshot);
    }
    if scalar_len(&entry.time) == 0 || scalar_len(&entry.time) > MAX_MEMORY_TIME_CHARS {
        return Err(MemoryError::InvalidSnapshot);
    }
    if entry.time.contains(['\n', '\r']) {
        return Err(MemoryError::InvalidSnapshot);
    }
    if entry.recorded_at.trim().is_empty()
        || scalar_len(&entry.recorded_at) > MAX_MEMORY_TIME_CHARS
        || entry.recorded_at.contains(['\n', '\r'])
    {
        return Err(MemoryError::InvalidSnapshot);
    }
    if entry.participants.len() > MAX_MEMORY_PARTICIPANTS {
        return Err(MemoryError::InvalidSnapshot);
    }
    for participant in &entry.participants {
        if participant.trim().is_empty() || scalar_len(participant) > MAX_MEMORY_PARTICIPANT_CHARS {
            return Err(MemoryError::InvalidSnapshot);
        }
    }
    if entry.tags.len() > MAX_MEMORY_TAGS {
        return Err(MemoryError::InvalidSnapshot);
    }
    for tag in &entry.tags {
        if tag.trim().is_empty() || scalar_len(tag) > MAX_MEMORY_TAG_CHARS {
            return Err(MemoryError::InvalidSnapshot);
        }
    }
    validate_source(&entry.source)?;

    match entry.state {
        MemoryState::Current => {
            validate_text_fields(entry)?;
        }
        MemoryState::Past => {
            validate_text_fields(entry)?;
            if !has_past_semantics(&entry.time) {
                return Err(MemoryError::InvalidSnapshot);
            }
        }
        MemoryState::Retracted => {
            validate_text_fields(entry)?;
        }
        MemoryState::Removed => {
            if !entry.title.is_empty()
                || !entry.body.is_empty()
                || !entry.tags.is_empty()
                || !entry.participants.is_empty()
                || !entry.links.is_empty()
            {
                return Err(MemoryError::InvalidSnapshot);
            }
        }
    }
    Ok(())
}

fn validate_text_fields(entry: &MemoryEntry) -> Result<(), MemoryError> {
    if entry.title.trim().is_empty() || entry.body.trim().is_empty() {
        return Err(MemoryError::InvalidSnapshot);
    }
    if scalar_len(&entry.title) > MAX_MEMORY_TITLE_CHARS
        || scalar_len(&entry.body) > MAX_MEMORY_BODY_CHARS
    {
        return Err(MemoryError::InvalidSnapshot);
    }
    if entry.title.contains(['\n', '\r']) {
        return Err(MemoryError::InvalidSnapshot);
    }
    Ok(())
}

fn validate_links(
    entry: &MemoryEntry,
    index: &HashMap<&str, usize>,
    entries: &[MemoryEntry],
) -> Result<(), MemoryError> {
    if entry.state == MemoryState::Removed && !entry.links.is_empty() {
        return Err(MemoryError::InvalidSnapshot);
    }
    let links = &entry.links;
    let pairs = [
        (&links.supersedes, &links.superseded_by, true),
        (&links.corrects, &links.corrected_by, false),
    ];
    for (outgoing, incoming, is_supersede) in pairs {
        if let Some(target_id) = outgoing {
            if target_id == &entry.id {
                return Err(MemoryError::InvalidSnapshot);
            }
            let Some(&target_index) = index.get(target_id.as_str()) else {
                return Err(MemoryError::InvalidSnapshot);
            };
            let target = &entries[target_index];
            if target.state == MemoryState::Removed {
                return Err(MemoryError::InvalidSnapshot);
            }
            let reverse = if is_supersede {
                &target.links.superseded_by
            } else {
                &target.links.corrected_by
            };
            if reverse.as_deref() != Some(entry.id.as_str()) {
                return Err(MemoryError::InvalidSnapshot);
            }
        }
        if let Some(target_id) = incoming {
            if target_id == &entry.id {
                return Err(MemoryError::InvalidSnapshot);
            }
            let Some(&target_index) = index.get(target_id.as_str()) else {
                return Err(MemoryError::InvalidSnapshot);
            };
            let target = &entries[target_index];
            if target.state == MemoryState::Removed {
                return Err(MemoryError::InvalidSnapshot);
            }
            let reverse = if is_supersede {
                &target.links.supersedes
            } else {
                &target.links.corrects
            };
            if reverse.as_deref() != Some(entry.id.as_str()) {
                return Err(MemoryError::InvalidSnapshot);
            }
        }
    }
    Ok(())
}

fn links_have_cycle(entries: &[MemoryEntry], index: &HashMap<&str, usize>) -> bool {
    fn visit(
        current: usize,
        entries: &[MemoryEntry],
        index: &HashMap<&str, usize>,
        state: &mut [u8],
    ) -> bool {
        if state[current] == 1 {
            return true;
        }
        if state[current] == 2 {
            return false;
        }
        state[current] = 1;
        let entry = &entries[current];
        for successor in [
            entry.links.superseded_by.as_deref(),
            entry.links.corrected_by.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(&next) = index.get(successor) {
                if visit(next, entries, index, state) {
                    return true;
                }
            }
        }
        state[current] = 2;
        false
    }

    let mut state = vec![0u8; entries.len()];
    for current in 0..entries.len() {
        if visit(current, entries, index, &mut state) {
            return true;
        }
    }
    false
}

/// 校验完整快照：ID、版本、长度、状态语义、来源、链接互反与无环、核心上限、条目上限与整理进度。
pub fn validate_snapshot(snapshot: &MemorySnapshot) -> Result<(), MemoryError> {
    if snapshot.version != MEMORY_VERSION {
        return Err(MemoryError::InvalidSnapshot);
    }
    if snapshot.entries.len() > MAX_MEMORY_ENTRIES {
        return Err(MemoryError::TooManyEntries);
    }
    if snapshot.organized_turns.contains(&0)
        || !snapshot
            .organized_turns
            .windows(2)
            .all(|pair| pair[0] < pair[1])
    {
        return Err(MemoryError::InvalidSnapshot);
    }
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(snapshot.entries.len());
    for (position, entry) in snapshot.entries.iter().enumerate() {
        // 原生快照只保存核心/明细；转交区副本由 #33 独立存储与校验。
        if entry.scope == MemoryScope::Transfer || entry.source.kind == MemorySourceKind::Transfer {
            return Err(MemoryError::InvalidSnapshot);
        }
        if !is_valid_entry_id(&entry.id) {
            return Err(MemoryError::InvalidSnapshot);
        }
        if index.insert(entry.id.as_str(), position).is_some() {
            return Err(MemoryError::InvalidSnapshot);
        }
        validate_entry_fields(entry)?;
    }
    for entry in &snapshot.entries {
        validate_links(entry, &index, &snapshot.entries)?;
    }
    if links_have_cycle(&snapshot.entries, &index) {
        return Err(MemoryError::InvalidSnapshot);
    }
    let core_chars: usize = snapshot
        .entries
        .iter()
        .filter(|entry| entry.scope == MemoryScope::Core && entry.is_fact())
        .map(|entry| scalar_len(&entry.body))
        .sum();
    if core_chars > CORE_TARGET_CHARS {
        return Err(MemoryError::InvalidSnapshot);
    }
    Ok(())
}

/// 核心超限时，按存储顺序从最早的当前/过去核心条目移入明细，直到合计不超过目标。
/// 仅改变 `scope`，不改变 ID、版本、内容、状态或链接。
pub fn normalize_core(snapshot: &mut MemorySnapshot) {
    let mut total: usize = snapshot
        .entries
        .iter()
        .filter(|entry| entry.scope == MemoryScope::Core && entry.is_fact())
        .map(|entry| scalar_len(&entry.body))
        .sum();
    if total <= CORE_TARGET_CHARS {
        return;
    }
    for entry in snapshot.entries.iter_mut() {
        if total <= CORE_TARGET_CHARS {
            break;
        }
        if entry.scope == MemoryScope::Core && entry.is_fact() {
            total -= scalar_len(&entry.body);
            entry.scope = MemoryScope::Detail;
        }
    }
}

/// 失去当前语义后的过去表达：写入结束时间或「时间不详（已结束）」，保证不含「至今」。
/// `end_time` 为 None 或空白表示时间不详；调用方负责校验结束时间长度与合法性。
pub fn past_time(old_time: &str, end_time: Option<&str>) -> String {
    let old = old_time.trim();
    let end = end_time
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| text.replace("至今", ""))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    match end {
        Some(end) => {
            let replacement = format!("至 {end}");
            if old.contains("至今") || old.contains("现在") {
                old.replace("至今", &replacement)
                    .replace("现在", &replacement)
            } else {
                format!("{old}（至 {end} 已结束）")
            }
        }
        None => {
            let unknown = "时间不详（已结束）";
            if old.contains("至今") || old.contains("现在") {
                old.replace("至今", unknown).replace("现在", unknown)
            } else {
                format!("{old}（{unknown}）")
            }
        }
    }
}

/// 用户更正新条目标题：取首行，超过 80 标量或有多行时最多 79 标量并加「…」（总长 ≤80）。
pub fn derive_correction_title(text: &str) -> String {
    let trimmed = text.trim();
    let mut lines = trimmed.lines();
    let first_line = lines.next().unwrap_or("").trim();
    let has_more_lines = lines.next().is_some();
    let chars: Vec<char> = first_line.chars().collect();
    if chars.len() <= MAX_MEMORY_TITLE_CHARS && !has_more_lines {
        return first_line.to_string();
    }
    let mut title: String = chars
        .iter()
        .take(MAX_MEMORY_TITLE_CHARS.saturating_sub(1))
        .collect();
    let trimmed_title = title.trim_end().len();
    title.truncate(trimmed_title);
    title.push('…');
    title
}

/// 纠正新文本的本地校验：空白视为未填写；超过单条正文上限返回 `TextTooLong`。
pub fn validate_correction_text(text: &str) -> Result<(), MemoryError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if scalar_len(trimmed) > MAX_MEMORY_BODY_CHARS {
        return Err(MemoryError::TextTooLong);
    }
    Ok(())
}

/// 「现在变了」结束时间校验：空白表示时间不详；超过上限或含「至今」返回 `EndTimeInvalid`。
pub fn validate_end_time(end_time: &str) -> Result<(), MemoryError> {
    let trimmed = end_time.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if scalar_len(trimmed) > MAX_MEMORY_TIME_CHARS || trimmed.contains("至今") {
        return Err(MemoryError::EndTimeInvalid);
    }
    Ok(())
}

/// 纠正表单整体校验：`Remove` 忽略文本与结束时间。
pub fn validate_user_correction(
    action: UserCorrectionAction,
    new_text: Option<&str>,
    end_time: Option<&str>,
) -> Result<(), MemoryError> {
    if let UserCorrectionAction::Remove = action {
        return Ok(());
    }
    if let Some(text) = new_text {
        validate_correction_text(text)?;
    }
    if let UserCorrectionAction::Changed = action {
        if let Some(end_time) = end_time {
            validate_end_time(end_time)?;
        }
    }
    Ok(())
}

/// 完整轮次的 FNV-1a 64 指纹：`user_text + "\0" + assistant_text`。
pub fn turn_fingerprint(user_text: &str, assistant_text: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for byte in user_text
        .bytes()
        .chain(std::iter::once(0))
        .chain(assistant_text.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

const TRANSFER_REFERENCE_TOKENS: &[&str] = &[
    "这条",
    "那条",
    "此条",
    "该条",
    "本条",
    "这个",
    "那个",
    "这些",
    "那些",
    "这件事",
    "那件事",
    "此事",
    "该事",
    "上述",
    "上文",
    "下文",
    "前述",
    "前者",
    "后者",
    "对方",
    "它",
    "它们",
    "他们",
    "她们",
    "我们",
    "他",
    "她",
    "同上",
    "见上",
    "见下",
    "如下",
    "参见",
    "详见",
    "之前提到",
    "前面提到",
    "上面提到",
    "刚才",
    "刚刚",
    "所提",
    "该内容",
    "其内容",
    "该记忆",
    "此记忆",
    "本条记忆",
    "这条记忆",
    "那条记忆",
    "其他条目",
    "其他记忆",
    "别的条目",
    "另一条",
    "另一个",
    "其余条目",
    "其余",
    "未选",
    "未选中",
    "源文件",
    "源路径",
    "来源",
    "链接",
    "索引",
    "目录",
    "编号",
    "条目",
    "文件名",
    "路径",
    "文件",
    "其中",
    "标题为",
    "标题是",
    "主题为",
    "主题是",
    "索引标题",
    "条目标题",
    "refs",
    "source",
    "origin",
    "chain",
    "batch",
    "fingerprint",
    "snapshot",
    "role_ref",
    "batch_id",
    "core.md",
    "index.md",
    "search.json",
    "corrections.md",
    "snapshot.json",
    "details/",
    "gen-",
    "role-",
    "no_backup",
    "memory/",
    "chat/",
    "transfer",
    "_",
    "://",
    "http://",
    "https://",
    "www.",
];

const TRANSFER_TITLE_AGGREGATION_TOKENS: &[&str] = &[
    "和", "与", "及", "以及", "还有", "另外", "同时", "并且", "而且", "或", "或者", "等", "、",
    "，", ",", "；", ";", "|", "/", "\\", "&", "＋", "+", "也", "还", "此外", "既", "又", "不仅",
    "：", ":",
];

const TRANSFER_BODY_AGGREGATION_TOKENS: &[&str] = &[
    "也",
    "还",
    "另外",
    "此外",
    "以及",
    "同时",
    "并且",
    "而且",
    "除此之外",
    "不仅",
    "既",
    "又",
    "或",
    "或者",
    "及",
];

fn contains_any_token(text_lower: &str, tokens: &[&str]) -> bool {
    tokens.iter().any(|token| text_lower.contains(token))
}

fn has_excess_sentences(text: &str) -> bool {
    let endings = text
        .chars()
        .filter(|character| matches!(character, '。' | '！' | '？' | '!' | '?' | '.'))
        .count();
    endings > 1 || text.contains('；') || text.contains(';')
}

/// 保守的正文支持策略：候选（标题或单个标签）的字符序列必须按顺序作为子序列出现在正文中
///（全覆盖，不只看局部二元组）；单字符候选即要求该字符出现在正文。
/// 未出现在正文中的同义改写、附加标记或第二事项会因序列无法匹配而被拒绝。
fn body_supports(body_lower: &str, candidate: &str) -> bool {
    let candidate = candidate.to_ascii_lowercase();
    let mut body_chars = body_lower.chars();
    let mut any = false;
    for needed in candidate.chars() {
        any = true;
        if !body_chars.any(|character| character == needed) {
            return false;
        }
    }
    if !any {
        return false;
    }
    true
}

fn has_body_aggregation(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    if contains_any_token(&lower, TRANSFER_BODY_AGGREGATION_TOKENS) {
        return true;
    }
    // 正文中的「和/与」只允许作为「你和/和你」「我和/和我」「你与/与你」「我与/与我」
    // 的陪伴关系出现，其余出现位置可能连接第二事项：保守拒绝。
    let stripped = body
        .replace("你和", "")
        .replace("和你", "")
        .replace("我和", "")
        .replace("和我", "")
        .replace("你与", "")
        .replace("与你", "")
        .replace("我与", "")
        .replace("与我", "");
    stripped.contains('和') || stripped.contains('与')
}

/// 共享纯函数：仅根据内容字段 `title`/`tags`/`body` 保守判定可迁移资格。
/// 原生写入/更正与后续转交副本都调用同一函数；模型自报、状态、来源、链接、角色与时间不参与。
/// 无法确认自包含或疑似标题/标签聚合、上下文引用、内部 ID/路径/索引/元数据名称时一律返回 false
///（宁可否决，不承诺语义识别）。这是词法保守判定，不是语义识别：标题与每个标签的字符序列
/// 必须按顺序作为子序列出现在正文中（全覆盖）；正文允许中文逗号/顿号、第一人称「我」与
/// 过去/现在语义词，但单句且不得命中聚合/追加/引用/内部名称信号。
pub fn transferable_content(title: &str, tags: &[String], body: &str) -> bool {
    let title = title.trim();
    let body = body.trim();
    if title.is_empty() || body.is_empty() {
        return false;
    }
    if tags.iter().any(|tag| tag.trim().is_empty()) {
        return false;
    }
    // 标题/标签必须为单行、无空白聚合；正文拒绝控制字符，但保留正常空格。
    if title
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return false;
    }
    for tag in tags {
        let tag = tag.trim();
        if tag
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
        {
            return false;
        }
    }
    if body.chars().any(char::is_control) {
        return false;
    }
    // 多个句子或分号可能把多件事写进同一条：保守拒绝。
    if has_excess_sentences(body) {
        return false;
    }
    let title_lower = title.to_ascii_lowercase();
    let body_lower = body.to_ascii_lowercase();
    if contains_any_token(&title_lower, TRANSFER_REFERENCE_TOKENS)
        || contains_any_token(&title_lower, TRANSFER_TITLE_AGGREGATION_TOKENS)
        || has_excess_sentences(title)
        || !body_supports(&body_lower, title)
    {
        return false;
    }
    if contains_any_token(&body_lower, TRANSFER_REFERENCE_TOKENS) || has_body_aggregation(body) {
        return false;
    }
    for tag in tags {
        let tag_lower = tag.trim().to_ascii_lowercase();
        if contains_any_token(&tag_lower, TRANSFER_REFERENCE_TOKENS)
            || contains_any_token(&tag_lower, TRANSFER_TITLE_AGGREGATION_TOKENS)
            || has_excess_sentences(tag.trim())
            || !body_supports(&body_lower, tag.trim())
        {
            return false;
        }
    }
    true
}

fn build_correction_entry(
    snapshot: &mut MemorySnapshot,
    text: &str,
    now: &str,
    link: CorrectionLink,
) -> Result<MemoryEntry, MemoryError> {
    let id = snapshot.allocate_entry_id();
    let title = derive_correction_title(text);
    let transferable = transferable_content(&title, &[], text);
    let mut links = MemoryLinks::default();
    match link {
        CorrectionLink::Corrects(target) => links.corrects = Some(target),
        CorrectionLink::Supersedes(target) => links.supersedes = Some(target),
    }
    Ok(MemoryEntry {
        id,
        version: 1,
        title,
        body: text.to_string(),
        kind: MemoryKind::UserStatement,
        state: MemoryState::Current,
        time: CURRENT_TIME_LABEL.to_string(),
        recorded_at: now.to_string(),
        participants: vec![USER_PARTICIPANT.to_string()],
        source: MemorySource {
            label: SOURCE_LABEL_USER_CORRECTION.to_string(),
            kind: MemorySourceKind::UserCorrection,
            refs: Vec::new(),
            verified: true,
        },
        tags: Vec::new(),
        links,
        scope: MemoryScope::Core,
        transferable,
    })
}

enum CorrectionLink {
    Corrects(String),
    Supersedes(String),
}

enum SuccessorLink {
    SupersededBy,
    CorrectedBy,
}

/// 设置 old→new 的取代/更正关系，并清理 old 之前指向的其他取代/更正条目的反向链接
/// （关系变化计入各自条目版本）。
fn set_successor_link(
    snapshot: &mut MemorySnapshot,
    old_index: usize,
    old_id: &str,
    new_id: &str,
    kind: SuccessorLink,
) -> Result<(), MemoryError> {
    let mut stale = Vec::new();
    for (position, entry) in snapshot.entries.iter().enumerate() {
        if position == old_index {
            continue;
        }
        let matches = match kind {
            SuccessorLink::SupersededBy => entry.links.supersedes.as_deref() == Some(old_id),
            SuccessorLink::CorrectedBy => entry.links.corrects.as_deref() == Some(old_id),
        };
        if matches {
            stale.push(position);
        }
    }
    for position in stale {
        match kind {
            SuccessorLink::SupersededBy => snapshot.entries[position].links.supersedes = None,
            SuccessorLink::CorrectedBy => snapshot.entries[position].links.corrects = None,
        }
        snapshot.entries[position].version = snapshot.entries[position]
            .version
            .checked_add(1)
            .ok_or(MemoryError::InvalidSnapshot)?;
    }
    match kind {
        SuccessorLink::SupersededBy => {
            snapshot.entries[old_index].links.superseded_by = Some(new_id.to_string());
        }
        SuccessorLink::CorrectedBy => {
            snapshot.entries[old_index].links.corrected_by = Some(new_id.to_string());
        }
    }
    Ok(())
}

/// 用户纠正/移除一条当前或过去条目。失败不改变输入快照。
pub fn apply_user_correction(
    snapshot: &MemorySnapshot,
    entry_id: &str,
    action: UserCorrectionAction,
    new_text: Option<&str>,
    end_time: Option<&str>,
    now: &str,
) -> Result<MemorySnapshot, MemoryError> {
    validate_snapshot(snapshot)?;
    let mut next = snapshot.clone();
    let Some(index) = next.entry_index(entry_id) else {
        return Err(MemoryError::EntryNotFound);
    };
    if !next.entries[index].is_fact() {
        return Err(MemoryError::EntryNotEditable);
    }
    let now = now.trim();
    if now.is_empty() {
        return Err(MemoryError::InvalidSnapshot);
    }
    let old_id = next.entries[index].id.clone();

    validate_user_correction(action, new_text, end_time)?;
    let text = match action {
        UserCorrectionAction::Remove => None,
        UserCorrectionAction::Mistaken | UserCorrectionAction::Changed => {
            new_text.map(str::trim).filter(|text| !text.is_empty())
        }
    };

    match action {
        UserCorrectionAction::Mistaken => {
            next.entries[index].state = MemoryState::Retracted;
            next.entries[index].version = next.entries[index]
                .version
                .checked_add(1)
                .ok_or(MemoryError::InvalidSnapshot)?;
            if let Some(text) = text {
                let new_entry = build_correction_entry(
                    &mut next,
                    text,
                    now,
                    CorrectionLink::Corrects(old_id.clone()),
                )?;
                let new_id = new_entry.id.clone();
                set_successor_link(
                    &mut next,
                    index,
                    &old_id,
                    &new_id,
                    SuccessorLink::CorrectedBy,
                )?;
                next.entries.push(new_entry);
            }
        }
        UserCorrectionAction::Changed => {
            let end = end_time.map(str::trim).filter(|text| !text.is_empty());
            let new_time = past_time(&next.entries[index].time, end);
            if scalar_len(&new_time) > MAX_MEMORY_TIME_CHARS || !has_past_semantics(&new_time) {
                return Err(MemoryError::EndTimeInvalid);
            }
            next.entries[index].state = MemoryState::Past;
            next.entries[index].time = new_time;
            next.entries[index].version = next.entries[index]
                .version
                .checked_add(1)
                .ok_or(MemoryError::InvalidSnapshot)?;
            if let Some(text) = text {
                let new_entry = build_correction_entry(
                    &mut next,
                    text,
                    now,
                    CorrectionLink::Supersedes(old_id.clone()),
                )?;
                let new_id = new_entry.id.clone();
                set_successor_link(
                    &mut next,
                    index,
                    &old_id,
                    &new_id,
                    SuccessorLink::SupersededBy,
                )?;
                next.entries.push(new_entry);
            }
        }
        UserCorrectionAction::Remove => {
            next.entries[index].state = MemoryState::Removed;
            next.entries[index].title.clear();
            next.entries[index].body.clear();
            next.entries[index].tags.clear();
            next.entries[index].participants.clear();
            next.entries[index].links = MemoryLinks::default();
            next.entries[index].time = format!("已移除（{now}）");
            next.entries[index].recorded_at = now.to_string();
            next.entries[index].version = next.entries[index]
                .version
                .checked_add(1)
                .ok_or(MemoryError::InvalidSnapshot)?;
            // 清除其他条目指向已移除条目的关系，避免链接指向 Removed。
            for (position, entry) in next.entries.iter_mut().enumerate() {
                if position == index {
                    continue;
                }
                let mut changed = false;
                if entry.links.supersedes.as_deref() == Some(old_id.as_str()) {
                    entry.links.supersedes = None;
                    changed = true;
                }
                if entry.links.superseded_by.as_deref() == Some(old_id.as_str()) {
                    entry.links.superseded_by = None;
                    changed = true;
                }
                if entry.links.corrects.as_deref() == Some(old_id.as_str()) {
                    entry.links.corrects = None;
                    changed = true;
                }
                if entry.links.corrected_by.as_deref() == Some(old_id.as_str()) {
                    entry.links.corrected_by = None;
                    changed = true;
                }
                if changed {
                    entry.version = entry
                        .version
                        .checked_add(1)
                        .ok_or(MemoryError::InvalidSnapshot)?;
                }
            }
        }
    }

    let target = &mut next.entries[index];
    target.transferable = transferable_content(&target.title, &target.tags, &target.body);
    next.memory_revision = next
        .memory_revision
        .checked_add(1)
        .ok_or(MemoryError::InvalidSnapshot)?;
    next.native_revision = next
        .native_revision
        .checked_add(1)
        .ok_or(MemoryError::InvalidSnapshot)?;
    normalize_core(&mut next);
    validate_snapshot(&next)?;
    Ok(next)
}

struct NormalizedProposal {
    title: String,
    body: String,
    kind: MemoryKind,
    time: String,
    participants: Vec<String>,
    tags: Vec<String>,
    refs: Vec<SourceRef>,
}

fn normalize_proposed(
    entry: &ProposedEntry,
    batch_turns: &HashSet<u64>,
    anchors: &BTreeMap<u64, Vec<SourceRef>>,
) -> Result<NormalizedProposal, MemoryError> {
    let title = entry.title.trim();
    let body = entry.body.trim();
    let time = entry.time.trim();
    if title.is_empty()
        || scalar_len(title) > MAX_MEMORY_TITLE_CHARS
        || title.contains(['\n', '\r'])
    {
        return Err(MemoryError::InvalidEntry);
    }
    if body.is_empty() || scalar_len(body) > MAX_MEMORY_BODY_CHARS {
        return Err(MemoryError::InvalidEntry);
    }
    if time.is_empty() || scalar_len(time) > MAX_MEMORY_TIME_CHARS || time.contains(['\n', '\r']) {
        return Err(MemoryError::InvalidEntry);
    }
    if entry.participants.len() > MAX_MEMORY_PARTICIPANTS || entry.tags.len() > MAX_MEMORY_TAGS {
        return Err(MemoryError::InvalidEntry);
    }
    let participants: Vec<String> = entry
        .participants
        .iter()
        .map(|participant| participant.trim().to_string())
        .collect();
    if participants.iter().any(|participant| {
        participant.is_empty() || scalar_len(participant) > MAX_MEMORY_PARTICIPANT_CHARS
    }) {
        return Err(MemoryError::InvalidEntry);
    }
    let tags: Vec<String> = entry
        .tags
        .iter()
        .map(|tag| tag.trim().to_string())
        .collect();
    if tags
        .iter()
        .any(|tag| tag.is_empty() || scalar_len(tag) > MAX_MEMORY_TAG_CHARS)
    {
        return Err(MemoryError::InvalidEntry);
    }
    if entry.source_turns.is_empty()
        || entry
            .source_turns
            .iter()
            .any(|turn| !batch_turns.contains(turn))
    {
        return Err(MemoryError::TurnOutOfBatch);
    }
    let mut cited = entry.source_turns.clone();
    cited.sort_unstable();
    cited.dedup();
    let mut refs = Vec::new();
    for turn in cited {
        match anchors.get(&turn) {
            Some(references) if !references.is_empty() => refs.extend(references.iter().copied()),
            _ => return Err(MemoryError::AnchorMissing),
        }
    }
    Ok(NormalizedProposal {
        title: title.to_string(),
        body: body.to_string(),
        kind: entry.kind,
        time: time.to_string(),
        participants,
        tags,
        refs,
    })
}

fn build_proposal_entry(
    snapshot: &mut MemorySnapshot,
    proposed: NormalizedProposal,
    source_label: &str,
    now: &str,
    supersedes: Option<String>,
) -> Result<MemoryEntry, MemoryError> {
    let id = snapshot.allocate_entry_id();
    let transferable = transferable_content(&proposed.title, &proposed.tags, &proposed.body);
    let links = MemoryLinks {
        supersedes,
        ..MemoryLinks::default()
    };
    Ok(MemoryEntry {
        id,
        version: 1,
        title: proposed.title,
        body: proposed.body,
        kind: proposed.kind,
        state: MemoryState::Current,
        time: proposed.time,
        recorded_at: now.to_string(),
        participants: proposed.participants,
        source: MemorySource {
            label: source_label.to_string(),
            kind: MemorySourceKind::Organize,
            refs: proposed.refs,
            verified: true,
        },
        tags: proposed.tags,
        links,
        scope: MemoryScope::Core,
        transferable,
    })
}

/// 应用用户勾选的整理提案：新增条目或把当前条目标为过去并新增当前条目。
/// 空选择不改变快照、不推进整理进度；任何失败不改变输入快照。
#[allow(clippy::too_many_arguments)]
pub fn apply_proposal_selection(
    snapshot: &MemorySnapshot,
    proposals: &[MemoryProposalDraft],
    selected: &[usize],
    batch_turns: &[u64],
    anchors: &BTreeMap<u64, Vec<SourceRef>>,
    source_label: &str,
    now: &str,
) -> Result<MemorySnapshot, MemoryError> {
    validate_snapshot(snapshot)?;
    let mut chosen = selected.to_vec();
    chosen.sort_unstable();
    chosen.dedup();
    if chosen.is_empty() {
        return Err(MemoryError::EmptySelection);
    }
    for &index in &chosen {
        if index >= proposals.len() {
            return Err(MemoryError::SelectionOutOfRange);
        }
    }
    let now = now.trim();
    if now.is_empty() {
        return Err(MemoryError::InvalidSnapshot);
    }
    let source_label = source_label.trim();
    let mut next = snapshot.clone();
    if next.entries.len() + chosen.len() > MAX_MEMORY_ENTRIES {
        return Err(MemoryError::TooManyEntries);
    }
    let batch_set: HashSet<u64> = batch_turns.iter().copied().collect();
    let original_ids: HashSet<String> = snapshot
        .entries
        .iter()
        .map(|entry| entry.id.clone())
        .collect();

    for &index in &chosen {
        match &proposals[index] {
            MemoryProposalDraft::Add { entry } => {
                let proposed = normalize_proposed(entry, &batch_set, anchors)?;
                let new_entry = build_proposal_entry(&mut next, proposed, source_label, now, None)?;
                next.entries.push(new_entry);
            }
            MemoryProposalDraft::Change {
                target_id,
                new_entry,
            } => {
                if !original_ids.contains(target_id) {
                    return Err(MemoryError::TargetNotCurrent);
                }
                let proposed = normalize_proposed(new_entry, &batch_set, anchors)?;
                let Some(target_index) =
                    next.entries.iter().position(|entry| entry.id == *target_id)
                else {
                    return Err(MemoryError::TargetNotCurrent);
                };
                if next.entries[target_index].state != MemoryState::Current {
                    return Err(MemoryError::TargetNotCurrent);
                }
                let old_time = next.entries[target_index].time.clone();
                let new_old_time = past_time(&old_time, Some(now));
                if scalar_len(&new_old_time) > MAX_MEMORY_TIME_CHARS
                    || !has_past_semantics(&new_old_time)
                {
                    return Err(MemoryError::EndTimeInvalid);
                }
                next.entries[target_index].state = MemoryState::Past;
                next.entries[target_index].time = new_old_time;
                next.entries[target_index].version = next.entries[target_index]
                    .version
                    .checked_add(1)
                    .ok_or(MemoryError::InvalidSnapshot)?;
                next.entries[target_index].transferable = transferable_content(
                    &next.entries[target_index].title,
                    &next.entries[target_index].tags,
                    &next.entries[target_index].body,
                );
                let new_id = next.allocate_entry_id();
                set_successor_link(
                    &mut next,
                    target_index,
                    target_id,
                    &new_id,
                    SuccessorLink::SupersededBy,
                )?;
                let links = MemoryLinks {
                    supersedes: Some(target_id.clone()),
                    ..MemoryLinks::default()
                };
                let transferable =
                    transferable_content(&proposed.title, &proposed.tags, &proposed.body);
                let entry = MemoryEntry {
                    id: new_id,
                    version: 1,
                    title: proposed.title,
                    body: proposed.body,
                    kind: proposed.kind,
                    state: MemoryState::Current,
                    time: proposed.time,
                    recorded_at: now.to_string(),
                    participants: proposed.participants,
                    source: MemorySource {
                        label: source_label.to_string(),
                        kind: MemorySourceKind::Organize,
                        refs: proposed.refs,
                        verified: true,
                    },
                    tags: proposed.tags,
                    links,
                    scope: MemoryScope::Core,
                    transferable,
                };
                next.entries.push(entry);
            }
        }
    }

    let mut organized: Vec<u64> = snapshot
        .organized_turns
        .iter()
        .chain(batch_turns.iter())
        .copied()
        .collect();
    organized.sort_unstable();
    organized.dedup();
    next.organized_turns = organized;
    next.memory_revision = next
        .memory_revision
        .checked_add(1)
        .ok_or(MemoryError::InvalidSnapshot)?;
    next.native_revision = next
        .native_revision
        .checked_add(1)
        .ok_or(MemoryError::InvalidSnapshot)?;
    normalize_core(&mut next);
    validate_snapshot(&next)?;
    Ok(next)
}

fn participants_text(entry: &MemoryEntry) -> String {
    if entry.participants.is_empty() {
        "（无）".to_string()
    } else {
        entry.participants.join("、")
    }
}

fn source_text(entry: &MemoryEntry) -> String {
    if entry.source.verified {
        entry.source.label.clone()
    } else {
        format!("{}（来源不可确认）", entry.source.label)
    }
}

fn render_entry_section(entry: &MemoryEntry) -> String {
    format!(
        "## {}\n- 类型：{}\n- 参与者：{}\n- 时间：{}\n- 来源：{}\n- 编号：{}\n\n{}\n",
        entry.title,
        entry.kind.label(),
        participants_text(entry),
        entry.time,
        source_text(entry),
        entry.id,
        entry.body
    )
}

/// 核心记忆 Markdown：仅核心且当前/过去条目；字段为标题、类型、参与者、时间、来源、编号、正文，
/// 不含内部来源锚点。
pub fn render_core(snapshot: &MemorySnapshot) -> String {
    let mut output = String::from("# 核心记忆\n\n");
    let entries: Vec<&MemoryEntry> = snapshot
        .entries
        .iter()
        .filter(|entry| entry.scope == MemoryScope::Core && entry.is_fact())
        .collect();
    if entries.is_empty() {
        output.push_str("（无）\n");
        return output;
    }
    for entry in entries {
        output.push_str(&render_entry_section(entry));
        output.push('\n');
    }
    output
}

/// 单条明细 Markdown，字段与核心条目一致。
pub fn render_detail(entry: &MemoryEntry) -> String {
    render_entry_section(entry)
}

fn anchors_text(refs: &[SourceRef]) -> String {
    if refs.is_empty() {
        return "无".to_string();
    }
    let mut turns: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for reference in refs {
        turns
            .entry(reference.turn_number)
            .or_default()
            .push(reference.message_id);
    }
    turns
        .into_iter()
        .map(|(turn, mut messages)| {
            messages.sort_unstable();
            messages.dedup();
            let messages = messages
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join("、");
            format!("第 {turn} 轮（消息 {messages}）")
        })
        .collect::<Vec<_>>()
        .join("；")
}

/// 已纠正与已移除记录 Markdown：Retracted 显示原说法；Removed 只显示编号、移除时间与来源锚点，
/// 绝不含正文或标题。
pub fn render_corrections(snapshot: &MemorySnapshot) -> String {
    let mut output = String::from("# 已纠正与已移除\n\n");
    let mut any = false;
    for entry in &snapshot.entries {
        match entry.state {
            MemoryState::Retracted => {
                any = true;
                output.push_str(&format!(
                    "## {}\n- 状态：之前记错了，不再作为事实\n- 类型：{}\n- 参与者：{}\n- 时间：{}\n- 来源：{}\n- 编号：{}\n\n{}\n\n",
                    entry.title,
                    entry.kind.label(),
                    participants_text(entry),
                    entry.time,
                    source_text(entry),
                    entry.id,
                    entry.body
                ));
            }
            MemoryState::Removed => {
                any = true;
                output.push_str(&format!(
                    "## {}（已移除）\n- 编号：{}\n- 移除时间：{}\n- 来源：{}\n- 来源锚点：{}\n\n",
                    entry.id,
                    entry.id,
                    entry.time,
                    source_text(entry),
                    anchors_text(&entry.source.refs)
                ));
            }
            _ => {}
        }
    }
    if !any {
        output.push_str("（无）\n");
    }
    output
}

/// 明细索引 Markdown：按首个标签分组，组内按存储顺序，列出标题、类型、时间、标签、编号与条目数。
pub fn render_index(snapshot: &MemorySnapshot) -> String {
    let topics = snapshot.detail_topics();
    let mut output = String::from("# 更多记忆（索引）\n\n");
    if topics.is_empty() {
        output.push_str("（无）\n");
        return output;
    }
    for topic in topics {
        output.push_str(&format!("## {}（{}）\n", topic.topic, topic.entries.len()));
        for entry in topic.entries {
            let tags = if entry.tags.is_empty() {
                "无".to_string()
            } else {
                entry.tags.join("、")
            };
            output.push_str(&format!(
                "- {} · 类型：{} · 时间：{} · 标签：{} · 编号：{}\n",
                entry.title,
                entry.kind.label(),
                entry.time,
                tags,
                entry.id
            ));
        }
        output.push('\n');
    }
    output
}

/// 派生检索索引 JSON：只包含当前/过去条目，绝不含已纠正/已移除的正文或标题。
pub fn render_search(snapshot: &MemorySnapshot) -> String {
    #[derive(Serialize)]
    struct SearchEntry {
        id: String,
        title: String,
        tags: Vec<String>,
    }
    #[derive(Serialize)]
    struct SearchDocument {
        built_for_native_revision: u64,
        entries: Vec<SearchEntry>,
    }
    let entries = snapshot
        .entries
        .iter()
        .filter(|entry| entry.is_fact())
        .map(|entry| SearchEntry {
            id: entry.id.clone(),
            title: entry.title.clone(),
            tags: entry.tags.clone(),
        })
        .collect();
    let document = SearchDocument {
        built_for_native_revision: snapshot.native_revision,
        entries,
    };
    serde_json::to_string(&document).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source_organize(turns: &[u64]) -> MemorySource {
        let mut refs = Vec::new();
        for turn in turns {
            refs.push(SourceRef {
                turn_number: *turn,
                message_id: turn * 2 - 1,
                fingerprint: 100 + turn,
            });
            refs.push(SourceRef {
                turn_number: *turn,
                message_id: turn * 2,
                fingerprint: 100 + turn,
            });
        }
        MemorySource {
            label: "对话整理（第 1 轮）".to_string(),
            kind: MemorySourceKind::Organize,
            refs,
            verified: true,
        }
    }

    fn user_source() -> MemorySource {
        MemorySource {
            label: SOURCE_LABEL_USER_CORRECTION.to_string(),
            kind: MemorySourceKind::UserCorrection,
            refs: Vec::new(),
            verified: true,
        }
    }

    fn entry(id: &str, state: MemoryState, scope: MemoryScope) -> MemoryEntry {
        MemoryEntry {
            id: id.to_string(),
            version: 1,
            title: "喜欢乌龙茶".to_string(),
            body: "你平时更喜欢喝乌龙茶。".to_string(),
            kind: MemoryKind::UserStatement,
            state,
            time: "现在".to_string(),
            recorded_at: "2026-12-30T10:00:00Z".to_string(),
            participants: vec![USER_PARTICIPANT.to_string()],
            source: source_organize(&[1]),
            tags: vec!["乌龙茶".to_string()],
            links: MemoryLinks::default(),
            scope,
            transferable: true,
        }
    }

    fn snapshot_with(entries: Vec<MemoryEntry>) -> MemorySnapshot {
        MemorySnapshot {
            version: MEMORY_VERSION,
            memory_revision: 1,
            native_revision: 1,
            next_entry_seq: 100,
            organized_turns: Vec::new(),
            entries,
        }
    }

    fn past_entry(id: &str) -> MemoryEntry {
        let mut value = entry(id, MemoryState::Past, MemoryScope::Detail);
        value.time = "2026-12-30（至 2026-12-31 已结束）".to_string();
        value
    }

    fn removed_entry(id: &str) -> MemoryEntry {
        let mut value = entry(id, MemoryState::Removed, MemoryScope::Detail);
        value.title.clear();
        value.body.clear();
        value.tags.clear();
        value.participants.clear();
        value.links = MemoryLinks::default();
        value.time = "已移除（2026-12-31T10:00:00Z）".to_string();
        value.recorded_at = "2026-12-31T10:00:00Z".to_string();
        value.transferable = false;
        value
    }

    fn retracted_entry(id: &str) -> MemoryEntry {
        let mut value = entry(id, MemoryState::Retracted, MemoryScope::Detail);
        value.time = "现在".to_string();
        value
    }

    fn proposals() -> Vec<MemoryProposalDraft> {
        vec![
            MemoryProposalDraft::Add {
                entry: ProposedEntry {
                    title: " 喜欢乌龙茶 ".to_string(),
                    body: " 你平时更喜欢喝乌龙茶。 ".to_string(),
                    kind: MemoryKind::UserStatement,
                    time: " 现在 ".to_string(),
                    participants: vec![" 你 ".to_string()],
                    tags: vec![" 乌龙茶 ".to_string()],
                    source_turns: vec![1],
                },
            },
            MemoryProposalDraft::Change {
                target_id: "m_99".to_string(),
                new_entry: ProposedEntry {
                    title: "现在喝绿茶".to_string(),
                    body: "你现在更喜欢喝绿茶。".to_string(),
                    kind: MemoryKind::UserStatement,
                    time: "现在".to_string(),
                    participants: vec![USER_PARTICIPANT.to_string()],
                    tags: vec![],
                    source_turns: vec![2],
                },
            },
        ]
    }

    fn anchor_map() -> BTreeMap<u64, Vec<SourceRef>> {
        let mut anchors = BTreeMap::new();
        for turn in [1u64, 2u64] {
            anchors.insert(
                turn,
                vec![
                    SourceRef {
                        turn_number: turn,
                        message_id: turn * 2 - 1,
                        fingerprint: turn,
                    },
                    SourceRef {
                        turn_number: turn,
                        message_id: turn * 2,
                        fingerprint: turn,
                    },
                ],
            );
        }
        anchors
    }

    #[test]
    fn wire_values_and_labels_match_contract() {
        assert_eq!(
            serde_json::to_string(&MemoryKind::UserStatement).unwrap(),
            "\"user_statement\""
        );
        assert_eq!(
            serde_json::to_string(&MemoryKind::RoleInference).unwrap(),
            "\"role_inference\""
        );
        assert_eq!(
            serde_json::to_string(&MemoryKind::SharedExperience).unwrap(),
            "\"shared_experience\""
        );
        for state in [
            MemoryState::Current,
            MemoryState::Past,
            MemoryState::Retracted,
            MemoryState::Removed,
        ] {
            assert!(!state.label().is_empty());
        }
        assert_eq!(MemoryKind::UserStatement.label(), "用户陈述");
        assert_eq!(MemoryKind::RoleInference.label(), "角色推断");
        assert_eq!(MemoryKind::SharedExperience.label(), "共同经历");
        assert_eq!(
            serde_json::to_string(&MemorySourceKind::Organize).unwrap(),
            "\"organize\""
        );
        assert_eq!(
            serde_json::to_string(&MemorySourceKind::UserCorrection).unwrap(),
            "\"user_correction\""
        );
        assert_eq!(
            serde_json::to_string(&MemorySourceKind::Transfer).unwrap(),
            "\"transfer\""
        );
        assert_eq!(
            serde_json::to_string(&MemoryScope::Core).unwrap(),
            "\"core\""
        );
        assert_eq!(
            serde_json::to_string(&MemoryScope::Detail).unwrap(),
            "\"detail\""
        );
        assert_eq!(
            serde_json::to_string(&MemoryScope::Transfer).unwrap(),
            "\"transfer\""
        );
        assert_eq!(MemoryScope::Transfer.label(), "转交");
        assert_eq!(USER_PARTICIPANT, "你");
        assert_eq!(SOURCE_LABEL_USER_CORRECTION, "你的更正");
    }

    #[test]
    fn combined_memory_revision_packs_native_high_and_transfer_low_without_wrap() {
        assert_eq!(combined_memory_revision(0, 0), Some(0));
        assert_eq!(combined_memory_revision(1, 2), Some((1 << 32) | 2));
        assert_eq!(
            combined_memory_revision(u32::MAX as u64, u32::MAX as u64),
            Some(u64::MAX)
        );
        assert_eq!(combined_memory_revision(u32::MAX as u64 + 1, 0), None);
        assert_eq!(combined_memory_revision(0, u32::MAX as u64 + 1), None);
        assert_eq!(combined_memory_revision(u64::MAX, 0), None);
        assert_eq!(combined_memory_revision(0, u64::MAX), None);
        // 任一部分推进都会改变组合值，且不与其他组合碰撞。
        assert_ne!(
            combined_memory_revision(1, 2),
            combined_memory_revision(2, 2)
        );
        assert_ne!(
            combined_memory_revision(1, 2),
            combined_memory_revision(1, 3)
        );
        assert_ne!(
            combined_memory_revision(1, 2),
            combined_memory_revision(2, 1)
        );
    }

    #[test]
    fn entry_ids_are_canonical_lowercase_hex() {
        assert!(is_valid_entry_id("m_0"));
        assert!(is_valid_entry_id("m_1"));
        assert!(is_valid_entry_id("m_7f3a9c"));
        assert!(is_valid_entry_id("m_ffffffffffffffff"));
        for bad in [
            "",
            "m_",
            "m_01",
            "m_A",
            "m_1A",
            "m_g",
            "m_+1",
            "x_1",
            "1",
            "m_10000000000000000",
        ] {
            assert!(!is_valid_entry_id(bad), "{bad}");
        }
    }

    #[test]
    fn turn_fingerprint_is_fnv1a64_of_user_nul_assistant() {
        // FNV-1a 64 of b"hi\0there".
        let expected = {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in b"hi\0there" {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash
        };
        assert_eq!(turn_fingerprint("hi", "there"), expected);
        assert_ne!(turn_fingerprint("a", "bc"), turn_fingerprint("ab", "c"));
    }

    #[test]
    fn valid_snapshots_and_all_states_pass_validation() {
        validate_snapshot(&MemorySnapshot::empty()).unwrap();
        let mut core = entry("m_0", MemoryState::Current, MemoryScope::Core);
        core.body = "你".to_string();
        let mut past = past_entry("m_1");
        past.links.supersedes = Some("m_0".to_string());
        core.links.superseded_by = Some("m_1".to_string());
        core.state = MemoryState::Past;
        core.time = "2026-12-30（至 2026-12-31 已结束）".to_string();
        let retracted = retracted_entry("m_2");
        let removed = removed_entry("m_3");
        let snapshot = snapshot_with(vec![core, past, retracted, removed]);
        validate_snapshot(&snapshot).unwrap();
    }

    #[test]
    fn transfer_entries_validate_as_entries_but_never_enter_native_snapshots_or_views() {
        let mut transfer = entry("t_1", MemoryState::Current, MemoryScope::Transfer);
        transfer.source = MemorySource {
            label: "来自角色『小满』的记忆（迁移）".to_string(),
            kind: MemorySourceKind::Transfer,
            refs: Vec::new(),
            verified: false,
        };
        validate_entry_fields(&transfer).unwrap();
        assert!(validate_snapshot(&snapshot_with(vec![transfer.clone()])).is_err());

        let mut native_with_transfer_source = entry("m_0", MemoryState::Current, MemoryScope::Core);
        native_with_transfer_source.source = transfer.source.clone();
        validate_entry_fields(&native_with_transfer_source).unwrap();
        assert!(validate_snapshot(&snapshot_with(vec![native_with_transfer_source])).is_err());

        let mut with_ref = transfer.clone();
        with_ref.source.refs.push(SourceRef {
            turn_number: 1,
            message_id: 1,
            fingerprint: 1,
        });
        assert!(validate_entry_fields(&with_ref).is_err());

        let mut retracted = transfer.clone();
        retracted.state = MemoryState::Retracted;
        let mut removed = transfer.clone();
        removed.state = MemoryState::Removed;
        removed.title.clear();
        removed.body.clear();
        removed.tags.clear();
        removed.participants.clear();
        removed.source.refs.push(SourceRef {
            turn_number: 1,
            message_id: 1,
            fingerprint: 1,
        });
        let snapshot = snapshot_with(vec![transfer, retracted, removed]);
        assert!(snapshot.core_view().is_empty());
        assert!(snapshot.detail_topics().is_empty());
        assert!(snapshot.corrected_view().is_empty());
        assert!(snapshot.fact_entries().is_empty());
        assert!(snapshot.removed_refs().is_empty());
    }

    #[test]
    fn validation_rejects_bad_ids_versions_and_limits() {
        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.version = 2;
        assert!(validate_snapshot(&snapshot).is_err());

        let snapshot = snapshot_with(vec![entry("bad", MemoryState::Current, MemoryScope::Core)]);
        assert!(validate_snapshot(&snapshot).is_err());

        let snapshot = snapshot_with(vec![
            entry("m_0", MemoryState::Current, MemoryScope::Core),
            entry("m_0", MemoryState::Current, MemoryScope::Detail),
        ]);
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].version = 0;
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].title = "标".repeat(MAX_MEMORY_TITLE_CHARS + 1);
        assert!(validate_snapshot(&snapshot).is_err());
        snapshot.entries[0].title = "标".repeat(MAX_MEMORY_TITLE_CHARS);
        validate_snapshot(&snapshot).unwrap();

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].body = "文".repeat(MAX_MEMORY_BODY_CHARS + 1);
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].time = "时".repeat(MAX_MEMORY_TIME_CHARS + 1);
        assert!(validate_snapshot(&snapshot).is_err());
        snapshot.entries[0].time = String::new();
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].participants = vec!["p"; MAX_MEMORY_PARTICIPANTS + 1]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].participants = vec!["p".repeat(MAX_MEMORY_PARTICIPANT_CHARS + 1)];
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].tags = vec!["t".to_string(); MAX_MEMORY_TAGS + 1];
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].tags = vec!["t".repeat(MAX_MEMORY_TAG_CHARS + 1)];
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].title = "  ".to_string();
        assert!(validate_snapshot(&snapshot).is_err());
        snapshot.entries[0].title = "标题\n换行".to_string();
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot = snapshot_with(
            (0..=MAX_MEMORY_ENTRIES)
                .map(|index| {
                    let mut value = entry(
                        &format!("m_{index:x}"),
                        MemoryState::Retracted,
                        MemoryScope::Detail,
                    );
                    value.body = "小".to_string();
                    value.links = MemoryLinks::default();
                    value
                })
                .collect(),
        );
        assert_eq!(
            validate_snapshot(&snapshot),
            Err(MemoryError::TooManyEntries)
        );
        snapshot.entries.pop();
        validate_snapshot(&snapshot).unwrap();
    }

    #[test]
    fn past_time_must_have_past_semantics_and_no_zhijin() {
        for time in ["现在", "2026-12-30 至今", "2026-12-30"] {
            let mut snapshot =
                snapshot_with(vec![entry("m_0", MemoryState::Past, MemoryScope::Detail)]);
            snapshot.entries[0].time = time.to_string();
            assert!(validate_snapshot(&snapshot).is_err(), "{time}");
        }
        for time in [
            "2026-12-30（至 2026-12-31 已结束）",
            "过去",
            "2026-12 以前",
            "时间不详（已结束）",
        ] {
            let mut snapshot =
                snapshot_with(vec![entry("m_0", MemoryState::Past, MemoryScope::Detail)]);
            snapshot.entries[0].time = time.to_string();
            validate_snapshot(&snapshot).unwrap();
        }
    }

    #[test]
    fn removed_entries_must_be_cleared_and_retract_keeps_original() {
        let mut removed = removed_entry("m_0");
        let snapshot = snapshot_with(vec![removed.clone()]);
        validate_snapshot(&snapshot).unwrap();

        removed.title = "残留".to_string();
        assert!(validate_snapshot(&snapshot_with(vec![removed.clone()])).is_err());
        removed.title.clear();
        removed.tags = vec!["残留".to_string()];
        assert!(validate_snapshot(&snapshot_with(vec![removed.clone()])).is_err());
        removed.tags.clear();
        removed.links.corrected_by = Some("m_1".to_string());
        assert!(validate_snapshot(&snapshot_with(vec![
            removed.clone(),
            retracted_entry("m_1"),
        ]))
        .is_err());

        let mut retracted = retracted_entry("m_1");
        retracted.time = "2026-12-30 至今".to_string();
        // Retracted 保留原 time，不要求过去语义。
        validate_snapshot(&snapshot_with(vec![retracted])).unwrap();
    }

    #[test]
    fn source_rules_are_validated() {
        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        assert!(validate_snapshot(&snapshot).is_ok());

        snapshot.entries[0].source.verified = false;
        assert!(validate_snapshot(&snapshot).is_err());
        snapshot.entries[0].source = source_organize(&[1]);
        snapshot.entries[0].source.label = "整理".to_string();
        assert!(validate_snapshot(&snapshot).is_err());
        snapshot.entries[0].source.label = "对话整理（第 1 轮）".to_string();
        snapshot.entries[0].source.refs.push(SourceRef {
            turn_number: 1,
            message_id: 1,
            fingerprint: 0,
        });
        assert!(validate_snapshot(&snapshot).is_err());
        snapshot.entries[0].source = source_organize(&[1]);
        snapshot.entries[0].source.refs[0].turn_number = 0;
        assert!(validate_snapshot(&snapshot).is_err());

        let mut snapshot =
            snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        snapshot.entries[0].source = user_source();
        validate_snapshot(&snapshot).unwrap();
        snapshot.entries[0].source.verified = false;
        assert!(validate_snapshot(&snapshot).is_err());
        snapshot.entries[0].source = user_source();
        snapshot.entries[0].source.label = "更正".to_string();
        assert!(validate_snapshot(&snapshot).is_err());
        snapshot.entries[0].source = user_source();
        snapshot.entries[0].source.refs = source_organize(&[1]).refs;
        assert!(validate_snapshot(&snapshot).is_err());
    }

    #[test]
    fn links_must_be_mutual_present_non_removed_and_acyclic() {
        let mut first = entry("m_0", MemoryState::Current, MemoryScope::Core);
        let mut second = entry("m_1", MemoryState::Current, MemoryScope::Detail);
        first.links.superseded_by = Some("m_1".to_string());
        let snapshot = snapshot_with(vec![first.clone(), second.clone()]);
        assert!(validate_snapshot(&snapshot).is_err());

        second.links.supersedes = Some("m_0".to_string());
        first.state = MemoryState::Past;
        first.time = "过去".to_string();
        let snapshot = snapshot_with(vec![first.clone(), second.clone()]);
        validate_snapshot(&snapshot).unwrap();

        // 自链与目标缺失。
        let mut self_link = entry("m_0", MemoryState::Current, MemoryScope::Core);
        self_link.links.corrects = Some("m_0".to_string());
        self_link.links.corrected_by = Some("m_0".to_string());
        assert!(validate_snapshot(&snapshot_with(vec![self_link])).is_err());

        let mut missing = entry("m_0", MemoryState::Current, MemoryScope::Core);
        missing.links.supersedes = Some("m_99".to_string());
        assert!(validate_snapshot(&snapshot_with(vec![missing])).is_err());

        // 链环：m_0 ← m_1 ← m_0。
        let mut a = entry("m_0", MemoryState::Current, MemoryScope::Core);
        let mut b = entry("m_1", MemoryState::Current, MemoryScope::Detail);
        a.links.superseded_by = Some("m_1".to_string());
        a.links.supersedes = Some("m_1".to_string());
        b.links.superseded_by = Some("m_0".to_string());
        b.links.supersedes = Some("m_0".to_string());
        assert!(validate_snapshot(&snapshot_with(vec![a, b])).is_err());

        // 目标为 Removed 不允许。
        let mut current = entry("m_0", MemoryState::Current, MemoryScope::Core);
        let old = removed_entry("m_1");
        current.links.supersedes = Some("m_1".to_string());
        assert!(validate_snapshot(&snapshot_with(vec![current, old])).is_err());
    }

    #[test]
    fn core_limit_is_enforced_and_normalize_moves_earliest_facts_only() {
        let mut first = entry("m_0", MemoryState::Current, MemoryScope::Core);
        first.body = "a".repeat(300);
        let mut second = entry("m_1", MemoryState::Current, MemoryScope::Core);
        second.body = "b".repeat(300);
        let mut third = entry("m_2", MemoryState::Current, MemoryScope::Core);
        third.body = "c".repeat(300);
        let mut fourth = entry("m_3", MemoryState::Current, MemoryScope::Core);
        fourth.body = "d".repeat(300);
        let mut retracted = retracted_entry("m_4");
        retracted.scope = MemoryScope::Core;
        retracted.body = "r".repeat(300);
        let mut snapshot = snapshot_with(vec![first, second, third, fourth, retracted]);
        snapshot.memory_revision = 3;
        snapshot.native_revision = 3;
        // 超过 1000 未 normalize 的快照校验失败。
        assert!(validate_snapshot(&snapshot).is_err());
        normalize_core(&mut snapshot);
        validate_snapshot(&snapshot).unwrap();
        // 最早的核心事实 m_0 移入明细；其余保持核心；Retracted 不计入且不改 scope。
        assert_eq!(snapshot.entries[0].scope, MemoryScope::Detail);
        assert_eq!(snapshot.entries[1].scope, MemoryScope::Core);
        assert_eq!(snapshot.entries[2].scope, MemoryScope::Core);
        assert_eq!(snapshot.entries[3].scope, MemoryScope::Core);
        assert_eq!(snapshot.entries[4].scope, MemoryScope::Core);
        assert_eq!(snapshot.entries[0].version, 1);
        assert_eq!(snapshot.memory_revision, 3);

        // 正好 1000 不移动。
        let mut snapshot = snapshot_with(vec![{
            let mut value = entry("m_0", MemoryState::Current, MemoryScope::Core);
            value.body = "x".repeat(1000);
            value
        }]);
        normalize_core(&mut snapshot);
        assert_eq!(snapshot.entries[0].scope, MemoryScope::Core);
    }

    #[test]
    fn past_time_rewrites_or_marks_unknown_without_zhijin() {
        assert_eq!(past_time("现在", Some("2026-12-31")), "至 2026-12-31");
        assert_eq!(
            past_time("2026-12-30 至今", Some("2026-12-31")),
            "2026-12-30 至 2026-12-31"
        );
        assert_eq!(
            past_time("2026-12-30", Some("2026-12-31")),
            "2026-12-30（至 2026-12-31 已结束）"
        );
        assert_eq!(past_time("现在", None), "时间不详（已结束）");
        assert_eq!(
            past_time("2026-12-30 至今", None),
            "2026-12-30 时间不详（已结束）"
        );
        assert_eq!(
            past_time("2026-12-30", None),
            "2026-12-30（时间不详（已结束））"
        );
        assert!(!past_time("现在", Some("2026-12-31")).contains("现在"));
        assert!(!past_time("2026-12-30 至今", Some("2026-12-31")).contains("至今"));
        for result in [
            past_time("现在", Some("2026-12-31")),
            past_time("2026-12-30 至今", None),
            past_time("2026-12-30", Some("2026-12-31")),
            past_time("2026-12-30", None),
        ] {
            assert!(has_past_semantics(&result), "{result}");
        }
        // 结束时间中的「至今」不进入结果。
        assert!(!past_time("现在", Some("至今")).contains("至今"));
    }

    #[test]
    fn correction_title_uses_first_line_and_never_exceeds_limit() {
        assert_eq!(derive_correction_title("喜欢喝绿茶"), "喜欢喝绿茶");
        assert_eq!(derive_correction_title(" 第一行 \n第二行 "), "第一行…");
        let long = "标".repeat(100);
        let title = derive_correction_title(&long);
        assert_eq!(title.chars().count(), MAX_MEMORY_TITLE_CHARS);
        assert!(title.ends_with('…'));
        assert_eq!(title.chars().take(79).collect::<String>(), "标".repeat(79));
        let exact = "标".repeat(MAX_MEMORY_TITLE_CHARS);
        assert_eq!(derive_correction_title(&exact), exact);
        let over = format!("{exact}多");
        assert_eq!(
            derive_correction_title(&over).chars().count(),
            MAX_MEMORY_TITLE_CHARS
        );
    }

    #[test]
    fn mistaken_correction_retracts_and_links_new_user_statement() {
        let snapshot = snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Mistaken,
            Some(" 我实际上喜欢咖啡 "),
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(updated.memory_revision, snapshot.memory_revision + 1);
        assert_eq!(updated.native_revision, snapshot.native_revision + 1);
        let old = &updated.entries[0];
        assert_eq!(old.state, MemoryState::Retracted);
        assert_eq!(old.version, 2);
        assert_eq!(old.title, "喜欢乌龙茶");
        assert_eq!(old.body, "你平时更喜欢喝乌龙茶。");
        assert_eq!(old.links.corrected_by.as_deref(), Some("m_64"));
        let new = &updated.entries[1];
        assert_eq!(new.id, "m_64");
        assert_eq!(new.version, 1);
        assert_eq!(new.state, MemoryState::Current);
        assert_eq!(new.kind, MemoryKind::UserStatement);
        assert_eq!(new.title, "我实际上喜欢咖啡");
        assert_eq!(new.body, "我实际上喜欢咖啡");
        assert_eq!(new.time, "现在");
        assert_eq!(new.recorded_at, "2026-12-31T10:00:00Z");
        assert_eq!(new.participants, vec!["你".to_string()]);
        assert_eq!(new.source.label, "你的更正");
        assert_eq!(new.source.kind, MemorySourceKind::UserCorrection);
        assert!(new.source.verified);
        assert!(new.source.refs.is_empty());
        assert_eq!(new.links.corrects.as_deref(), Some("m_0"));
        assert_eq!(new.scope, MemoryScope::Core);
        validate_snapshot(&updated).unwrap();
        // 失败不改变原快照。
        assert_eq!(snapshot.entries[0].state, MemoryState::Current);
    }

    #[test]
    fn mistaken_without_text_keeps_body_and_does_not_create_entry() {
        let snapshot = snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Mistaken,
            Some("   "),
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(updated.entries.len(), 1);
        assert_eq!(updated.entries[0].state, MemoryState::Retracted);
        assert_eq!(updated.entries[0].version, 2);
        assert!(updated.entries[0].links.is_empty());
        validate_snapshot(&updated).unwrap();
    }

    #[test]
    fn changed_correction_marks_past_with_end_time_and_links_new_entry() {
        let snapshot = snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Changed,
            Some("现在喜欢绿茶"),
            Some(" 2026-12-31 "),
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        let old = &updated.entries[0];
        assert_eq!(old.state, MemoryState::Past);
        assert_eq!(old.version, 2);
        assert_eq!(old.time, "至 2026-12-31");
        assert!(!old.time.contains("至今"));
        assert_eq!(old.links.superseded_by.as_deref(), Some("m_64"));
        let new = &updated.entries[1];
        assert_eq!(new.state, MemoryState::Current);
        assert_eq!(new.time, "现在");
        assert_eq!(new.links.supersedes.as_deref(), Some("m_0"));
        assert_eq!(new.source.kind, MemorySourceKind::UserCorrection);
        validate_snapshot(&updated).unwrap();
    }

    #[test]
    fn changed_without_end_time_marks_time_unknown_and_no_new_entry_is_allowed() {
        let snapshot = snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);
        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Changed,
            None,
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(updated.entries.len(), 1);
        let old = &updated.entries[0];
        assert_eq!(old.state, MemoryState::Past);
        assert_eq!(old.time, "时间不详（已结束）");
        assert!(!old.time.contains("至今"));
        assert!(!old.time.contains("现在"));
        assert_eq!(old.version, 2);
        validate_snapshot(&updated).unwrap();

        let empty_end = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Changed,
            None,
            Some("   "),
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(empty_end.entries[0].time, "时间不详（已结束）");
    }

    #[test]
    fn remove_clears_content_and_links_and_keeps_source_anchor() {
        let mut old = entry("m_0", MemoryState::Past, MemoryScope::Detail);
        old.time = "2026-12-30（至 2026-12-31 已结束）".to_string();
        let mut newer = entry("m_1", MemoryState::Current, MemoryScope::Core);
        newer.links.supersedes = Some("m_0".to_string());
        old.links.superseded_by = Some("m_1".to_string());
        let mut other = entry("m_2", MemoryState::Current, MemoryScope::Core);
        other.tags = vec!["其他".to_string()];
        let snapshot = snapshot_with(vec![old, newer, other]);

        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Remove,
            Some("这条会被忽略即使超长".repeat(50).as_str()),
            Some("不应使用"),
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        let removed = &updated.entries[0];
        assert_eq!(removed.state, MemoryState::Removed);
        assert_eq!(removed.title, "");
        assert_eq!(removed.body, "");
        assert!(removed.tags.is_empty());
        assert!(removed.participants.is_empty());
        assert!(removed.links.is_empty());
        assert_eq!(removed.time, "已移除（2026-12-31T10:00:00Z）");
        assert_eq!(removed.recorded_at, "2026-12-31T10:00:00Z");
        assert_eq!(removed.version, 2);
        assert_eq!(removed.source.label, "对话整理（第 1 轮）");
        assert_eq!(removed.source.kind, MemorySourceKind::Organize);
        assert!(removed.source.verified);
        assert_eq!(removed.source.refs, source_organize(&[1]).refs);
        // 指向被移除条目的链接被清除且版本前进。
        let survivor = &updated.entries[1];
        assert!(survivor.links.supersedes.is_none());
        assert_eq!(survivor.version, 2);
        assert_eq!(updated.entries[2].version, 1);
        assert_eq!(updated.memory_revision, 2);
        validate_snapshot(&updated).unwrap();
    }

    #[test]
    fn correction_errors_and_snapshot_immutability() {
        let snapshot = snapshot_with(vec![
            entry("m_0", MemoryState::Current, MemoryScope::Core),
            retracted_entry("m_1"),
            removed_entry("m_2"),
        ]);
        assert_eq!(
            apply_user_correction(
                &snapshot,
                "m_99",
                UserCorrectionAction::Mistaken,
                None,
                None,
                "now"
            ),
            Err(MemoryError::EntryNotFound)
        );
        for id in ["m_1", "m_2"] {
            assert_eq!(
                apply_user_correction(
                    &snapshot,
                    id,
                    UserCorrectionAction::Mistaken,
                    None,
                    None,
                    "now"
                ),
                Err(MemoryError::EntryNotEditable)
            );
        }
        let too_long = "长".repeat(MAX_MEMORY_BODY_CHARS + 1);
        assert_eq!(
            apply_user_correction(
                &snapshot,
                "m_0",
                UserCorrectionAction::Mistaken,
                Some(&too_long),
                None,
                "now"
            ),
            Err(MemoryError::TextTooLong)
        );
        let too_long_end = "久".repeat(MAX_MEMORY_TIME_CHARS + 1);
        assert_eq!(
            apply_user_correction(
                &snapshot,
                "m_0",
                UserCorrectionAction::Changed,
                None,
                Some(&too_long_end),
                "now"
            ),
            Err(MemoryError::EndTimeInvalid)
        );
        assert_eq!(
            apply_user_correction(
                &snapshot,
                "m_0",
                UserCorrectionAction::Changed,
                None,
                Some("至今"),
                "now"
            ),
            Err(MemoryError::EndTimeInvalid)
        );
        // 原快照保持不变。
        assert_eq!(snapshot.entries[0].state, MemoryState::Current);
        assert_eq!(snapshot.memory_revision, 1);
        validate_snapshot(&snapshot).unwrap();
    }

    #[test]
    fn change_on_past_entry_replaces_previous_successor_link_and_versions() {
        let mut older = entry("m_0", MemoryState::Past, MemoryScope::Detail);
        older.time = "过去".to_string();
        let mut current = entry("m_1", MemoryState::Current, MemoryScope::Core);
        current.links.supersedes = Some("m_0".to_string());
        older.links.superseded_by = Some("m_1".to_string());
        let snapshot = snapshot_with(vec![older, current]);

        // 对已经过去且被 m_1 取代的 m_0 再更正为「现在变了」并新建 m_64：
        // 旧关系 m_1.supersedes=m_0 被清除（m_1.version+1），m_0 只被 m_64 取代。
        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Changed,
            Some("现在的状态"),
            Some("2026-12-31"),
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        let old = &updated.entries[0];
        assert_eq!(old.state, MemoryState::Past);
        assert_eq!(old.version, 2);
        assert_eq!(old.links.superseded_by.as_deref(), Some("m_64"));
        let previous = &updated.entries[1];
        assert!(previous.links.supersedes.is_none());
        assert_eq!(previous.version, 2);
        let new = &updated.entries[2];
        assert_eq!(new.id, "m_64");
        assert_eq!(new.links.supersedes.as_deref(), Some("m_0"));
        validate_snapshot(&updated).unwrap();
    }

    #[test]
    fn proposal_add_creates_entries_with_organized_source_and_trimmed_fields() {
        let snapshot = MemorySnapshot {
            memory_revision: 2,
            native_revision: 2,
            next_entry_seq: 0,
            ..MemorySnapshot::empty()
        };
        let draft = vec![proposals()[0].clone()];
        let anchors = anchor_map();
        let updated = apply_proposal_selection(
            &snapshot,
            &draft,
            &[0],
            &[1],
            &anchors,
            " 对话整理（第 1 轮） ",
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(updated.memory_revision, 3);
        assert_eq!(updated.native_revision, 3);
        assert_eq!(updated.organized_turns, vec![1]);
        let entry = &updated.entries[0];
        assert_eq!(entry.id, "m_0");
        assert_eq!(entry.version, 1);
        assert_eq!(entry.state, MemoryState::Current);
        assert_eq!(entry.title, "喜欢乌龙茶");
        assert_eq!(entry.body, "你平时更喜欢喝乌龙茶。");
        assert_eq!(entry.time, "现在");
        assert_eq!(entry.recorded_at, "2026-12-31T10:00:00Z");
        assert_eq!(entry.participants, vec!["你".to_string()]);
        assert_eq!(entry.tags, vec!["乌龙茶".to_string()]);
        assert_eq!(entry.source.label, "对话整理（第 1 轮）");
        assert_eq!(entry.source.kind, MemorySourceKind::Organize);
        assert!(entry.source.verified);
        assert_eq!(entry.source.refs, anchors[&1]);
        assert!(entry.links.is_empty());
        assert_eq!(entry.scope, MemoryScope::Core);
        validate_snapshot(&updated).unwrap();
    }

    #[test]
    fn proposal_change_marks_target_past_and_links_new_current() {
        let snapshot = MemorySnapshot {
            memory_revision: 2,
            native_revision: 2,
            next_entry_seq: 10,
            entries: vec![entry("m_99", MemoryState::Current, MemoryScope::Core)],
            ..MemorySnapshot::empty()
        };
        let draft = vec![proposals()[1].clone()];
        let anchors = anchor_map();
        let updated = apply_proposal_selection(
            &snapshot,
            &draft,
            &[0],
            &[2],
            &anchors,
            "对话整理（第 2 轮）",
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(updated.entries.len(), 2);
        let old = &updated.entries[0];
        assert_eq!(old.id, "m_99");
        assert_eq!(old.state, MemoryState::Past);
        assert_eq!(old.version, 2);
        assert_eq!(old.time, "至 2026-12-31T10:00:00Z");
        assert_eq!(old.links.superseded_by.as_deref(), Some("m_a"));
        let new = &updated.entries[1];
        assert_eq!(new.id, "m_a");
        assert_eq!(new.version, 1);
        assert_eq!(new.state, MemoryState::Current);
        assert_eq!(new.links.supersedes.as_deref(), Some("m_99"));
        assert_eq!(new.title, "现在喝绿茶");
        assert_eq!(updated.organized_turns, vec![2]);
        validate_snapshot(&updated).unwrap();
    }

    #[test]
    fn proposal_selection_only_applies_selected_and_marks_whole_batch() {
        let mut current = entry("m_99", MemoryState::Current, MemoryScope::Core);
        current.tags = vec!["旧".to_string()];
        let snapshot = MemorySnapshot {
            memory_revision: 5,
            native_revision: 5,
            next_entry_seq: 0,
            entries: vec![current],
            ..MemorySnapshot::empty()
        };
        let draft = proposals();
        let anchors = anchor_map();
        // 选中第 2 项（Change），第 1 项 Add 不选中。
        let updated = apply_proposal_selection(
            &snapshot,
            &draft,
            &[1, 1, 0],
            &[3, 1, 2],
            &anchors,
            "对话整理（第 1–3 轮）",
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        // 选中项去重并按索引升序应用：Add 先 m_0 追加，Change 后 m_1 追加。
        assert_eq!(updated.entries.len(), 3);
        assert_eq!(updated.entries[1].id, "m_0");
        assert_eq!(updated.entries[2].id, "m_1");
        assert_eq!(updated.entries[2].links.supersedes.as_deref(), Some("m_99"));
        assert_eq!(updated.organized_turns, vec![1, 2, 3]);
        assert_eq!(updated.memory_revision, 6);
        validate_snapshot(&updated).unwrap();

        // 只选 Change：batch_turns 仍全部计入已整理。
        let snapshot2 = MemorySnapshot {
            memory_revision: 5,
            native_revision: 5,
            next_entry_seq: 0,
            entries: snapshot.entries.clone(),
            ..MemorySnapshot::empty()
        };
        let updated = apply_proposal_selection(
            &snapshot2,
            &draft,
            &[1],
            &[2, 4],
            &anchors,
            "对话整理（第 2、4 轮）",
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(updated.entries.len(), 2);
        assert_eq!(updated.entries[1].id, "m_0");
        assert_eq!(updated.organized_turns, vec![2, 4]);
    }

    #[test]
    fn proposal_selection_errors_leave_snapshot_unchanged() {
        let mut current = entry("m_99", MemoryState::Current, MemoryScope::Core);
        current.version = 3;
        let snapshot = MemorySnapshot {
            memory_revision: 2,
            native_revision: 2,
            next_entry_seq: 0,
            entries: vec![current],
            ..MemorySnapshot::empty()
        };
        let draft = proposals();
        let anchors = anchor_map();

        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &draft,
                &[],
                &[1, 2],
                &anchors,
                "对话整理（第 1–2 轮）",
                "2026-12-31T10:00:00Z"
            ),
            Err(MemoryError::EmptySelection)
        );
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &draft,
                &[2],
                &[1, 2],
                &anchors,
                "对话整理（第 1–2 轮）",
                "2026-12-31T10:00:00Z"
            ),
            Err(MemoryError::SelectionOutOfRange)
        );

        // source_turns 不在批次内 / 为空。
        let mut out_of_batch = draft.clone();
        if let MemoryProposalDraft::Add { entry } = &mut out_of_batch[0] {
            entry.source_turns = vec![9];
        }
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &out_of_batch,
                &[0],
                &[1, 2],
                &anchors,
                "对话整理（第 1–2 轮）",
                "now"
            ),
            Err(MemoryError::TurnOutOfBatch)
        );
        let mut empty_turns = draft.clone();
        if let MemoryProposalDraft::Add { entry } = &mut empty_turns[0] {
            entry.source_turns = vec![];
        }
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &empty_turns,
                &[0],
                &[1, 2],
                &anchors,
                "对话整理（第 1–2 轮）",
                "now"
            ),
            Err(MemoryError::TurnOutOfBatch)
        );

        // 锚点缺失。
        let mut no_anchor = anchor_map();
        no_anchor.remove(&1);
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &draft,
                &[0],
                &[1, 2],
                &no_anchor,
                "对话整理（第 1–2 轮）",
                "now"
            ),
            Err(MemoryError::AnchorMissing)
        );

        // Change 目标不存在/非 Current/重复。
        let mut missing_target = draft.clone();
        if let MemoryProposalDraft::Change { target_id, .. } = &mut missing_target[1] {
            *target_id = "m_abc".to_string();
        }
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &missing_target,
                &[1],
                &[2],
                &anchors,
                "对话整理（第 2 轮）",
                "now"
            ),
            Err(MemoryError::TargetNotCurrent)
        );
        let mut past_target = snapshot.clone();
        past_target.entries[0].state = MemoryState::Past;
        past_target.entries[0].time = "过去".to_string();
        assert_eq!(
            apply_proposal_selection(
                &past_target,
                &draft,
                &[1],
                &[2],
                &anchors,
                "对话整理（第 2 轮）",
                "now"
            ),
            Err(MemoryError::TargetNotCurrent)
        );
        let duplicate_change = vec![draft[1].clone(), draft[1].clone()];
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &duplicate_change,
                &[0, 1],
                &[2],
                &anchors,
                "对话整理（第 2 轮）",
                "now"
            ),
            Err(MemoryError::TargetNotCurrent)
        );

        // 非法提案字段。
        let mut bad = draft.clone();
        if let MemoryProposalDraft::Add { entry } = &mut bad[0] {
            entry.title = "  ".to_string();
        }
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &bad,
                &[0],
                &[1],
                &anchors,
                "对话整理（第 1 轮）",
                "now"
            ),
            Err(MemoryError::InvalidEntry)
        );
        let mut bad = draft.clone();
        if let MemoryProposalDraft::Add { entry } = &mut bad[0] {
            entry.body = "长".repeat(MAX_MEMORY_BODY_CHARS + 1);
        }
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &bad,
                &[0],
                &[1],
                &anchors,
                "对话整理（第 1 轮）",
                "now"
            ),
            Err(MemoryError::InvalidEntry)
        );
        let mut bad = draft.clone();
        if let MemoryProposalDraft::Add { entry } = &mut bad[0] {
            entry.title = "标题\n换行".to_string();
        }
        assert_eq!(
            apply_proposal_selection(
                &snapshot,
                &bad,
                &[0],
                &[1],
                &anchors,
                "对话整理（第 1 轮）",
                "now"
            ),
            Err(MemoryError::InvalidEntry)
        );

        // 原快照不变。
        assert_eq!(snapshot.entries[0].state, MemoryState::Current);
        assert_eq!(snapshot.entries[0].version, 3);
        assert_eq!(snapshot.memory_revision, 2);
        assert!(snapshot.organized_turns.is_empty());
        validate_snapshot(&snapshot).unwrap();
    }

    #[test]
    fn proposal_selection_normalizes_core_and_rejects_entry_overflow() {
        let snapshot = MemorySnapshot {
            memory_revision: 0,
            native_revision: 0,
            next_entry_seq: 0,
            ..MemorySnapshot::empty()
        };
        let anchors = anchor_map();
        let mut entries = Vec::new();
        for index in 0..4u64 {
            entries.push(MemoryProposalDraft::Add {
                entry: ProposedEntry {
                    title: format!("事项{index}"),
                    body: "记".repeat(300),
                    kind: MemoryKind::UserStatement,
                    time: "现在".to_string(),
                    participants: vec!["你".to_string()],
                    tags: vec![],
                    source_turns: vec![1],
                },
            });
        }
        let updated = apply_proposal_selection(
            &snapshot,
            &entries,
            &[0, 1, 2, 3],
            &[1],
            &anchors,
            "对话整理（第 1 轮）",
            "now",
        )
        .unwrap();
        // 1200 > 1000：最早的核心条目移入明细。
        assert_eq!(updated.entries[0].scope, MemoryScope::Detail);
        assert_eq!(updated.entries[1].scope, MemoryScope::Core);
        validate_snapshot(&updated).unwrap();

        // 500 条上限：已有 499 条时选 2 条新增 → TooManyEntries。
        let existing: Vec<MemoryEntry> = (0..499)
            .map(|index| {
                let mut value = entry(
                    &format!("m_{index:x}"),
                    MemoryState::Retracted,
                    MemoryScope::Detail,
                );
                value.body = "旧".to_string();
                value.links = MemoryLinks::default();
                value
            })
            .collect();
        let full = MemorySnapshot {
            memory_revision: 0,
            native_revision: 0,
            next_entry_seq: 0,
            entries: existing,
            ..MemorySnapshot::empty()
        };
        assert_eq!(
            apply_proposal_selection(
                &full,
                &entries,
                &[0, 1],
                &[1],
                &anchors,
                "对话整理（第 1 轮）",
                "now"
            ),
            Err(MemoryError::TooManyEntries)
        );
    }

    #[test]
    fn views_sanitize_removed_and_group_details_by_first_tag() {
        let mut core_past = entry("m_0", MemoryState::Past, MemoryScope::Core);
        core_past.time = "过去".to_string();
        core_past.tags = vec!["核心".to_string()];
        let core_current = entry("m_1", MemoryState::Current, MemoryScope::Core);
        let mut detail_a = entry("m_2", MemoryState::Current, MemoryScope::Detail);
        detail_a.tags = vec!["旅行".to_string(), "计划".to_string()];
        let mut detail_b = entry("m_3", MemoryState::Current, MemoryScope::Detail);
        detail_b.tags = vec![];
        let mut detail_c = entry("m_4", MemoryState::Current, MemoryScope::Detail);
        detail_c.tags = vec!["旅行".to_string()];
        let retracted = retracted_entry("m_5");
        let removed = removed_entry("m_6");
        let snapshot = snapshot_with(vec![
            core_past,
            detail_a,
            detail_b,
            core_current,
            detail_c,
            retracted,
            removed,
        ]);

        let core = snapshot.core_view();
        assert_eq!(
            core.iter().map(|view| view.id.as_str()).collect::<Vec<_>>(),
            vec!["m_0", "m_1"]
        );

        let topics = snapshot.detail_topics();
        assert_eq!(topics.len(), 2);
        assert_eq!(topics[0].topic, "旅行");
        assert_eq!(
            topics[0]
                .entries
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["m_2", "m_4"]
        );
        assert_eq!(topics[1].topic, "其他");
        assert_eq!(topics[1].entries[0].id, "m_3");

        let corrected = snapshot.corrected_view();
        assert_eq!(corrected.len(), 2);
        assert_eq!(corrected[0].id, "m_5");
        assert_eq!(corrected[0].title, "喜欢乌龙茶");
        assert_eq!(corrected[1].id, "m_6");
        assert_eq!(corrected[1].title, "");
        assert_eq!(corrected[1].body, "");
        assert!(corrected[1].tags.is_empty());
        assert!(corrected[1].participants.is_empty());
        assert!(corrected[1].links.is_empty());
        assert_eq!(corrected[1].source_label, "对话整理（第 1 轮）");
        assert_eq!(corrected[1].time, "已移除（2026-12-31T10:00:00Z）");
        assert_eq!(corrected[1].state, MemoryState::Removed);

        let views = snapshot
            .detail_views(&["m_4".to_string(), "m_2".to_string()])
            .unwrap();
        assert_eq!(views[0].id, "m_4");
        assert_eq!(views[1].id, "m_2");
        assert_eq!(snapshot.detail_views(&[]), Some(vec![]));
        assert!(snapshot.detail_views(&["m_1".to_string()]).is_none());
        assert!(snapshot.detail_views(&["m_5".to_string()]).is_none());
        assert!(snapshot.detail_views(&["m_6".to_string()]).is_none());
        assert!(snapshot.detail_views(&["m_99".to_string()]).is_none());

        let facts = snapshot.fact_entries();
        assert_eq!(
            facts
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["m_0", "m_2", "m_3", "m_1", "m_4"]
        );
        let removed_refs = snapshot.removed_refs();
        assert_eq!(removed_refs, source_organize(&[1]).refs);
    }

    #[test]
    fn markdown_renderers_expose_readable_fields_and_never_leak_removed_content() {
        let mut core = entry("m_0", MemoryState::Current, MemoryScope::Core);
        core.title = "核心标题".to_string();
        core.body = "核心正文".to_string();
        core.tags = vec!["核心标签".to_string()];
        core.source.refs = source_organize(&[1]).refs;
        let mut detail = entry("m_1", MemoryState::Current, MemoryScope::Detail);
        detail.title = "明细标题".to_string();
        detail.body = "明细正文".to_string();
        detail.tags = vec!["主题甲".to_string(), "别名".to_string()];
        let mut detail_untagged = entry("m_2", MemoryState::Current, MemoryScope::Detail);
        detail_untagged.title = "未分类标题".to_string();
        detail_untagged.tags = vec![];
        let mut retracted = retracted_entry("m_3");
        retracted.title = "误记标题".to_string();
        retracted.body = "误记正文".to_string();
        let mut removed = removed_entry("m_4");
        removed.title = "移除标题".to_string();
        removed.body = "移除正文".to_string();
        let snapshot = snapshot_with(vec![core, detail, detail_untagged, retracted, removed]);
        let snapshot = MemorySnapshot {
            native_revision: 7,
            ..snapshot
        };

        let core_md = render_core(&snapshot);
        for needle in [
            "# 核心记忆",
            "## 核心标题",
            "- 类型：用户陈述",
            "- 参与者：你",
            "- 时间：现在",
            "- 来源：对话整理（第 1 轮）",
            "- 编号：m_0",
            "核心正文",
        ] {
            assert!(core_md.contains(needle), "{needle}");
        }
        assert!(!core_md.contains("明细正文"));
        assert!(!core_md.contains("误记正文"));
        assert!(!core_md.contains("移除正文"));
        // 核心不显示内部 refs / fingerprint。
        assert!(!core_md.contains("fingerprint"));
        assert!(!core_md.contains("消息"));

        let detail_md = render_detail(&snapshot.entries[1]);
        assert!(detail_md.contains("## 明细标题"));
        assert!(detail_md.contains("明细正文"));
        assert!(detail_md.contains("- 编号：m_1"));

        let corrections_md = render_corrections(&snapshot);
        assert!(corrections_md.contains("之前记错了，不再作为事实"));
        assert!(corrections_md.contains("误记标题"));
        assert!(corrections_md.contains("误记正文"));
        assert!(corrections_md.contains("## m_4（已移除）"));
        assert!(corrections_md.contains("- 移除时间：已移除（2026-12-31T10:00:00Z）"));
        assert!(corrections_md.contains("第 1 轮（消息 1、2）"));
        assert!(!corrections_md.contains("移除标题"));
        assert!(!corrections_md.contains("移除正文"));
        assert!(!corrections_md.contains("核心正文"));
        assert!(!corrections_md.contains("明细正文"));

        let index_md = render_index(&snapshot);
        assert!(index_md.contains("## 主题甲（1）"));
        assert!(index_md
            .contains("- 明细标题 · 类型：用户陈述 · 时间：现在 · 标签：主题甲、别名 · 编号：m_1"));
        assert!(index_md.contains("## 其他（1）"));
        assert!(index_md.contains("未分类标题"));
        assert!(!index_md.contains("核心标题"));
        assert!(!index_md.contains("误记标题"));
        assert!(!index_md.contains("移除标题"));
        assert!(!index_md.contains("移除正文"));

        let search: serde_json::Value = serde_json::from_str(&render_search(&snapshot)).unwrap();
        assert_eq!(search["built_for_native_revision"], 7);
        let entries = search["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["id"], "m_0");
        assert_eq!(entries[0]["title"], "核心标题");
        assert_eq!(entries[0]["tags"][0], "核心标签");
        assert_eq!(entries[1]["id"], "m_1");
        assert_eq!(entries[2]["id"], "m_2");
        let search_text = render_search(&snapshot);
        assert!(!search_text.contains("误记"));
        assert!(!search_text.contains("移除标题"));
        assert!(!search_text.contains("移除正文"));
        assert!(!search_text.contains("明细正文"));

        // 没有条目时输出固定空占位。
        let empty = MemorySnapshot::empty();
        assert!(render_core(&empty).contains("（无）"));
        assert!(render_corrections(&empty).contains("（无）"));
        assert!(render_index(&empty).contains("（无）"));
        let search_empty: serde_json::Value = serde_json::from_str(&render_search(&empty)).unwrap();
        assert_eq!(search_empty["built_for_native_revision"], 0);
        assert!(search_empty["entries"].as_array().unwrap().is_empty());
    }

    #[test]
    fn snapshot_serde_roundtrips_and_rejects_unknown_fields() {
        let snapshot = snapshot_with(vec![
            entry("m_0", MemoryState::Current, MemoryScope::Core),
            retracted_entry("m_1"),
            removed_entry("m_2"),
        ]);
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        let parsed: MemorySnapshot = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed, snapshot);
        validate_snapshot(&parsed).unwrap();

        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("unknown".to_string(), serde_json::Value::Bool(true));
        assert!(serde_json::from_value::<MemorySnapshot>(value).is_err());
    }

    #[test]
    fn transferable_content_accepts_self_contained_and_rejects_references_aggregation_and_internal_names(
    ) {
        // 正例：自包含、单句；标题与标签的字符序列是正文子序列（可跳过中间字），
        // 允许中文逗号/顿号、第一人称「我」与「之前/现在」语义，允许多个受支持标签。
        for (title, tags, body) in [
            ("喜欢喝乌龙茶", vec!["乌龙茶"], "你平时更喜欢喝乌龙茶。"),
            ("喜欢乌龙茶", vec!["乌龙茶"], "你喜欢喝乌龙茶。"),
            ("海棠医院", vec![], "你去过海棠医院。"),
            ("喜欢喝乌龙茶", vec!["喜欢乌龙茶"], "你平时更喜欢喝乌龙茶。"),
            ("阿禾喜欢散步", vec!["散步"], "阿禾喜欢和你一起散步。"),
            ("周末去公园", vec!["公园"], "你和阿禾周末去了公园。"),
            ("喜欢猫", vec![], "你喜欢猫。"),
            ("喜欢猫", vec!["猫"], "你喜欢猫。"),
            ("喜欢猫", vec!["猫", "喜欢猫"], "你喜欢猫。"),
            ("喜欢喝乌龙茶", vec!["乌龙茶"], "你现在更喜欢喝乌龙茶。"),
            ("喜欢喝咖啡", vec!["咖啡"], "你之前更喜欢喝咖啡。"),
            (
                "喜欢乌龙茶",
                vec!["乌龙茶"],
                "你之前喜欢咖啡，现在喜欢乌龙茶。",
            ),
            ("喜欢咖啡", vec!["咖啡"], "我实际上喜欢咖啡。"),
            ("周末去公园", vec!["公园"], "我和阿禾周末去了公园。"),
            ("去了北京", vec!["北京"], "你去了北京、上海。"),
        ] {
            let tags: Vec<String> = tags.into_iter().map(str::to_string).collect();
            assert!(
                transferable_content(title, &tags, body),
                "{title} / {tags:?} / {body}"
            );
        }

        // 反例：空字段、上下文代词、追加/聚合、多句、未受支持标签/标题、
        // 标题尾部夹带第二事项、内部 ID/路径/索引/元数据名称与空白/控制字符。
        let cases: Vec<(&str, Vec<&str>, &str)> = vec![
            ("", vec![], "你喜欢猫。"),
            ("喜欢猫", vec![], ""),
            ("喜欢猫", vec![""], "你喜欢猫。"),
            ("关于那件事", vec![], "你喜欢猫。"),
            ("喜欢猫", vec![], "她说的那件事。"),
            ("喜欢猫", vec![], "他喜欢猫。"),
            ("喜欢猫", vec![], "我们喜欢猫。"),
            ("喜欢猫", vec![], "你喜欢猫，也喜欢狗。"),
            ("喜欢猫", vec![], "你喜欢猫，还喜欢狗。"),
            ("喜欢猫", vec![], "你喜欢猫。你喜欢狗。"),
            ("喜欢猫", vec![], "你喜欢猫；喜欢狗。"),
            ("喜欢猫和狗", vec![], "你喜欢猫。"),
            ("喜欢猫、狗", vec![], "你喜欢猫。"),
            ("喜欢猫", vec!["猫和狗"], "你喜欢猫。"),
            ("喜欢猫", vec!["猫", "狗"], "你喜欢猫。"),
            ("喜欢猫", vec!["来源"], "你喜欢猫。"),
            ("喜欢猫 狗", vec![], "你喜欢猫。"),
            ("喜欢猫", vec!["猫 狗"], "你喜欢猫。"),
            ("喜欢猫", vec![], "参见 details/m_1.md。"),
            ("m_7f3a9c", vec![], "你喜欢猫。"),
            ("喜欢猫", vec![], "详见 index.md 的条目。"),
            ("喜欢猫", vec![], "你保存了文件。"),
            ("喜欢猫", vec![], "上面提到的内容。"),
            ("喜欢猫", vec![], "origin 里的内容。"),
            ("喜欢猫", vec![], "SOURCE refs 相关。"),
            ("喜欢猫", vec![], "你喜欢猫\n你喜欢狗。"),
            ("周末和阿禾去公园", vec![], "你和阿禾周末去了公园。"),
            // 标题或单个标签夹带正文不支持的第二事项：拒绝。
            ("喜欢乌龙茶", vec!["海棠医院"], "你喜欢喝乌龙茶。"),
            ("海棠医院", vec!["乌龙茶"], "你喜欢喝乌龙茶。"),
            ("喜欢猫", vec![], "你喜欢喝乌龙茶。"),
            // 长标题尾部附加短标记：子序列必须全覆盖，拒绝。
            ("喜欢喝乌龙茶海棠医院", vec![], "你平时更喜欢喝乌龙茶。"),
            (
                "喜欢喝乌龙茶",
                vec!["乌龙茶海棠医院"],
                "你平时更喜欢喝乌龙茶。",
            ),
            // 正文中未出现在允许陪伴短语中的和/与或聚合词：拒绝。
            ("喜欢乌龙茶", vec!["乌龙茶"], "你喜欢乌龙茶和猫。"),
            ("喜欢乌龙茶", vec!["乌龙茶"], "你喜欢乌龙茶与猫。"),
            ("喜欢乌龙茶", vec!["乌龙茶"], "你喜欢乌龙茶及猫。"),
        ];
        for (title, tags, body) in cases {
            let tags: Vec<String> = tags.into_iter().map(str::to_string).collect();
            assert!(
                !transferable_content(title, &tags, body),
                "{title} / {tags:?} / {body}"
            );
        }
    }

    #[test]
    fn proposal_saves_compute_transferable_and_ignore_model_claims() {
        let snapshot = MemorySnapshot::empty();
        let drafts = vec![
            MemoryProposalDraft::Add {
                entry: ProposedEntry {
                    title: "喜欢猫".to_string(),
                    body: "你喜欢猫。".to_string(),
                    kind: MemoryKind::UserStatement,
                    time: "现在".to_string(),
                    participants: vec!["你".to_string()],
                    tags: vec![],
                    source_turns: vec![1],
                },
            },
            MemoryProposalDraft::Add {
                entry: ProposedEntry {
                    title: "喜欢乌龙茶和猫".to_string(),
                    body: "你喜欢乌龙茶，也喜欢猫。".to_string(),
                    kind: MemoryKind::UserStatement,
                    time: "现在".to_string(),
                    participants: vec!["你".to_string()],
                    tags: vec!["乌龙茶".to_string(), "猫".to_string()],
                    source_turns: vec![1],
                },
            },
            MemoryProposalDraft::Add {
                entry: ProposedEntry {
                    title: "关于那件事".to_string(),
                    body: "她说的那件事。".to_string(),
                    kind: MemoryKind::UserStatement,
                    time: "现在".to_string(),
                    participants: vec!["你".to_string()],
                    tags: vec![],
                    source_turns: vec![1],
                },
            },
        ];
        let anchors = anchor_map();
        let updated = apply_proposal_selection(
            &snapshot,
            &drafts,
            &[0, 1, 2],
            &[1],
            &anchors,
            "对话整理（第 1 轮）",
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert!(updated.entries[0].transferable);
        assert!(!updated.entries[1].transferable);
        assert!(!updated.entries[2].transferable);
        validate_snapshot(&updated).unwrap();

        // Change 目标与新增条目都按内容字段重算；旧条内容不变则保持 true。
        let target = entry("m_99", MemoryState::Current, MemoryScope::Core);
        let snapshot = MemorySnapshot {
            memory_revision: 1,
            native_revision: 1,
            next_entry_seq: 100,
            entries: vec![target],
            ..MemorySnapshot::empty()
        };
        let draft = vec![proposals()[1].clone()];
        let updated = apply_proposal_selection(
            &snapshot,
            &draft,
            &[0],
            &[2],
            &anchors,
            "对话整理（第 2 轮）",
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert!(updated.entries[0].transferable);
        assert!(updated.entries[1].transferable);

        // 模型自报 transferable（额外字段）整份拒绝；ProposedEntry 与草稿都没有该字段。
        let claimed_entry = r#"{"title":"喜欢猫","body":"你喜欢猫。","kind":"user_statement","time":"现在","participants":["你"],"tags":[],"source_turns":[1],"transferable":true}"#;
        assert!(serde_json::from_str::<ProposedEntry>(claimed_entry).is_err());
        let claimed_draft = r#"{"op":"add","entry":{"title":"喜欢猫","body":"你喜欢猫。","kind":"user_statement","time":"现在","participants":["你"],"tags":[],"source_turns":[1],"transferable":true}}"#;
        assert!(serde_json::from_str::<MemoryProposalDraft>(claimed_draft).is_err());
    }

    #[test]
    fn user_correction_recomputes_transferable_for_new_old_and_removed_entries() {
        let snapshot = snapshot_with(vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]);

        // 更正新条目按纯函数判定：自包含（含第一人称「我」）为 true，上下文指代为 false。
        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Mistaken,
            Some("你实际上喜欢咖啡"),
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert!(updated.entries[0].transferable);
        assert!(updated.entries[1].transferable);
        assert_eq!(updated.entries[1].body, "你实际上喜欢咖啡");

        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Mistaken,
            Some("我实际上喜欢咖啡"),
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert!(updated.entries[0].transferable);
        assert!(updated.entries[1].transferable);

        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Mistaken,
            Some("她说的那件事"),
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert!(!updated.entries[1].transferable);

        let updated = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Changed,
            Some("现在喜欢绿茶"),
            Some("2026-12-31"),
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert!(updated.entries[0].transferable);
        assert!(updated.entries[1].transferable);

        // 更正时重算并写回存储值（即使输入快照的存储值陈旧）。
        let mut stale = entry("m_0", MemoryState::Current, MemoryScope::Core);
        stale.transferable = false;
        let stale_snapshot = snapshot_with(vec![stale]);
        let updated = apply_user_correction(
            &stale_snapshot,
            "m_0",
            UserCorrectionAction::Changed,
            None,
            Some("2026-12-31"),
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert!(updated.entries[0].transferable);

        // 不再记住：清空正文后为 false；非自包含旧条目保持 false。
        let mut bad = entry("m_0", MemoryState::Current, MemoryScope::Core);
        bad.title = "关于那件事".to_string();
        bad.body = "她说的那件事。".to_string();
        bad.tags.clear();
        bad.transferable = false;
        let bad_snapshot = snapshot_with(vec![bad]);
        let retracted = apply_user_correction(
            &bad_snapshot,
            "m_0",
            UserCorrectionAction::Mistaken,
            None,
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(retracted.entries[0].state, MemoryState::Retracted);
        assert!(!retracted.entries[0].transferable);
        let removed = apply_user_correction(
            &snapshot,
            "m_0",
            UserCorrectionAction::Remove,
            None,
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert_eq!(removed.entries[0].state, MemoryState::Removed);
        assert!(!removed.entries[0].transferable);
        validate_snapshot(&removed).unwrap();
    }

    #[test]
    fn views_and_serde_return_stored_transferable_without_recompute() {
        // 存储值是权威：内容满足判定但存储为 false，视图/序列化原样返回 false。
        let mut stored_false = entry("m_0", MemoryState::Current, MemoryScope::Core);
        assert!(transferable_content(
            &stored_false.title,
            &stored_false.tags,
            &stored_false.body
        ));
        stored_false.transferable = false;
        assert!(!stored_false.view().transferable);
        let view_json = serde_json::to_value(stored_false.view()).unwrap();
        assert_eq!(view_json["transferable"], serde_json::Value::Bool(false));
        let entry_json = serde_json::to_value(&stored_false).unwrap();
        assert_eq!(entry_json["transferable"], serde_json::Value::Bool(false));
        let parsed_entry: MemoryEntry = serde_json::from_value(entry_json.clone()).unwrap();
        assert_eq!(parsed_entry, stored_false);
        let parsed_view: MemoryEntryView = serde_json::from_value(view_json).unwrap();
        assert!(!parsed_view.transferable);
        // 存储值不一致的快照仍可接受（校验不重算），视图仍返回存储值。
        validate_snapshot(&snapshot_with(vec![stored_false.clone()])).unwrap();

        // 内容不满足判定但存储为 true：视图/序列化原样返回 true。
        let mut stored_true = entry("m_1", MemoryState::Current, MemoryScope::Core);
        stored_true.title = "关于那件事".to_string();
        stored_true.body = "她说的那件事。".to_string();
        stored_true.tags.clear();
        assert!(!transferable_content(
            &stored_true.title,
            &stored_true.tags,
            &stored_true.body
        ));
        stored_true.transferable = true;
        assert!(stored_true.view().transferable);
        let view_json = serde_json::to_value(stored_true.view()).unwrap();
        assert_eq!(view_json["transferable"], serde_json::Value::Bool(true));
        assert_eq!(
            serde_json::to_value(&stored_true).unwrap()["transferable"],
            serde_json::Value::Bool(true)
        );
        validate_snapshot(&snapshot_with(vec![stored_true])).unwrap();

        // 缺失或非布尔 transferable 的 JSON 不被接受。
        let value = serde_json::to_value(&stored_false).unwrap();
        let mut missing = value.as_object().unwrap().clone();
        missing.remove("transferable");
        assert!(serde_json::from_value::<serde_json::Value>(value.clone()).is_ok());
        assert!(serde_json::from_value::<MemoryEntry>(serde_json::Value::Object(missing)).is_err());
        let mut wrong = value.as_object().unwrap().clone();
        wrong.insert(
            "transferable".to_string(),
            serde_json::Value::String("true".to_string()),
        );
        assert!(serde_json::from_value::<MemoryEntry>(serde_json::Value::Object(wrong)).is_err());
        let mut snapshot_value = serde_json::to_value(snapshot_with(vec![stored_false])).unwrap();
        snapshot_value["entries"][0]
            .as_object_mut()
            .unwrap()
            .remove("transferable");
        assert!(serde_json::from_value::<MemorySnapshot>(snapshot_value).is_err());

        // Removed 视图保持存储的 false（清空内容后为 false）。
        let removed = removed_entry("m_2");
        assert!(!removed.transferable);
        assert!(!removed.view().transferable);
    }

    #[test]
    fn split_entries_keep_only_own_markers_and_transferable() {
        let snapshot = MemorySnapshot::empty();
        let draft = vec![
            MemoryProposalDraft::Add {
                entry: ProposedEntry {
                    title: "喜欢乌龙茶".to_string(),
                    body: "你喜欢乌龙茶。".to_string(),
                    kind: MemoryKind::UserStatement,
                    time: "现在".to_string(),
                    participants: vec!["你".to_string()],
                    tags: vec!["乌龙茶".to_string()],
                    source_turns: vec![1],
                },
            },
            MemoryProposalDraft::Add {
                entry: ProposedEntry {
                    title: "喜欢猫".to_string(),
                    body: "你喜欢猫。".to_string(),
                    kind: MemoryKind::UserStatement,
                    time: "现在".to_string(),
                    participants: vec!["你".to_string()],
                    tags: vec!["猫".to_string()],
                    source_turns: vec![2],
                },
            },
        ];
        let anchors = anchor_map();
        let updated = apply_proposal_selection(
            &snapshot,
            &draft,
            &[0, 1],
            &[1, 2],
            &anchors,
            "对话整理（第 1–2 轮）",
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        let first = &updated.entries[0];
        let second = &updated.entries[1];
        assert!(first.transferable);
        assert!(second.transferable);
        assert!(first.title.contains("乌龙茶") && first.tags == vec!["乌龙茶".to_string()]);
        assert!(!first.title.contains("猫") && !first.body.contains("猫"));
        assert!(first.tags.iter().all(|tag| !tag.contains("猫")));
        assert!(second.title.contains("猫") && second.tags == vec!["猫".to_string()]);
        assert!(!second.title.contains("乌龙茶") && !second.body.contains("乌龙茶"));
        assert!(second.tags.iter().all(|tag| !tag.contains("乌龙茶")));
        assert_eq!(first.source.refs, anchors[&1]);
        assert_eq!(second.source.refs, anchors[&2]);
        validate_snapshot(&updated).unwrap();

        // 合并两个独立事项的标题/正文/多标签被保守判为不可转交。
        assert!(!transferable_content(
            "喜欢乌龙茶和猫",
            &["乌龙茶".to_string(), "猫".to_string()],
            "你喜欢乌龙茶，也喜欢猫。"
        ));
        assert!(!transferable_content(
            "喜欢乌龙茶",
            &["乌龙茶".to_string(), "猫".to_string()],
            "你喜欢乌龙茶。"
        ));
    }
}
