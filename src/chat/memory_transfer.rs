//! 一次用户选择对应一批独立副本。只接收当前角色的选项和目标转交区，
//! 不读取原始对话或上游角色。批次、目标新 ID 和 UTC 时刻由控制器在预览时固定。

use super::memory::{
    self, MemoryEntry, MemoryError, MemoryKind, MemoryLinks, MemorySource, MemoryState,
    UserCorrectionAction,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attribution {
    Transfer,
    CorrectedTransfer,
}

impl Attribution {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Transfer => "转交",
            Self::CorrectedTransfer => "更正并转交",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hop {
    pub from: Role,
    pub to: Role,
    pub transferred_at: String,
    pub batch_id: String,
    pub attribution: Attribution,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub original_role: Role,
    pub original_recorded_at: String,
    pub original_source_verified: bool,
    pub transferred_from: Role,
    pub transferred_at: String,
    pub chain: Vec<Hop>,
}

// 与 controller::now_utc_iso8601 相同的定宽 UTC 格式，校验后可直接比较。
fn valid_time(s: &str) -> bool {
    if s.len() != 20 || !s.is_ascii() {
        return false;
    }
    let mut digits = *b"0000-00-00T00:00:00Z";
    for (byte, expected) in s.bytes().zip(&mut digits) {
        if *expected == b'0' {
            if !byte.is_ascii_digit() {
                return false;
            }
            *expected = byte - b'0';
        } else if byte != *expected {
            return false;
        }
    }
    let pair = |i: usize| 10 * digits[i] + digits[i + 1];
    let year = u16::from(pair(0)) * 100 + u16::from(pair(2));
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match pair(5) {
        2 => 28 + u8::from(leap),
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    (1..=days).contains(&pair(8)) && pair(11) < 24 && pair(14) < 60 && pair(17) < 60
}

impl Origin {
    fn valid(&self, holder: u64, entry: &MemoryEntry) -> bool {
        let (Some(first), Some(last)) = (self.chain.first(), self.chain.last()) else {
            return false;
        };
        if first.from != self.original_role
            || first.attribution != Attribution::Transfer
            || last.from != self.transferred_from
            || last.to.id != holder
            || last.transferred_at != self.transferred_at
            || self.original_source_verified != entry.source.verified
            || !valid_time(&self.original_recorded_at)
            || !valid_time(&entry.recorded_at)
            || entry.recorded_at < self.original_recorded_at
        {
            return false;
        }
        // 名称是每跳当时的快照；改名不能打断连续性或绕过环检测。
        let mut seen = HashSet::from([first.from.id]);
        let mut previous = first.from.id;
        let mut at = &self.original_recorded_at;
        for hop in &self.chain {
            if hop.from.id != previous
                || !seen.insert(hop.to.id)
                || hop.from.name.trim().is_empty()
                || hop.to.name.trim().is_empty()
                || hop.batch_id.trim().is_empty()
                || !valid_time(&hop.transferred_at)
                || &hop.transferred_at < at
            {
                return false;
            }
            previous = hop.to.id;
            at = &hop.transferred_at;
        }
        true
    }

    pub(crate) fn label(&self) -> String {
        let mut text = format!("来自角色『{}』的记忆（迁移", self.original_role.name);
        for hop in self.chain.iter().skip(1) {
            text.push_str(&format!(
                "；经角色『{}』{}",
                hop.from.name,
                hop.attribution.label()
            ));
        }
        text.push('）');
        text
    }

    /// 可读迁移归属与完整链（原角色、形成/转交时间、可确认性、每跳链与边界声明）；
    /// 不含内部 refs、batch 或路径，供目标页与 #26 视图复用。
    pub(crate) fn readable(&self, entry: &MemoryEntry) -> String {
        let mut text =
            format!(
            "原角色：{}；原形成时间：{}；原来源可确认：{}；直接来源：{}；转交时间：{}；转交链：",
            self.original_role.name,
            self.original_recorded_at,
            if self.original_source_verified { "是" } else { "否" },
            self.transferred_from.name,
            self.transferred_at,
        );
        for hop in &self.chain {
            text.push_str(&format!(
                "{} → {}（{}，{}）；",
                hop.from.name,
                hop.to.name,
                hop.transferred_at,
                hop.attribution.label()
            ));
        }
        text.push_str("独立副本，本角色没有亲历。");
        match entry.kind {
            MemoryKind::RoleInference => text.push_str(&format!(
                "{}的推断未经用户确认，不作为已证实事实。",
                self.original_role.name
            )),
            MemoryKind::SharedExperience => text.push_str(&format!(
                "经历的参与者：{}。",
                entry.participants.join("、")
            )),
            MemoryKind::UserStatement => text.push_str("内容是用户当时的陈述。"),
        }
        text
    }
}

/// 独立副本。归属和资格由转交区持有，不将载荷送入原生快照或整理。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferCopy {
    pub entry: MemoryEntry,
    pub origin: Origin,
    // 本地发生过更正；下一跳写入归属后重置，不能从形成时间推断。
    pub corrected_here: bool,
}

impl TransferCopy {
    pub(super) fn valid(&self, holder: u64) -> bool {
        self.entry.scope == memory::MemoryScope::Transfer
            && self.entry.source.kind == memory::MemorySourceKind::Transfer
            && self.entry.source.refs.is_empty()
            && self.origin.valid(holder, &self.entry)
            && self.entry.source.label == self.origin.label()
            && if self.corrected_here {
                self.entry.recorded_at >= self.origin.transferred_at
            } else {
                // 没有任何更正时，形成时间只能是首跳原始时间。
                self.entry.recorded_at <= self.origin.transferred_at
                    && (self.entry.recorded_at == self.origin.original_recorded_at
                        || self
                            .origin
                            .chain
                            .iter()
                            .any(|h| h.attribution == Attribution::CorrectedTransfer))
            }
    }

    /// #32 仅取条目可读内容和这两个字符串；不序列化条目、关系或内部来源链。
    /// 已被取代的过去版本仍可按过去语境读取，与继续转交资格分开。
    pub fn projection(&self, holder: u64) -> Option<(&MemoryEntry, String, String)> {
        (self.entry.is_fact() && self.entry.source.verified && self.valid(holder))
            .then(|| self.projection_text())
    }

    /// #32 选取投影：非事实副本（retracted/removed）返回 Some，保留原 state 供 #32 记入
    /// Removed/Corrected；事实但来源不可确认或链无效返回 None（来源无法确认）。
    /// 事实路径直接复用 `projection`，不维护第二套事实/来源/链校验。
    pub(super) fn selection_projection(
        &self,
        holder: u64,
    ) -> Option<(&MemoryEntry, String, String)> {
        if !self.entry.is_fact() {
            return Some(self.projection_text());
        }
        self.projection(holder)
    }

    fn projection_text(&self) -> (&MemoryEntry, String, String) {
        (
            &self.entry,
            self.origin.label(),
            self.origin.readable(&self.entry),
        )
    }

    pub fn markdown(&self, holder: u64) -> Option<String> {
        let e = &self.entry;
        if !self.valid(holder) || !e.is_fact() {
            return None;
        }
        let state = match (e.state, e.kind) {
            (MemoryState::Past, _) => "过去（已变化）",
            (_, MemoryKind::SharedExperience) => "共同经历",
            _ => "当前",
        };
        let verified = if e.source.verified {
            "是"
        } else {
            "否；来源不可确认；目标不会把它当作事实"
        };
        Some(format!("# {}\n\n- 类型：{}\n- 来源：{}\n- 来源可确认：{}\n- 参与者：{}\n- 时间：{}\n- 记录时间：{}\n- 状态：{}\n- 标签：{}\n\n{}\n\n> {}",
            e.title, e.kind.label(), self.origin.label(), verified, e.participants.join("、"), e.time,
            e.recorded_at, state, e.tags.join("、"), e.body, self.origin.readable(e)))
    }
}

fn structurally_safe(e: &MemoryEntry) -> bool {
    // 结构校验只约束 title/tags；body 的内部 ID、路径、聚合等由 #31 transferable_content 负责，
    // 不因普通 `/`、`_`、日期等正常正文被误挡。
    std::iter::once(&e.title).chain(&e.tags).all(|text| {
        !text.contains(['[', ']', '<', '>', '/', '\\', '_'])
            && !text.to_ascii_lowercase().contains(".md")
            && !text.contains("索引")
            && !text.contains("目录")
    })
}

#[derive(Clone, Copy)]
pub enum Source<'a> {
    Native(&'a MemoryEntry),
    Received(&'a TransferCopy),
}

impl<'a> Source<'a> {
    pub fn entry(self) -> &'a MemoryEntry {
        match self {
            Self::Native(entry) => entry,
            Self::Received(copy) => &copy.entry,
        }
    }

    pub fn candidate(self, holder: u64) -> bool {
        let e = self.entry();
        if !e.is_fact()
            || !e.transferable
            || e.version == 0
            || e.id.is_empty()
            || !valid_time(&e.recorded_at)
            || !structurally_safe(e)
            || !memory::transferable_content(&e.title, &e.tags, &e.body)
        {
            return false;
        }
        // 被更新版本取代或被更正的旧版本不进入候选；Native 与 Received 一致。
        if e.links.superseded_by.is_some() || e.links.corrected_by.is_some() {
            return false;
        }
        match self {
            Self::Native(_) => {
                e.scope != memory::MemoryScope::Transfer
                    && e.source.kind != memory::MemorySourceKind::Transfer
            }
            Self::Received(copy) => copy.valid(holder),
        }
    }

    fn permits(self, target: u64) -> bool {
        match self {
            Self::Native(_) => true,
            Self::Received(copy) => copy
                .origin
                .chain
                .iter()
                .all(|hop| hop.from.id != target && hop.to.id != target),
        }
    }
}

/// 在已有角色列表上过滤，混合多选时排除各链角色的并集。
pub fn targets<'a>(holder: u64, selected: &[Source<'_>], roles: &'a [Role]) -> Vec<&'a Role> {
    if selected.is_empty() || !selected.iter().all(|s| s.candidate(holder)) {
        return Vec::new();
    }
    roles
        .iter()
        .filter(|r| r.id != holder && selected.iter().all(|s| s.permits(r.id)))
        .collect()
}

pub struct Batch<'a> {
    pub from: &'a Role,
    pub to: &'a Role,
    pub at: &'a str,
    pub id: &'a str,
}

/// 目标转交区新 ID：`t_` 加非空 ASCII 字母数字，与原生 `m_` 命名空间分开。
pub fn valid_copy_id(id: &str) -> bool {
    id.strip_prefix("t_")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[derive(Clone, PartialEq, Eq)]
pub struct Duplicate {
    pub id: String,
    pub version: u64,
    pub different_route: bool,
}

/// 仅用于预览与确认比对；写入只取 duplicate 为空的 copy，源键不持久化。
#[derive(Clone, PartialEq, Eq)]
pub struct PreviewItem {
    pub source_id: String,
    pub source_version: u64,
    pub copy: TransferCopy,
    pub duplicate: Option<Duplicate>,
}

impl TransferCopy {
    pub(super) fn duplicate_of(&self, existing: &Self) -> Option<Duplicate> {
        let a = &self.entry;
        let b = &existing.entry;
        let same = self.origin.original_role.id == existing.origin.original_role.id
            && self.origin.original_source_verified == existing.origin.original_source_verified
            && a.source.verified == b.source.verified
            && a.kind == b.kind
            && a.participants == b.participants
            && a.time == b.time
            && a.state == b.state
            && a.title == b.title
            && a.tags == b.tags
            && a.body == b.body;
        same.then(|| Duplicate {
            id: b.id.clone(),
            version: b.version,
            different_route: self.origin.chain.iter().map(|h| h.from.id).ne(existing
                .origin
                .chain
                .iter()
                .map(|h| h.from.id)),
        })
    }
}

impl Batch<'_> {
    /// 确认时由控制器按固定的目标 ID/批次/时间重算，逐项相等才可提交。
    /// 角色、服务、修订与清除代次的核对由调用方负责。
    pub fn preview(
        &self,
        selected: &[(Source<'_>, String)],
        existing: &[TransferCopy],
    ) -> Option<Vec<PreviewItem>> {
        if selected.is_empty()
            || self.from.id == self.to.id
            || !valid_time(self.at)
            || self.id.trim().is_empty()
            || existing.iter().any(|copy| {
                copy.origin
                    .chain
                    .last()
                    .is_some_and(|h| h.batch_id == self.id)
            })
        {
            return None;
        }
        let mut source_ids = HashSet::new();
        let mut allocated: HashSet<_> = existing.iter().map(|c| c.entry.id.as_str()).collect();
        let valid_existing: Vec<_> = existing.iter().filter(|c| c.valid(self.to.id)).collect();
        let mut rows: Vec<PreviewItem> = Vec::with_capacity(selected.len());
        for (source, id) in selected {
            let e = source.entry();
            if !source_ids.insert(&e.id)
                || !allocated.insert(id)
                || !valid_copy_id(id)
                || *id == e.id
                || !source.candidate(self.from.id)
                || !source.permits(self.to.id)
            {
                return None;
            }
            let copy = self.independent(*source, id);
            if !copy.entry.transferable || !copy.valid(self.to.id) {
                return None;
            }
            let duplicate = valid_existing
                .iter()
                .copied()
                .chain(
                    rows.iter()
                        .filter(|r| r.duplicate.is_none())
                        .map(|r| &r.copy),
                )
                .find_map(|c| copy.duplicate_of(c));
            rows.push(PreviewItem {
                source_id: e.id.clone(),
                source_version: e.version,
                copy,
                duplicate,
            });
        }
        Some(rows)
    }

    /// 源修订和目标清除代次通过后复核预览。全重复或任一项变化均不返回写入批次。
    pub fn confirm(
        &self,
        preview: &[PreviewItem],
        selected: &[(Source<'_>, String)],
        existing: &[TransferCopy],
    ) -> Option<Vec<TransferCopy>> {
        let rows = self.preview(selected, existing)?;
        if rows != preview {
            return None;
        }
        let new: Vec<_> = rows
            .into_iter()
            .filter(|r| r.duplicate.is_none())
            .map(|r| r.copy)
            .collect();
        (!new.is_empty()).then_some(new)
    }

    fn independent(&self, source: Source<'_>, id: &str) -> TransferCopy {
        let e = source.entry();
        let (mut origin, attribution) = match source {
            Source::Native(_) => (
                Origin {
                    original_role: self.from.clone(),
                    original_recorded_at: e.recorded_at.clone(),
                    original_source_verified: e.source.verified,
                    transferred_from: self.from.clone(),
                    transferred_at: self.at.into(),
                    chain: Vec::new(),
                },
                Attribution::Transfer,
            ),
            Source::Received(c) => (
                c.origin.clone(),
                if c.corrected_here {
                    Attribution::CorrectedTransfer
                } else {
                    Attribution::Transfer
                },
            ),
        };
        origin.transferred_from = self.from.clone();
        origin.transferred_at = self.at.into();
        origin.chain.push(Hop {
            from: self.from.clone(),
            to: self.to.clone(),
            transferred_at: self.at.into(),
            batch_id: self.id.into(),
            attribution,
        });
        let entry = MemoryEntry {
            id: id.into(),
            version: 1,
            title: e.title.clone(),
            body: e.body.clone(),
            kind: e.kind,
            state: e.state,
            time: e.time.clone(),
            recorded_at: e.recorded_at.clone(),
            participants: e.participants.clone(),
            tags: e.tags.clone(),
            links: MemoryLinks::default(),
            transferable: memory::transferable_content(&e.title, &e.tags, &e.body),
            scope: memory::MemoryScope::Transfer,
            source: MemorySource {
                kind: memory::MemorySourceKind::Transfer,
                label: origin.label(),
                refs: Vec::new(),
                verified: e.source.verified,
            },
        };
        TransferCopy {
            entry,
            origin,
            corrected_here: false,
        }
    }
}

/// 仅产生原版本的变化与可选的新版本。旧版本保留取代标记，即使后继被移除，
/// 也不能将已经被取代的 past 重新列为候选。新 ID 由转交区分配。
pub fn correct(
    original: &TransferCopy,
    action: UserCorrectionAction,
    replacement: Option<(&str, &str)>, // (新 ID, 正文)
    end_time: Option<&str>,
    now: &str,
) -> Result<(TransferCopy, Option<TransferCopy>), MemoryError> {
    if !original.entry.is_fact() {
        return Err(MemoryError::EntryNotEditable);
    }
    if !valid_time(now) {
        return Err(MemoryError::InvalidEntry);
    }
    memory::validate_user_correction(action, replacement.map(|(_, text)| text), end_time)?;
    let has_replacement = replacement.is_some_and(|(_, text)| !text.trim().is_empty());
    let mut old = original.clone();
    let e = &mut old.entry;
    e.version = e.version.checked_add(1).ok_or(MemoryError::InvalidEntry)?;
    match action {
        UserCorrectionAction::Remove => {
            e.recorded_at = now.into();
            old.corrected_here = true;
            e.state = MemoryState::Removed;
            e.title.clear();
            e.body.clear();
            e.tags.clear();
            e.participants.clear();
            e.links = MemoryLinks::default();
            e.time = format!("已移除（{now}）");
            e.transferable = false;
            return Ok((old, None));
        }
        UserCorrectionAction::Mistaken => {
            e.state = MemoryState::Retracted;
            // 无新版本时旧副本仍是该状态的唯一版本；保留其形成时间。
            // 有 replacement 时旧版本只被标记更正/取代，形成时间不因被取代而改写。
        }
        UserCorrectionAction::Changed => {
            e.state = MemoryState::Past;
            e.time = memory::past_time(&e.time, end_time);
            if e.time.chars().count() > memory::MAX_MEMORY_TIME_CHARS || e.time.contains("至今") {
                return Err(MemoryError::EndTimeInvalid);
            }
            // 仅“现在变了”且未新建当前版本时，旧副本仍是当前有效 past 版本，形成时间更新为本次更正；
            // 新建当前版本时旧 past 只是被取代的旧版本，保留其自身形成时间。
            if !has_replacement {
                e.recorded_at = now.into();
                old.corrected_here = true;
            }
        }
    }
    e.transferable = memory::transferable_content(&e.title, &e.tags, &e.body);
    let Some((id, text)) = replacement.filter(|(_, text)| !text.trim().is_empty()) else {
        return Ok((old, None));
    };
    if !valid_copy_id(id) || id == e.id {
        return Err(MemoryError::InvalidEntry);
    }
    let mut next = original.clone();
    next.corrected_here = true;
    let new = &mut next.entry;
    new.id = id.into();
    new.version = 1;
    new.state = MemoryState::Current;
    if new.kind != MemoryKind::SharedExperience {
        new.time = memory::CURRENT_TIME_LABEL.into();
    }
    new.recorded_at = now.into();
    new.body = text.trim().into();
    new.title = memory::derive_correction_title(text);
    new.tags.clear();
    new.links = MemoryLinks::default();
    if action == UserCorrectionAction::Changed {
        e.links.superseded_by = Some(id.into());
        new.links.supersedes = Some(e.id.clone());
    } else {
        e.links.corrected_by = Some(id.into());
        new.links.corrects = Some(e.id.clone());
    }
    new.transferable = memory::transferable_content(&new.title, &new.tags, &new.body);
    Ok((old, Some(next)))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use memory::{MemoryScope, MemorySourceKind, SourceRef};

    const CREATED: &str = "2026-12-20T09:00:00Z";
    const SENT: &str = "2026-12-21T09:00:00Z";
    const FIXED: &str = "2026-12-22T09:00:00Z";
    const LATER: &str = "2026-12-23T09:00:00Z";

    fn role(id: u64) -> Role {
        Role {
            id,
            name: ["小满", "阿禾", "阿星", "阿远"][id as usize].into(),
        }
    }

    pub(crate) fn native() -> MemoryEntry {
        MemoryEntry {
            id: "m_abc".into(),
            version: 12,
            title: "喜欢乌龙茶".into(),
            body: "你喜欢喝乌龙茶。".into(),
            kind: MemoryKind::UserStatement,
            state: MemoryState::Current,
            time: "长期".into(),
            recorded_at: CREATED.into(),
            participants: vec!["你".into()],
            tags: vec!["茶".into()],
            source: MemorySource {
                label: "未选事项与原句".into(),
                kind: MemorySourceKind::Organize,
                refs: vec![SourceRef {
                    turn_number: 100,
                    message_id: 200,
                    fingerprint: 300,
                }],
                verified: true,
            },
            links: MemoryLinks {
                supersedes: Some("m_def".into()),
                ..Default::default()
            },
            scope: MemoryScope::Detail,
            transferable: true,
        }
    }

    fn send(source: Source<'_>, from: u64, to: u64, at: &str) -> TransferCopy {
        Batch {
            from: &role(from),
            to: &role(to),
            at,
            id: &format!("private-batch-{to}"),
        }
        .preview(&[(source, format!("t_{to}"))], &[])
        .unwrap()
        .remove(0)
        .copy
    }

    #[test]
    fn only_selected_content_crosses_and_each_hop_is_independent() {
        let mut source = native();
        let mut b = send(Source::Native(&source), 0, 1, SENT);
        let c = send(Source::Received(&b), 1, 2, SENT);
        let d = send(Source::Received(&c), 2, 3, LATER);
        source.body.clear();
        b.entry.body.clear();
        drop(c);
        assert_eq!(d.entry.body, native().body);
        assert_eq!(d.entry.version, 1);
        assert_eq!(d.entry.recorded_at, CREATED);
        assert!(d.entry.source.refs.is_empty() && d.entry.links.is_empty());
        let (_, label, chain) = d.projection(3).unwrap();
        let preview = d.markdown(3).unwrap();
        assert!(preview.contains(&label) && preview.contains(&chain));
        for part in [
            "小满 → 阿禾",
            "阿禾 → 阿星",
            "阿星 → 阿远",
            CREATED,
            SENT,
            LATER,
            "没有亲历",
        ] {
            assert!(chain.contains(part));
        }
        for part in [
            "未选事项",
            "m_abc",
            "m_def",
            "private-batch",
            "t_1",
            "t_2",
            "t_3",
        ] {
            assert!(!preview.contains(part));
        }
    }

    #[test]
    fn corrected_hop_keeps_original_type_people_verification_and_both_clocks() {
        for kind in [MemoryKind::RoleInference, MemoryKind::SharedExperience] {
            let mut s = native();
            s.kind = kind;
            s.source.verified = false;
            s.participants.push("小满".into());
            s.title = "乌龙茶".into();
            s.body = match kind {
                MemoryKind::RoleInference => "小满推断你喜欢喝乌龙茶（未经用户确认）",
                _ => "你跟小满一起品尝乌龙茶",
            }
            .into();
            let b = send(Source::Native(&s), 0, 1, SENT);
            let body = s.body.replace("乌龙茶", "绿茶");
            let (old, current) = correct(
                &b,
                UserCorrectionAction::Mistaken,
                Some(("t_fix", &body)),
                None,
                FIXED,
            )
            .unwrap();
            assert!(!Source::Received(&old).candidate(1));
            let current = current.unwrap();
            let c = send(Source::Received(&current), 1, 2, LATER);
            let d = send(Source::Received(&c), 2, 3, LATER);
            assert!(d.projection(3).is_none());
            assert_eq!(d.entry.kind, kind);
            assert_eq!(d.entry.participants, s.participants);
            assert_eq!(d.entry.body, body);
            assert_eq!(d.entry.recorded_at, FIXED);
            assert_eq!(d.origin.original_recorded_at, CREATED);
            assert!(!d.origin.original_source_verified && !d.entry.source.verified);
            assert!(d.origin.chain[1].attribution == Attribution::CorrectedTransfer);
            assert!(d.origin.chain[2].attribution == Attribution::Transfer);
            let preview = d.markdown(3).unwrap();
            assert!(preview.contains("经角色『阿禾』更正并转交"));
            assert!(preview.contains("来源不可确认；目标不会把它当作事实"));
            assert_eq!(b.entry.body, s.body);
        }
    }

    #[test]
    fn past_without_replacement_is_eligible_but_superseded_past_is_only_context() {
        let b = send(Source::Native(&native()), 0, 1, SENT);
        let change =
            |new| correct(&b, UserCorrectionAction::Changed, new, Some("上周"), FIXED).unwrap();
        let (only, _) = change(None);
        let c = send(Source::Received(&only), 1, 2, LATER);
        assert_eq!(c.entry.state, MemoryState::Past);
        assert!(c.entry.time.contains("上周"));
        assert!(c.origin.chain[1].attribution == Attribution::CorrectedTransfer);
        let (old, current) = change(Some(("t_fix", "你喜欢喝绿茶")));
        assert!(old.projection(1).is_some());
        assert!(!Source::Received(&old).candidate(1));
        assert!(Source::Received(&current.unwrap()).candidate(1));
        let (removed, _) = correct(&b, UserCorrectionAction::Remove, None, None, FIXED).unwrap();
        assert!(!Source::Received(&removed).candidate(1));
        assert!(removed.entry.body.is_empty() && removed.entry.title.is_empty());
        assert!(removed.projection(1).is_none());
    }

    #[test]
    fn native_candidates_reject_superseded_or_corrected_old_versions() {
        let mut old_past = native();
        old_past.state = MemoryState::Past;
        old_past.time = "2026-12-30（至 2026-12-31 已结束）".into();
        old_past.links.superseded_by = Some("m_new".into());
        assert!(!Source::Native(&old_past).candidate(0));
        let roles = [role(0), role(1), role(2)];
        assert!(targets(1, &[Source::Native(&old_past)], &roles).is_empty());
        let batch = Batch {
            from: &role(1),
            to: &role(2),
            at: SENT,
            id: "native-old",
        };
        assert!(batch
            .preview(&[(Source::Native(&old_past), "t_old".into())], &[])
            .is_none());

        let mut no_replacement = old_past.clone();
        no_replacement.links = MemoryLinks::default();
        assert!(Source::Native(&no_replacement).candidate(0));
        let mut current = native();
        current.id = "m_new".into();
        current.links = MemoryLinks {
            supersedes: Some("m_abc".into()),
            ..Default::default()
        };
        assert!(Source::Native(&current).candidate(0));
        let mut corrected_old = old_past;
        corrected_old.links = MemoryLinks {
            corrected_by: Some("m_fix".into()),
            ..Default::default()
        };
        assert!(!Source::Native(&corrected_old).candidate(0));
    }

    #[test]
    fn correction_with_replacement_preserves_old_version_time_and_only_new_current_is_formed() {
        let b = send(Source::Native(&native()), 0, 1, SENT);
        assert_eq!(b.entry.recorded_at, CREATED);
        assert!(!b.corrected_here);

        let (old, changed_new) = correct(
            &b,
            UserCorrectionAction::Changed,
            Some(("t_changed", "你喜欢喝绿茶")),
            None,
            FIXED,
        )
        .unwrap();
        assert_eq!(old.entry.recorded_at, CREATED);
        assert!(!old.corrected_here);
        assert_eq!(old.entry.state, MemoryState::Past);
        assert_eq!(old.entry.links.superseded_by.as_deref(), Some("t_changed"));
        assert!(old.projection(1).is_some());
        assert!(!Source::Received(&old).candidate(1));
        let changed_new = changed_new.unwrap();
        assert_eq!(changed_new.entry.recorded_at, FIXED);
        assert!(changed_new.corrected_here);
        assert_eq!(changed_new.entry.state, MemoryState::Current);
        assert_eq!(
            changed_new.entry.links.supersedes.as_deref(),
            Some(b.entry.id.as_str())
        );
        assert!(Source::Received(&changed_new).candidate(1));

        let (old, mistaken_new) = correct(
            &b,
            UserCorrectionAction::Mistaken,
            Some(("t_mistaken", "你喜欢喝白茶")),
            None,
            FIXED,
        )
        .unwrap();
        assert_eq!(old.entry.recorded_at, CREATED);
        assert!(!old.corrected_here);
        assert_eq!(old.entry.state, MemoryState::Retracted);
        assert_eq!(old.entry.links.corrected_by.as_deref(), Some("t_mistaken"));
        assert!(!Source::Received(&old).candidate(1));
        let mistaken_new = mistaken_new.unwrap();
        assert_eq!(mistaken_new.entry.recorded_at, FIXED);
        assert!(mistaken_new.corrected_here);
        assert!(Source::Received(&mistaken_new).candidate(1));

        let (old, no_new) =
            correct(&b, UserCorrectionAction::Changed, None, Some("上周"), FIXED).unwrap();
        assert!(no_new.is_none());
        assert_eq!(old.entry.recorded_at, FIXED);
        assert!(old.corrected_here);
        assert_eq!(old.entry.state, MemoryState::Past);
        assert!(Source::Received(&old).candidate(1));

        let (old, no_new) = correct(&b, UserCorrectionAction::Remove, None, None, FIXED).unwrap();
        assert!(no_new.is_none());
        assert_eq!(old.entry.recorded_at, FIXED);
        assert!(old.corrected_here);
        assert_eq!(old.entry.state, MemoryState::Removed);
        assert!(!Source::Received(&old).candidate(1));

        let (old, no_new) = correct(&b, UserCorrectionAction::Mistaken, None, None, FIXED).unwrap();
        assert!(no_new.is_none());
        assert_eq!(old.entry.recorded_at, CREATED);
        assert!(!old.corrected_here);
        assert_eq!(old.entry.state, MemoryState::Retracted);

        // 多跳：B 更正并转交后，C 再更正时旧版本保留 FIXED，新版本为 LATER，原始形成时间不变。
        let c = send(Source::Received(&changed_new), 1, 2, LATER);
        assert_eq!(c.entry.recorded_at, FIXED);
        assert_eq!(c.origin.original_recorded_at, CREATED);
        let (old, new) = correct(
            &c,
            UserCorrectionAction::Changed,
            Some(("t_c", "你喜欢喝红茶")),
            None,
            LATER,
        )
        .unwrap();
        assert_eq!(old.entry.recorded_at, FIXED);
        assert_eq!(old.origin.original_recorded_at, CREATED);
        assert_eq!(old.entry.state, MemoryState::Past);
        assert_eq!(new.unwrap().entry.recorded_at, LATER);
    }

    #[test]
    fn structural_checks_only_guard_title_and_tags_while_body_allows_slashes_and_dates() {
        let mut e = native();
        e.title = "去公园".into();
        e.body = "2026/12/20 去河边/公园".into();
        e.tags = vec!["河边".into()];
        assert!(structurally_safe(&e));
        assert!(Source::Native(&e).candidate(0));

        // 下划线仍由 #31 transferable_content 拦截（不是结构校验职责）。
        let mut with_underscore = e.clone();
        with_underscore.body = "2026/12/20 去河边/公园、user_name".into();
        assert!(structurally_safe(&with_underscore));
        assert!(!Source::Native(&with_underscore).candidate(0));

        for text in ["/", "_"] {
            let mut bad = e.clone();
            bad.tags = vec![text.into()];
            assert!(!structurally_safe(&bad));
            bad.tags = vec!["河边".into()];
            bad.title = text.into();
            assert!(!structurally_safe(&bad));
        }
    }

    #[test]
    fn mixed_selection_excludes_union_of_role_ids_including_renamed_sources() {
        let s = native();
        let a = send(Source::Native(&s), 0, 2, SENT);
        let b = send(Source::Native(&s), 1, 2, SENT);
        let mut roles: Vec<_> = (0..4).map(role).collect();
        roles[0].name = "改名".into();
        let selected = [
            Source::Native(&s),
            Source::Received(&a),
            Source::Received(&b),
        ];
        assert!(targets(2, &selected, &roles[..3]).is_empty());
        assert!(targets(2, &selected, &roles) == [&roles[3]]);
        assert!(targets(2, &[], &roles).is_empty());
        let batch = Batch {
            from: &roles[2],
            to: &roles[0],
            at: FIXED,
            id: "private",
        };
        assert!(batch
            .preview(
                &[(selected[0], "t_a".into()), (selected[1], "t_b".into())],
                &[]
            )
            .is_none());
    }

    #[test]
    fn three_hop_chain_excludes_every_role_on_chain_even_after_rename() {
        let b = send(Source::Native(&native()), 0, 1, SENT);
        let c = send(Source::Received(&b), 1, 2, SENT);
        let d = send(Source::Received(&c), 2, 3, LATER);
        let target = Role {
            id: 4,
            name: "阿明".into(),
        };
        let mut roles = vec![role(0), role(1), role(2), role(3), target];
        for role in &mut roles {
            role.name = format!("改名{}", role.id);
        }
        assert!(targets(3, &[Source::Received(&d)], &roles[..4]).is_empty());
        assert_eq!(targets(3, &[Source::Received(&d)], &roles), [&roles[4]]);
    }

    #[test]
    fn inconsistent_chains_fail_closed_for_context_and_forwarding() {
        let b = send(Source::Native(&native()), 0, 1, SENT);
        let c = send(Source::Received(&b), 1, 2, LATER);
        let invalid = |change: fn(&mut TransferCopy)| {
            let mut bad = c.clone();
            change(&mut bad);
            assert!(bad.projection(2).is_none());
            assert!(!Source::Received(&bad).candidate(2));
        };
        invalid(|x| x.origin.chain.clear());
        invalid(|x| x.origin.chain[0].from.id = 9);
        invalid(|x| x.origin.chain[0].to.id = 9);
        invalid(|x| x.origin.chain[1].to.id = 9);
        invalid(|x| x.origin.chain[1].batch_id = " ".into());
        invalid(|x| x.origin.chain[0].transferred_at = "2026-12-24T10:00:00Z".into());
        invalid(|x| x.origin.chain[0].transferred_at = "2026-12-21T25:00:00Z".into());
        invalid(|x| x.origin.transferred_at = SENT.into());
        invalid(|x| x.origin.transferred_from.name = "冲突".into());
        invalid(|x| x.origin.original_recorded_at.clear());
        invalid(|x| x.origin.original_source_verified = false);
        invalid(|x| x.entry.source.label = "私有引用".into());
        invalid(|x| x.entry.source.refs = native().source.refs);
        assert!(c.projection(0).is_none());
        assert!(!valid_time("2026-02-29T12:00:00Z"));
        assert!(valid_time("2024-02-29T12:00:00Z"));
    }

    #[test]
    fn unrelated_tag_is_absent_from_candidates_and_cannot_be_forced_into_preview() {
        let mut e = native();
        e.title = "喜欢乌龙茶".into();
        e.tags = vec!["乌龙茶".into()];
        let batch = Batch {
            from: &role(0),
            to: &role(1),
            at: SENT,
            id: "private",
        };
        let preview =
            |e: &MemoryEntry| batch.preview(&[(Source::Native(e), "t_preview".into())], &[]);
        assert!(Source::Native(&e).candidate(0));
        let visible = preview(&e).unwrap()[0].copy.markdown(1).unwrap();
        assert!(visible.contains("标签：乌龙茶"));
        assert!(!visible.contains("海棠医院"));
        // 即使遗留或不一致的源仍标记为可转交，列表和预览也要在同一边界拦下。
        e.tags = vec!["海棠医院".into()];
        assert!(!Source::Native(&e).candidate(0));
        assert!(preview(&e).is_none());
    }

    #[test]
    fn eligibility_requires_explicit_permission_and_no_structural_references() {
        let mut e = native();
        e.transferable = false;
        assert!(!Source::Native(&e).candidate(0));
        e.transferable = true;
        for state in [MemoryState::Removed, MemoryState::Retracted] {
            e.state = state;
            assert!(!Source::Native(&e).candidate(0));
        }
        for text in ["m_abc", "[原文](#消息)", "details/x.md", "源目录", "源索引"] {
            let mut e = native();
            e.tags.push(text.into());
            assert!(!Source::Native(&e).candidate(0));
            e.tags.clear();
            e.title = text.into();
            assert!(!Source::Native(&e).candidate(0));
        }
        let b = send(Source::Native(&native()), 0, 1, SENT);
        let (_, edited) = correct(
            &b,
            UserCorrectionAction::Mistaken,
            Some(("t_fix", "参见 m_abc")),
            None,
            FIXED,
        )
        .unwrap();
        assert!(!edited.unwrap().entry.transferable);
    }

    #[test]
    fn confirmation_checks_every_source_and_only_returns_distinct_new_copies() {
        let s = native();
        let existing = [send(Source::Native(&s), 0, 1, SENT)];
        let mut second = native();
        second.id = "m_b".into();
        second.body = "你喜欢喝绿茶。".into();
        second.title = "绿茶".into();
        let mut third = second.clone();
        third.id = "m_c".into();
        let batch = Batch {
            from: &role(0),
            to: &role(1),
            at: FIXED,
            id: "new",
        };
        let selected = [
            (Source::Native(&s), "t_2".into()),
            (Source::Native(&second), "t_3".into()),
            (Source::Native(&third), "t_4".into()),
        ];
        let preview = batch.preview(&selected, &existing).unwrap();
        assert!(batch
            .confirm(&preview[..1], &selected[..1], &existing)
            .is_none());
        assert!(batch.confirm(&preview, &selected, &[]).is_none());
        let new = batch.confirm(&preview, &selected, &existing).unwrap();
        assert!(new == [preview[1].copy.clone()]);
        assert_eq!(existing[0].origin.chain[0].batch_id, "private-batch-1");
        let mut revised = second.clone();
        revised.version += 1;
        let mut stale = selected.clone();
        stale[1].0 = Source::Native(&revised);
        assert!(batch.confirm(&preview, &stale, &existing).is_none());
        let mut collision = selected.clone();
        collision[1].1 = existing[0].entry.id.clone();
        assert!(batch.preview(&collision, &existing).is_none());
        let mut invalid = selected.clone();
        invalid[1].1 = "bad".into();
        assert!(batch.preview(&invalid, &existing).is_none());
        invalid[1].1 = "t_".into();
        assert!(batch.preview(&invalid, &existing).is_none());
        invalid[1].1 = "t_a-b".into();
        assert!(batch.preview(&invalid, &existing).is_none());
    }

    #[test]
    fn duplicate_batch_id_and_all_duplicate_confirm_are_rejected() {
        let source = native();
        let existing = [send(Source::Native(&source), 0, 1, SENT)];
        let selected = [(Source::Native(&source), "t_new".into())];
        let same_batch = Batch {
            from: &role(0),
            to: &role(1),
            at: FIXED,
            id: "private-batch-1",
        };
        assert!(same_batch.preview(&selected, &existing).is_none());
        let fresh = Batch {
            from: &role(0),
            to: &role(1),
            at: FIXED,
            id: "fresh",
        };
        let preview = fresh.preview(&selected, &existing).unwrap();
        assert!(preview[0].duplicate.is_some());
        assert!(fresh.confirm(&preview, &selected, &existing).is_none());
    }

    #[test]
    fn replacement_ids_must_match_the_transfer_namespace_before_commit() {
        let b = send(Source::Native(&native()), 0, 1, SENT);
        for id in ["", "bad", "m_123", "t_", "t_a-b"] {
            assert!(matches!(
                correct(
                    &b,
                    UserCorrectionAction::Mistaken,
                    Some((id, "你喜欢喝绿茶")),
                    None,
                    FIXED
                ),
                Err(MemoryError::InvalidEntry)
            ));
        }
        assert!(correct(
            &b,
            UserCorrectionAction::Mistaken,
            Some(("t_ok", "你喜欢喝绿茶")),
            None,
            FIXED
        )
        .is_ok());
    }

    #[test]
    fn dedup_ignores_route_and_timestamps_but_rechecks_versions_and_content() {
        let mut s = native();
        let mut direct = send(Source::Native(&s), 0, 2, SENT);
        let b = send(Source::Native(&s), 0, 1, SENT);
        let batch = Batch {
            from: &role(1),
            to: &role(2),
            at: LATER,
            id: "private-new",
        };
        let preview = |copy: &TransferCopy, existing: &[TransferCopy]| {
            batch
                .preview(&[(Source::Received(copy), "t_forward".into())], existing)
                .unwrap()
        };
        let before = preview(&b, std::slice::from_ref(&direct));
        assert!(before[0].duplicate.as_ref().unwrap().different_route);
        assert!(before != preview(&b, &[]));
        direct.entry.version += 1;
        assert!(before != preview(&b, std::slice::from_ref(&direct)));
        let (_, changed) = correct(
            &b,
            UserCorrectionAction::Changed,
            Some(("t_new", "你喜欢喝绿茶")),
            None,
            FIXED,
        )
        .unwrap();
        assert!(preview(&changed.unwrap(), &[direct])[0].duplicate.is_none());
        s.source.verified = false;
        let unverified = send(Source::Native(&s), 0, 2, SENT);
        assert!(preview(&b, &[unverified])[0].duplicate.is_none());
    }
}
