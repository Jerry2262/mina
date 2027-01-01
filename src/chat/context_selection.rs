//! #32 一次受理只选取一次。调用者先锁定角色、时间线、记忆修订及清除状态；
//! 这里只读该次快照，不读取派生索引。角色设定和最终 JSON 字节上限由协议层处理。
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::conversation::{Conversation, Message, PlannedMessage, Role, MAX_CONTEXT_CHARS};
use super::memory::{
    turn_fingerprint, MemoryEntry, MemoryKind, MemoryScope, MemorySnapshot, MemorySourceKind,
    MemoryState,
};
use super::protocol::normalize_profile;

const LONG_TERM: usize = 2500;
const MEMORY_FIRST: usize = 1500;
const HISTORY_RESERVE: usize = 500;
const HISTORY_HEADER: &str = "【相关历史】";
const SEPARATOR: &str = "\n\n";

/// #33 对当前持有角色校验后的投影：(entry, source_label 可读来源, origin 完整可读链与边界声明)。
/// 校验失败或原始来源不可确认传 None；不接收内部链字段，也不判断可继续转交资格。
/// #33 必须逐条保留 `None`（如 `.map(|c| c.projection(role_id)).collect()`，不得
/// `filter_map` 丢弃），否则无法确认的副本不会进入「未选入：来源无法确认」。
pub type TransferProjection<'a> = Option<(&'a MemoryEntry, String, String)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Included,
    Empty,
    NoMatch,
    Excluded,
    MemoryUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Budget,
    BudgetStop,
    Unverified,
    Corrected,
    Removed,
    Conflict,
    IncompleteReply,
    NotChecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Omitted {
    Profile,
    Memory { count: usize },
    History { turn: u64 },
    Recent { first: u64, last: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub profile: Option<String>,
    pub memory: Vec<String>,
    pub memory_status: Status,
    pub history: Vec<(u64, String)>,
    pub history_status: Status,
    /// 按时间顺序的近期原文，最后一条必为本次输入。
    pub selected: Vec<PlannedMessage>,
    pub used: usize,
    pub omitted: Vec<(Omitted, Reason)>,
}

impl Selection {
    /// 按实发顺序，空来源省略。协议层在这些消息之前单独放角色设定。
    pub fn references(&self) -> impl Iterator<Item = String> + '_ {
        self.profile
            .iter()
            .cloned()
            .chain((!self.memory.is_empty()).then(|| self.memory.join(SEPARATOR)))
            .chain((!self.history.is_empty()).then(|| {
                let mut text = HISTORY_HEADER.to_owned();
                for (_, quote) in &self.history {
                    text.push_str(quote);
                }
                text
            }))
    }

    pub fn over_budget(&self) -> bool {
        self.omitted
            .iter()
            .any(|(_, r)| matches!(r, Reason::Budget | Reason::BudgetStop))
    }

    fn omit_memory(&mut self, reason: Reason) {
        for (source, why) in &mut self.omitted {
            if let Omitted::Memory { count } = source {
                if *why == reason {
                    *count += 1;
                    return;
                }
            }
        }
        self.omitted.push((Omitted::Memory { count: 1 }, reason));
    }

    fn omit_recent(&mut self, number: u64, reason: Reason) {
        if let Some((Omitted::Recent { first, .. }, why)) = self.omitted.last_mut() {
            if *why == reason && *first == number + 1 {
                *first = number;
                return;
            }
        }
        self.omitted.push((
            Omitted::Recent {
                first: number,
                last: number,
            },
            reason,
        ));
    }
}

fn planned(message: &Message, turn_number: u64) -> PlannedMessage {
    PlannedMessage {
        role: message.role,
        content: message.text.clone(),
        turn_number,
    }
}

/// 未选入清单的来源顺序：共享档案 → 角色记忆 → 相关历史（轮次升序）→ 近期对话（轮次升序）。
fn omitted_order(source: Omitted) -> (u8, u64, u64) {
    match source {
        Omitted::Profile => (0, 0, 0),
        Omitted::Memory { .. } => (1, 0, 0),
        Omitted::History { turn } => (2, turn, 0),
        Omitted::Recent { first, last } => (3, first, last),
    }
}

struct Pair<'a> {
    number: u64,
    user: &'a Message,
    reply: &'a Message,
    chars: usize,
    required: Result<BTreeSet<usize>, Reason>,
}

impl Pair<'_> {
    fn quote(&self) -> String {
        format!(
            "\n第 {} 轮\n你（user）：{}\n助手（assistant）：{}",
            self.number, self.user.text, self.reply.text
        )
    }
}

/// #31 的每轮两个锚点共用原文指纹。轮号或消息号复用时，旧指纹不命中新原文。
fn anchors(pairs: &mut BTreeMap<u64, Pair<'_>>, entries: &[MemoryEntry]) -> Vec<bool> {
    let mut fingerprints = BTreeMap::new();
    let mut verified = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut valid = entry.source.verified
            && (entry.source.kind == MemorySourceKind::UserCorrection
                || !entry.source.refs.is_empty());
        for anchor in &entry.source.refs {
            valid &= pairs.get(&anchor.turn_number).is_some_and(|pair| {
                let fingerprint = fingerprints
                    .entry(pair.number)
                    .or_insert_with(|| turn_fingerprint(&pair.user.text, &pair.reply.text));
                (anchor.message_id == pair.user.id || anchor.message_id == pair.reply.id)
                    && anchor.fingerprint == *fingerprint
            });
        }
        verified.push(valid);
    }
    // 只有被更正/取代/移除的锚点才约束原轮次（相关历史排除、最近轮次需配对）；
    // 来源无法确认的 Current 条目只自身不作事实，不因它的来源轮次而排除原文。
    for (i, entry) in entries.iter().enumerate() {
        let successor = match entry.state {
            MemoryState::Current => continue,
            MemoryState::Past => entry.links.superseded_by.as_ref(),
            MemoryState::Retracted => entry.links.corrected_by.as_ref(),
            MemoryState::Removed => None,
        };
        let replacement =
            successor.and_then(|id| entries.iter().position(|e| &e.id == id && e.is_fact()));
        for anchor in &entry.source.refs {
            let Some(pair) = pairs.get_mut(&anchor.turn_number) else {
                continue;
            };
            if fingerprints.get(&pair.number) != Some(&anchor.fingerprint) {
                continue;
            }
            if !verified[i] || replacement.is_some_and(|j| !verified[j]) {
                pair.required = Err(Reason::Unverified);
            } else if let Some(j) = replacement {
                if let Ok(indices) = &mut pair.required {
                    indices.insert(j);
                }
            } else {
                pair.required = Err(Reason::Conflict);
            }
        }
    }
    verified
}

/// 连续字母数字标识符整词匹配；中文取相邻双字，避免凭「答」「好」等单字召回整轮。
fn terms(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut word = String::new();
    let mut previous = None;
    for ch in text.chars().chain([' ']) {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch.to_ascii_lowercase());
        } else if !word.is_empty() {
            out.insert(std::mem::take(&mut word));
        }
        if !ch.is_ascii() && ch.is_alphabetic() {
            if let Some(prev) = previous {
                out.insert(format!("{prev}{ch}"));
            }
            previous = Some(ch);
        } else {
            previous = None;
        }
    }
    out
}

fn score<'a>(query: &HashSet<String>, fields: impl IntoIterator<Item = &'a str>) -> usize {
    let mut hits = HashSet::new();
    for field in fields {
        for term in terms(field) {
            if query.contains(&term) {
                hits.insert(term);
            }
        }
    }
    hits.len()
}

/// 非 ASCII 字母字符（中文等）的单字词项；仅用于记忆标签/标题匹配。
fn cjk_chars(text: &str) -> impl Iterator<Item = String> + '_ {
    text.chars()
        .filter(|ch| !ch.is_ascii() && ch.is_alphabetic())
        .map(|ch| ch.to_string())
}

/// #31 允许 1 字标签/标题：单字字段自身作为词项，其余沿用双字/整词。
fn field_terms(field: &str) -> HashSet<String> {
    let mut out = terms(field);
    let trimmed = field.trim();
    let mut chars = trimmed.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if !ch.is_ascii() && ch.is_alphabetic() {
            out.insert(ch.to_string());
        }
    }
    out
}

fn memory_score<'a>(query: &HashSet<String>, fields: impl IntoIterator<Item = &'a str>) -> usize {
    let mut hits = HashSet::new();
    for field in fields {
        for term in field_terms(field) {
            if query.contains(&term) {
                hits.insert(term);
            }
        }
    }
    hits.len()
}

fn render(entry: &MemoryEntry, source: &str, origin: Option<&str>) -> String {
    let kind = if entry.kind == MemoryKind::RoleInference {
        "角色推断（未经用户确认）"
    } else {
        entry.kind.label()
    };
    let state = if entry.state == MemoryState::Past {
        "past（过去，已变化）"
    } else {
        "current（当前）"
    };
    let mut text = format!(
        "标题：{}\n类型：{kind}\n状态：{state}\n形成时间：{}\n语义/事件时间：{}\n参与者：{}\n来源：{source}",
        entry.title, entry.recorded_at, entry.time, entry.participants.join("、")
    );
    if let Some(origin) = origin {
        text.push_str("\n迁移归属：");
        text.push_str(origin);
    }
    text.push_str("\n正文：");
    text.push_str(&entry.body);
    text
}

struct Candidate<'a> {
    native_index: Option<usize>,
    core: bool,
    strength: usize,
    recorded: &'a str,
    text: String,
}

/// 保留 #31 的稳定顺序；时间只比较应用时钟产生的统一 UTC 格式。
fn candidates<'a>(
    entries: &'a [MemoryEntry],
    transfers: &[TransferProjection<'a>],
    verified: &[bool],
    query: &HashSet<String>,
    included: &BTreeSet<usize>,
    plan: &mut Selection,
) -> Vec<Candidate<'a>> {
    let mut result = Vec::new();
    let native = entries
        .iter()
        .enumerate()
        .filter(|(i, _)| !included.contains(i))
        .map(|(i, e)| Some((Some(i), e, e.source.label.as_str(), None)));
    let copies = transfers.iter().map(|copy| {
        copy.as_ref()
            .map(|(e, label, origin)| (None, *e, label.as_str(), Some(origin.as_str())))
    });
    for item in native.chain(copies) {
        let Some((index, e, label, origin)) = item else {
            plan.omit_memory(Reason::Unverified);
            continue;
        };
        if !e.is_fact() {
            plan.omit_memory(if e.state == MemoryState::Removed {
                Reason::Removed
            } else {
                Reason::Corrected
            });
            continue;
        }
        if !e.source.verified
            || index.is_some_and(|i| !verified[i])
            || label.trim().is_empty()
            || origin.is_some_and(|o| o.trim().is_empty() || !e.source.refs.is_empty())
        {
            plan.omit_memory(Reason::Unverified);
            continue;
        }
        let core = index.is_some() && e.scope == MemoryScope::Core;
        let strength = memory_score(
            query,
            std::iter::once(&e.title).chain(&e.tags).map(String::as_str),
        );
        if core || strength > 0 {
            let recorded = if !core && e.recorded_at.len() == 20 && e.recorded_at.ends_with('Z') {
                &e.recorded_at
            } else {
                ""
            };
            result.push(Candidate {
                native_index: index,
                core,
                strength,
                recorded,
                text: render(e, label, origin),
            });
        }
    }
    result.sort_by_key(|c| Reverse((c.core, c.strength, c.recorded)));
    result
}

fn take_memory(
    candidates: &mut Vec<Candidate<'_>>,
    included: &mut BTreeSet<usize>,
    plan: &mut Selection,
    mut limit: usize,
) {
    candidates.retain_mut(|item| {
        let cost = item.text.chars().count()
            + if plan.memory.is_empty() {
                0
            } else {
                SEPARATOR.chars().count()
            };
        if cost > limit {
            return true;
        }
        limit -= cost;
        plan.used += cost;
        if let Some(index) = item.native_index {
            included.insert(index);
        }
        plan.memory.push(std::mem::take(&mut item.text));
        false
    });
}

fn protect_latest(
    pair: &Pair<'_>,
    entries: &[MemoryEntry],
    plan: &mut Selection,
    included: &mut BTreeSet<usize>,
) -> Result<(), Reason> {
    let required = pair.required.as_ref().map_err(|r| *r)?;
    // #31 稳定读取顺序：原生核心（核心存储顺序）在明细（索引/文件顺序）之前。
    let mut order: Vec<_> = required.iter().copied().collect();
    order.sort_by_key(|&i| entries[i].scope != MemoryScope::Core);
    let mut cost = pair.chars;
    let mut protected = Vec::new();
    for i in order {
        let text = render(&entries[i], &entries[i].source.label, None);
        if !protected.is_empty() {
            cost += SEPARATOR.chars().count();
        }
        cost += text.chars().count();
        protected.push(text);
    }
    if cost + plan.used > MAX_CONTEXT_CHARS {
        return Err(Reason::BudgetStop);
    }
    plan.used += cost;
    plan.memory = protected;
    included.clone_from(required);
    Ok(())
}

/// 档案读取失败由控制器拒绝发送，空串表示未设置。原生快照 None 表示记忆不可用，
/// 此时不读转交区、不选相关历史，近期原文仍按预算发送。空快照则可正常检索历史。
pub fn select(
    conversation: &Conversation,
    profile: &str,
    native: Option<&MemorySnapshot>,
    transfers: &[TransferProjection<'_>],
) -> Option<Selection> {
    let (current, previous) = conversation.messages.split_last()?;
    if current.role != Role::User || current.id != conversation.turn.as_ref()?.user_message_id {
        return None;
    }
    let mut pairs = BTreeMap::new();
    let mut number = 0;
    for (i, user) in previous.iter().enumerate() {
        if user.role != Role::User {
            continue;
        }
        number += 1;
        if let Some(reply) = previous.get(i + 1).filter(|m| m.role == Role::Assistant) {
            pairs.insert(
                number,
                Pair {
                    number,
                    user,
                    reply,
                    chars: user.text.chars().count() + reply.text.chars().count(),
                    required: Ok(BTreeSet::new()),
                },
            );
        }
    }
    let entries = native.map_or(&[][..], |s| s.entries.as_slice());
    let verified = anchors(&mut pairs, entries);
    let mut plan = Selection {
        profile: None,
        memory: vec![],
        memory_status: Status::MemoryUnavailable,
        history: vec![],
        history_status: Status::MemoryUnavailable,
        selected: vec![],
        used: current.text.chars().count(),
        omitted: vec![],
    };
    let mut query = terms(&current.text);
    // 记忆标题/标签允许单字（#31），记忆查询额外保留当前输入与最近一轮的单字 CJK；
    // 历史仍只用双字/整词，避免单字召回整轮噪声。
    let mut memory_query = query.clone();
    memory_query.extend(cjk_chars(&current.text));
    let mut included = BTreeSet::new();
    let latest = pairs.values().next_back();
    let mut stop = None;
    if let Some(pair) = latest {
        query.extend(terms(&pair.user.text));
        query.extend(terms(&pair.reply.text));
        memory_query.extend(terms(&pair.user.text));
        memory_query.extend(terms(&pair.reply.text));
        memory_query.extend(cjk_chars(&pair.user.text));
        memory_query.extend(cjk_chars(&pair.reply.text));
        stop = protect_latest(pair, entries, &mut plan, &mut included).err();
    }
    match normalize_profile(profile).ok() {
        None => plan.omitted.push((Omitted::Profile, Reason::Unverified)),
        Some(text) if text.is_empty() => (),
        Some(text) if plan.used + text.chars().count() <= MAX_CONTEXT_CHARS => {
            plan.used += text.chars().count();
            plan.profile = Some(text);
        }
        Some(_) => plan.omitted.push((Omitted::Profile, Reason::Budget)),
    }
    let mut history_selected = BTreeSet::new();
    let mut history_candidates = BTreeSet::new();
    let mut history_omitted = BTreeMap::new();
    if native.is_some() {
        let limit = (LONG_TERM - plan.profile.as_ref().map_or(0, |s| s.chars().count()))
            .min(MAX_CONTEXT_CHARS - plan.used);
        let end = plan.used + limit;
        let mut room = MAX_CONTEXT_CHARS - end;
        let mut outside = stop.is_some();
        let mut history = Vec::new();
        for pair in pairs.values().rev().skip(1) {
            if !outside && pair.chars <= room {
                room -= pair.chars;
                continue;
            }
            outside = true;
            if !matches!(&pair.required, Ok(set) if set.is_empty()) {
                history_omitted.insert(
                    pair.number,
                    pair.required
                        .as_ref()
                        .err()
                        .copied()
                        .unwrap_or(Reason::Corrected),
                );
                continue;
            }
            history_candidates.insert(pair.number);
            let strength = score(&query, [pair.user.text.as_str(), pair.reply.text.as_str()]);
            if strength > 0 {
                history.push((strength, pair));
            }
        }
        let mut memory = candidates(
            entries,
            transfers,
            &verified,
            &memory_query,
            &included,
            &mut plan,
        );
        let reserve = if history.is_empty() {
            0
        } else {
            HISTORY_RESERVE.min(limit)
        };
        take_memory(
            &mut memory,
            &mut included,
            &mut plan,
            MEMORY_FIRST.min(limit - reserve),
        );
        history.sort_by_key(|(strength, pair)| Reverse((*strength, pair.number)));
        for (_, pair) in history {
            let quote = pair.quote();
            let cost = quote.chars().count()
                + if plan.history.is_empty() {
                    HISTORY_HEADER.chars().count()
                } else {
                    0
                };
            if cost <= end - plan.used {
                plan.used += cost;
                history_selected.insert(pair.number);
                plan.history.push((pair.number, quote));
            } else {
                history_omitted.insert(pair.number, Reason::Budget);
            }
        }
        plan.history.sort_by_key(|(n, _)| *n);
        let left = end - plan.used;
        take_memory(&mut memory, &mut included, &mut plan, left);
        for _ in memory {
            plan.omit_memory(Reason::Budget);
        }
        plan.memory_status = if !plan.memory.is_empty() {
            Status::Included
        } else if entries.is_empty() && transfers.is_empty() {
            Status::Empty
        } else if plan
            .omitted
            .iter()
            .any(|(s, _)| matches!(s, Omitted::Memory { .. }))
        {
            Status::Excluded
        } else {
            Status::NoMatch
        };
    }
    // 初始窗口仅划定候选范围。用实际余量一次走完初始窗口核对和扩展，遇阻不跨越。
    let mut stopped = false;
    for n in (1..=number).rev() {
        if history_selected.contains(&n) {
            stopped = true;
            continue;
        }
        if stopped {
            plan.omit_recent(n, Reason::NotChecked);
            continue;
        }
        let Some(pair) = pairs.get(&n) else {
            plan.omit_recent(n, Reason::IncompleteReply);
            continue;
        };
        if latest.is_some_and(|p| p.number == n) {
            if let Some(reason) = stop {
                plan.omit_recent(n, reason);
                stopped = true;
                continue;
            }
        } else {
            let reason = match &pair.required {
                Err(r) => Some(*r),
                Ok(set) if !set.is_subset(&included) => Some(Reason::Conflict),
                _ if pair.chars + plan.used > MAX_CONTEXT_CHARS => Some(Reason::BudgetStop),
                _ => None,
            };
            if let Some(reason) = reason {
                plan.omit_recent(n, reason);
                stopped = true;
                continue;
            }
            plan.used += pair.chars;
        }
        // 引用放不下、但扩展后已带入原文的轮次不重复报「未带入」。
        history_omitted.remove(&n);
        plan.selected.push(planned(pair.reply, n));
        plan.selected.push(planned(pair.user, n));
    }
    plan.selected.reverse();
    if native.is_some() {
        if !plan.history.is_empty() {
            plan.history_status = Status::Included;
        } else {
            // 只统计实际作为相关历史候选检查过、且最终未被近期窗口带入的轮次；
            // 初始窗口内的配对冲突/未检查轮次与锚点排除轮次不驱动“无匹配”。
            let recent_turns: BTreeSet<u64> = plan.selected.iter().map(|m| m.turn_number).collect();
            let exists = history_candidates
                .iter()
                .any(|number| !recent_turns.contains(number));
            plan.history_status = if !history_omitted.is_empty() {
                Status::Excluded
            } else if exists {
                Status::NoMatch
            } else {
                Status::Empty
            };
        }
    }
    plan.omitted.extend(
        history_omitted
            .into_iter()
            .map(|(turn, r)| (Omitted::History { turn }, r)),
    );
    plan.selected.push(planned(current, number + 1));
    plan.omitted
        .sort_by_key(|&(source, _)| omitted_order(source));
    Some(plan)
}

#[cfg(test)]
mod tests {
    use super::super::conversation::ErrorCode;
    use super::super::memory::{
        apply_proposal_selection, apply_user_correction, MemoryLinks, MemoryProposalDraft,
        MemorySource, ProposedEntry, SourceRef, UserCorrectionAction,
    };
    use super::super::memory_transfer::{
        self, Batch, Role as TransferRole, Source as TransferSource, TransferCopy,
    };
    use super::super::protocol::build_request_body_with_references;
    use super::*;
    use serde_json::Value;

    const NOW: &str = "2026-12-31T10:00:00Z";

    fn complete(chat: &mut Conversation, user: &str, reply: &str) {
        let id = chat.begin_new_turn(user).unwrap();
        chat.complete_turn(id, reply.to_owned()).unwrap();
    }

    fn fixture(reply: &str) -> (Conversation, MemorySnapshot) {
        let mut chat = Conversation::new();
        complete(&mut chat, "旧原文", reply);
        let anchors = (1..=2)
            .map(|message_id| SourceRef {
                message_id,
                turn_number: 1,
                fingerprint: turn_fingerprint("旧原文", reply),
            })
            .collect();
        let proposal = MemoryProposalDraft::Add {
            entry: ProposedEntry {
                title: "乌龙茶".into(),
                body: "先前的记忆".into(),
                kind: MemoryKind::UserStatement,
                time: "现在".into(),
                participants: vec!["你".into()],
                tags: vec!["饮品".into()],
                source_turns: vec![1],
            },
        };
        let snapshot = apply_proposal_selection(
            &MemorySnapshot::empty(),
            &[proposal],
            &[0],
            &[1],
            &BTreeMap::from([(1, anchors)]),
            "对话整理（第 1 轮）",
            NOW,
        )
        .unwrap();
        (chat, snapshot)
    }

    fn corrected(
        snapshot: &MemorySnapshot,
        action: UserCorrectionAction,
        replacement: Option<&str>,
    ) -> MemorySnapshot {
        apply_user_correction(
            snapshot,
            &snapshot.entries[0].id,
            action,
            replacement,
            Some("2026-12-31"),
            NOW,
        )
        .unwrap()
    }

    fn check_budget(plan: &Selection) {
        let actual = plan.references().map(|s| s.chars().count()).sum::<usize>()
            + plan
                .selected
                .iter()
                .map(|m| m.content.chars().count())
                .sum::<usize>();
        assert_eq!(actual, plan.used);
        assert!(actual <= MAX_CONTEXT_CHARS);
    }

    const T1: &str = "2026-12-21T09:00:00Z";
    const T2: &str = "2026-12-22T09:00:00Z";
    const T3: &str = "2026-12-23T09:00:00Z";
    const T4: &str = "2026-12-24T09:00:00Z";

    fn transfer_roles() -> [TransferRole; 4] {
        [
            TransferRole {
                id: 0,
                name: "小满".into(),
            },
            TransferRole {
                id: 1,
                name: "阿禾".into(),
            },
            TransferRole {
                id: 2,
                name: "阿星".into(),
            },
            TransferRole {
                id: 3,
                name: "阿远".into(),
            },
        ]
    }

    fn transfer_source() -> MemoryEntry {
        MemoryEntry {
            id: "m_src".into(),
            version: 1,
            title: "喜欢乌龙茶".into(),
            body: "你平时更喜欢喝乌龙茶。".into(),
            kind: MemoryKind::UserStatement,
            state: MemoryState::Current,
            time: "长期".into(),
            recorded_at: "2026-12-20T09:00:00Z".into(),
            participants: vec!["你".into()],
            source: MemorySource {
                label: "对话整理（第 1 轮）".into(),
                kind: MemorySourceKind::Organize,
                refs: Vec::new(),
                verified: true,
            },
            tags: vec!["乌龙茶".into()],
            links: MemoryLinks::default(),
            scope: MemoryScope::Detail,
            transferable: true,
        }
    }

    fn three_hop_copy(source: &MemoryEntry, roles: &[TransferRole; 4]) -> TransferCopy {
        let b = Batch {
            from: &roles[0],
            to: &roles[1],
            at: T1,
            id: "batch-ab",
        }
        .preview(&[(TransferSource::Native(source), "t_b".into())], &[])
        .unwrap()
        .remove(0)
        .copy;
        let c = Batch {
            from: &roles[1],
            to: &roles[2],
            at: T2,
            id: "batch-bc",
        }
        .preview(&[(TransferSource::Received(&b), "t_c".into())], &[])
        .unwrap()
        .remove(0)
        .copy;
        Batch {
            from: &roles[2],
            to: &roles[3],
            at: T3,
            id: "batch-cd",
        }
        .preview(&[(TransferSource::Received(&c), "t_d".into())], &[])
        .unwrap()
        .remove(0)
        .copy
    }

    fn begin_turn(text: &str) -> Conversation {
        let mut chat = Conversation::new();
        chat.begin_new_turn(text).unwrap();
        chat
    }

    fn request_body(plan: &Selection) -> String {
        build_request_body_with_references(
            "https://api.example.com",
            "model",
            &plan.selected,
            false,
            None,
            "角色设定",
            plan.references(),
        )
        .unwrap()
    }

    #[test]
    fn six_sources_keep_whole_text_order_and_skip_failed_turns() {
        let (mut chat, snapshot) = fixture("答一");
        complete(&mut chat, "饮品 old2", "\n答二\t");
        complete(&mut chat, "屏障", &"长".repeat(3600));
        complete(&mut chat, "近日", "新回复");
        let id = chat.begin_new_turn("未完成").unwrap();
        chat.fail_turn(id, ErrorCode::Interrupted).unwrap();
        chat.begin_new_turn("  旧原文 饮品  ").unwrap();
        let plan = select(&chat, " 档案 ", Some(&snapshot), &[]).unwrap();
        let blocks: Vec<_> = plan.references().collect();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0], "档案");
        assert!(blocks[1].contains("先前的记忆"));
        assert!(!blocks[1].contains(&snapshot.entries[0].id));
        assert!(blocks[2].starts_with("【相关历史】\n第 1 轮"));
        assert!(blocks[2].ends_with("\n答二\t"));
        assert_eq!(
            plan.history.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(plan.selected.first().unwrap().turn_number, 3);
        assert_eq!(plan.selected.last().unwrap().content, "  旧原文 饮品  ");
        assert!(plan.omitted.contains(&(
            Omitted::Recent { first: 5, last: 5 },
            Reason::IncompleteReply
        )));
        assert!(!plan.over_budget());
        check_budget(&plan);
    }

    #[test]
    fn required_correction_only_once_and_before_profile_even_without_a_match() {
        let (mut chat, snapshot) = fixture(&"🍵".repeat(3950));
        let mut snapshot = corrected(
            &snapshot,
            UserCorrectionAction::Mistaken,
            Some("其实喜欢白茶"),
        );
        snapshot.entries[1].scope = MemoryScope::Detail;
        chat.begin_new_turn(&"新".repeat(1000)).unwrap();
        let plan = select(&chat, &"档".repeat(1000), Some(&snapshot), &[]).unwrap();
        assert_eq!(plan.memory.len(), 1);
        assert!(plan.memory[0].contains("其实喜欢白茶"));
        assert_eq!(plan.selected.len(), 3);
        assert!(plan.omitted.contains(&(Omitted::Profile, Reason::Budget)));
        assert!(plan.over_budget());
        check_budget(&plan);
    }

    #[test]
    fn protected_pair_overflow_releases_profile_and_does_not_force_replacement() {
        let (mut chat, snapshot) = fixture(&"🍵".repeat(4950));
        let mut snapshot = corrected(&snapshot, UserCorrectionAction::Mistaken, Some("白茶"));
        snapshot.entries[1].scope = MemoryScope::Detail;
        chat.begin_new_turn(&"新".repeat(1000)).unwrap();
        let plan = select(&chat, "档案", Some(&snapshot), &[]).unwrap();
        assert!(plan.memory.is_empty());
        assert_eq!(plan.profile.as_deref(), Some("档案"));
        assert_eq!(plan.selected.len(), 1);
        assert!(plan.over_budget());
        check_budget(&plan);
    }

    #[test]
    fn any_unpaired_anchor_blocks_latest_and_past_is_never_rendered_as_current() {
        let (mut chat, snapshot) = fixture("旧回复");
        chat.begin_new_turn("乌龙茶").unwrap();
        for action in [
            UserCorrectionAction::Mistaken,
            UserCorrectionAction::Changed,
            UserCorrectionAction::Remove,
        ] {
            let snapshot = corrected(&snapshot, action, None);
            let plan = select(&chat, "", Some(&snapshot), &[]).unwrap();
            assert_eq!(plan.selected.len(), 1);
            assert!(!plan.over_budget());
            if action == UserCorrectionAction::Changed {
                assert!(plan.memory[0].contains("past（过去，已变化）"));
                assert!(plan.memory[0].contains("语义/事件时间：至 2026-12-31"));
            } else {
                assert!(plan.memory.is_empty());
            }
        }
    }

    #[test]
    fn earlier_pair_needs_selected_replacement_and_cannot_be_related_history() {
        let (mut chat, snapshot) = fixture("旧回复");
        let mut snapshot = corrected(&snapshot, UserCorrectionAction::Mistaken, Some("白茶"));
        snapshot.entries[1].scope = MemoryScope::Detail;
        complete(&mut chat, "近", "答");
        chat.begin_new_turn("其他").unwrap();
        let plan = select(&chat, "", Some(&snapshot), &[]).unwrap();
        assert_eq!(plan.selected.len(), 3);
        assert!(!plan.over_budget());
        chat.messages.last_mut().unwrap().text = "白茶".into();
        assert_eq!(
            select(&chat, "", Some(&snapshot), &[])
                .unwrap()
                .selected
                .len(),
            5
        );
        chat.messages[3].text = "长".repeat(3600);
        chat.messages.last_mut().unwrap().text = "旧原文".into();
        let plan = select(&chat, "", Some(&snapshot), &[]).unwrap();
        assert!(plan.history.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::History { turn: 1 }, Reason::Corrected)));
        // 同一轮同时是「相关历史候选（已更正）」和「近期扩展停止（配对条目未选入）」；
        // 未选入清单按来源分别说明，不合并成一项。
        assert!(plan
            .omitted
            .contains(&(Omitted::Recent { first: 1, last: 1 }, Reason::Conflict)));
        assert_eq!(plan.selected.len(), 3);
    }

    #[test]
    fn unavailable_memory_bypasses_even_valid_transfers_and_history() {
        let (mut chat, mut snapshot) = fixture("旧回复");
        complete(&mut chat, "近期", &"长".repeat(3600));
        chat.begin_new_turn("旧原文 饮品").unwrap();
        snapshot.entries[0].source.refs.clear();
        let plan = select(
            &chat,
            "档案",
            None,
            &[Some((&snapshot.entries[0], "迁移".into(), "可读链".into()))],
        )
        .unwrap();
        assert_eq!(plan.memory_status, Status::MemoryUnavailable);
        assert_eq!(plan.history_status, Status::MemoryUnavailable);
        assert_eq!(plan.selected.len(), 5);
        assert_eq!(plan.references().collect::<Vec<_>>(), ["档案"]);
        assert!(!plan.over_budget());
    }

    #[test]
    fn transfer_is_matched_as_detail_and_full_attribution_counts_toward_budget() {
        let (mut chat, mut snapshot) = fixture("答");
        let entry = &mut snapshot.entries[0];
        entry.kind = MemoryKind::RoleInference;
        entry.participants = vec!["甲".into(), "你".into()];
        entry.source.refs.clear();
        let empty = MemorySnapshot::empty();
        let chain = "原始形成时间：2026-12-30；甲→乙 转交；乙→丙 更正并转交；丙未参与";
        let copy = Some((&*entry, "来自甲的记忆（迁移）".into(), chain.into()));
        chat.begin_new_turn("无关").unwrap();
        let plan = select(&chat, "", Some(&empty), std::slice::from_ref(&copy)).unwrap();
        assert_eq!(plan.memory_status, Status::NoMatch);
        chat.messages.last_mut().unwrap().text = "饮品".into();
        let plan = select(&chat, "", Some(&empty), &[None, copy]).unwrap();
        assert!(plan.memory[0].contains(chain));
        assert!(plan.memory[0].contains("角色推断（未经用户确认）"));
        assert!(!plan.memory[0].contains("对话整理"));
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Unverified)));
        assert!(!plan.over_budget());
        check_budget(&plan);
        let too_long = Some((&*entry, "迁移".into(), chain.repeat(100)));
        let plan = select(&chat, "", Some(&empty), &[too_long]).unwrap();
        assert!(plan.over_budget());
        assert!(plan.memory.is_empty());
        assert!(plan.used < 100);
    }

    #[test]
    fn one_uncertain_anchor_blocks_the_whole_turn_even_with_another_valid_pair() {
        let (mut chat, snapshot) = fixture("旧回复");
        let mut snapshot = corrected(&snapshot, UserCorrectionAction::Mistaken, Some("白茶"));
        let mut broken = snapshot.entries[0].clone();
        broken.id = "m_999".into();
        broken.links = Default::default();
        broken.source.refs.truncate(1);
        broken.source.refs[0].message_id = 999;
        snapshot.entries.push(broken);
        chat.begin_new_turn("新输入").unwrap();
        let plan = select(&chat, "", Some(&snapshot), &[]).unwrap();
        assert_eq!(plan.selected.len(), 1);
        assert!(plan
            .omitted
            .contains(&(Omitted::Recent { first: 1, last: 1 }, Reason::Unverified)));
        assert!(!plan.over_budget());
    }

    #[test]
    fn stale_anchor_neither_selects_fact_nor_masks_new_turn_with_same_ids() {
        let (mut chat, snapshot) = fixture("答");
        chat.messages[0].text = "新时间线".into();
        chat.begin_new_turn("饮品").unwrap();
        let plan = select(&chat, "", Some(&snapshot), &[]).unwrap();
        assert!(plan.memory.is_empty());
        assert!(!plan.over_budget());
        let removed = corrected(&snapshot, UserCorrectionAction::Remove, None);
        let plan = select(&chat, "", Some(&removed), &[]).unwrap();
        assert_eq!(plan.selected.len(), 3);
    }

    #[test]
    fn ranking_is_stable_and_history_reserved_before_memory_refill() {
        let (mut chat, mut snapshot) = fixture("答");
        complete(&mut chat, "饮品", &"长".repeat(400));
        complete(&mut chat, "屏障", &"长".repeat(3600));
        complete(&mut chat, "近", "答");
        chat.begin_new_turn("饮品 饮品 42").unwrap();
        let entry = snapshot.entries.pop().unwrap();
        for (i, title) in [
            "饮品旧",
            "饮品新",
            "饮品同分",
            "42 饮品",
            "未匹配核心",
            "命中核心",
            "未匹配明细",
        ]
        .into_iter()
        .enumerate()
        {
            let mut e = entry.clone();
            e.id = format!("m_{}", i + 1);
            e.title = title.into();
            e.tags = if i == 5 { vec!["42".into()] } else { vec![] };
            e.body = "文".repeat(240);
            e.scope = if i == 4 || i == 5 {
                MemoryScope::Core
            } else {
                MemoryScope::Detail
            };
            if i == 0 {
                e.recorded_at = "2025-01-01T00:00:00Z".into();
            }
            snapshot.entries.push(e);
        }
        let plan = select(&chat, "", Some(&snapshot), &[]).unwrap();
        assert_eq!(plan.history.len(), 1);
        assert_eq!(plan.history[0].0, 2);
        let titles: Vec<_> = plan
            .memory
            .iter()
            .map(|m| m.lines().next().unwrap())
            .collect();
        assert_eq!(
            titles,
            [
                "标题：命中核心",
                "标题：未匹配核心",
                "标题：42 饮品",
                "标题：饮品新",
                "标题：饮品同分",
                "标题：饮品旧"
            ]
        );
        assert!(plan.memory.join(SEPARATOR).chars().count() > 1500);
        check_budget(&plan);
        let plan = select(&chat, &"档".repeat(1000), Some(&snapshot), &[]).unwrap();
        assert_eq!(plan.history.len(), 1);
        assert!(plan.over_budget());
        assert!(plan.references().map(|s| s.chars().count()).sum::<usize>() <= 2500);
        check_budget(&plan);
    }

    #[test]
    fn expanded_recent_turn_is_not_reported_as_an_omitted_quote() {
        let mut chat = Conversation::new();
        complete(&mut chat, "饮品", &"长".repeat(3600));
        complete(&mut chat, "近", "答");
        chat.begin_new_turn("饮品").unwrap();
        let plan = select(&chat, "", Some(&MemorySnapshot::empty()), &[]).unwrap();
        assert!(plan.history.is_empty());
        // 唯一较早轮次已带入近期窗口，相关历史没有剩余候选。
        assert_eq!(plan.history_status, Status::Empty);
        assert_eq!(plan.selected.len(), 5);
        assert!(!plan.over_budget());
    }

    #[test]
    fn exact_unicode_boundary_and_oversized_profile() {
        let mut chat = Conversation::new();
        complete(&mut chat, "U", &"🫖".repeat(2999));
        chat.begin_new_turn(&"🫖".repeat(2000)).unwrap();
        let plan = select(
            &chat,
            &"档".repeat(1000),
            Some(&MemorySnapshot::empty()),
            &[],
        )
        .unwrap();
        check_budget(&plan);
        assert_eq!(plan.used, 6000);
        assert!(!plan.over_budget());
        let plan = select(
            &chat,
            &"档".repeat(1001),
            Some(&MemorySnapshot::empty()),
            &[],
        )
        .unwrap();
        assert!(plan
            .omitted
            .contains(&(Omitted::Profile, Reason::Unverified)));
        assert!(!plan.over_budget());
    }

    #[test]
    fn select_requires_current_user_turn_and_reports_empty_sources() {
        let empty = MemorySnapshot::empty();
        let mut chat = Conversation::new();
        assert!(select(&chat, "", Some(&empty), &[]).is_none());
        let (completed, _) = fixture("答");
        assert!(select(&completed, "", Some(&empty), &[]).is_none());
        chat.begin_new_turn("问").unwrap();
        let plan = select(&chat, "", Some(&empty), &[]).unwrap();
        assert_eq!(plan.selected.len(), 1);
        assert_eq!(plan.selected[0].content, "问");
        assert_eq!(plan.memory_status, Status::Empty);
        assert_eq!(plan.history_status, Status::Empty);
        assert_eq!(plan.used, 1);
        assert!(!plan.over_budget());
        assert!(plan.references().next().is_none());
    }

    #[test]
    fn unverifiable_transfer_projections_are_omitted_not_dropped() {
        let (mut chat, snapshot) = fixture("答");
        let mut entry = snapshot.entries[0].clone();
        entry.source.refs.clear();
        chat.begin_new_turn("乌龙茶").unwrap();
        let empty = MemorySnapshot::empty();
        let label = "来自甲的记忆（迁移）";
        let origin = "原始来源：甲；甲→乙 转交";

        // #33 必须保留 None（不能 filter_map 丢弃）：来源无法确认仍进未选入清单。
        let missing: TransferProjection<'_> = None;
        let plan = select(&chat, "", Some(&empty), &[missing]).unwrap();
        assert!(plan.memory.is_empty());
        assert_eq!(plan.memory_status, Status::Excluded);
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Unverified)));
        assert!(!plan.over_budget());
        assert!(plan.references().next().is_none());

        // source.verified=false 的迁移副本同样不作事实。
        let mut unverified = entry.clone();
        unverified.source.verified = false;
        let plan = select(
            &chat,
            "",
            Some(&empty),
            &[Some((&unverified, label.into(), origin.into()))],
        )
        .unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Unverified)));

        // 迁移副本不应携带原生 source.refs；无法确认来源。
        let mut with_refs = entry.clone();
        with_refs.source.refs = snapshot.entries[0].source.refs.clone();
        let plan = select(
            &chat,
            "",
            Some(&empty),
            &[Some((&with_refs, label.into(), origin.into()))],
        )
        .unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Unverified)));

        // 缺少可读归属文本也无法确认。
        let plan = select(
            &chat,
            "",
            Some(&empty),
            &[Some((&entry, label.into(), "  ".into()))],
        )
        .unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Unverified)));

        // 记忆整体不可用时即使有 None/有效投影也不读转交区、不记未选入。
        let plan = select(
            &chat,
            "",
            None,
            &[None, Some((&entry, label.into(), origin.into()))],
        )
        .unwrap();
        assert_eq!(plan.memory_status, Status::MemoryUnavailable);
        assert_eq!(plan.history_status, Status::MemoryUnavailable);
        assert!(plan.memory.is_empty());
        assert!(!plan
            .omitted
            .iter()
            .any(|(source, _)| matches!(source, Omitted::Memory { .. })));
    }

    #[test]
    fn transfer_never_becomes_core_candidate_and_past_stays_past() {
        let (mut chat, snapshot) = fixture("答");
        let mut entry = snapshot.entries[0].clone();
        entry.source.refs.clear();
        // 即使投影携带 Core，转交副本也不进入核心常备候选。
        entry.scope = MemoryScope::Core;
        let empty = MemorySnapshot::empty();
        let label = "来自甲的记忆（迁移）";
        let origin = "原始来源：甲；甲→乙 转交";
        chat.begin_new_turn("无关").unwrap();
        let plan = select(
            &chat,
            "",
            Some(&empty),
            &[Some((&entry, label.into(), origin.into()))],
        )
        .unwrap();
        assert!(plan.memory.is_empty());
        assert_eq!(plan.memory_status, Status::NoMatch);
        assert!(!plan
            .omitted
            .iter()
            .any(|(source, _)| matches!(source, Omitted::Memory { .. })));
        assert!(!plan.over_budget());

        chat.messages.last_mut().unwrap().text = "乌龙茶".into();
        let mut past = entry.clone();
        past.state = MemoryState::Past;
        past.time = "至 2026-12-31".into();
        past.kind = MemoryKind::SharedExperience;
        past.participants = vec!["甲".into(), "你".into()];
        let plan = select(
            &chat,
            "",
            Some(&empty),
            &[Some((&past, label.into(), origin.into()))],
        )
        .unwrap();
        assert_eq!(plan.memory.len(), 1);
        assert!(plan.memory[0].contains("past（过去，已变化）"));
        assert!(plan.memory[0].contains("类型：共同经历"));
        assert!(plan.memory[0].contains("迁移归属：原始来源：甲；甲→乙 转交"));
        assert!(plan.memory[0].contains("来源：来自甲的记忆（迁移）"));
        assert!(plan.memory[0].contains("正文：先前的记忆"));
        assert!(!plan.memory[0].contains(&entry.id));
        assert!(plan.history.is_empty());
        check_budget(&plan);
    }

    #[test]
    fn three_hop_transfer_reaches_selection_and_request_with_readable_attribution() {
        let roles = transfer_roles();
        let source = transfer_source();
        let copy = three_hop_copy(&source, &roles);
        let projection = copy.projection(3);
        let empty = MemorySnapshot::empty();
        let chat = begin_turn("乌龙茶");
        let plan = select(&chat, "档案", Some(&empty), &[projection]).unwrap();
        assert_eq!(plan.profile.as_deref(), Some("档案"));
        assert_eq!(plan.memory_status, Status::Included);
        assert_eq!(plan.memory.len(), 1);
        let text = &plan.memory[0];
        for expected in [
            "标题：喜欢乌龙茶",
            "类型：用户陈述",
            "状态：current（当前）",
            "形成时间：2026-12-20T09:00:00Z",
            "来源：来自角色『小满』的记忆（迁移；经角色『阿禾』转交；经角色『阿星』转交）",
            "迁移归属：",
            "原角色：小满",
            "原形成时间：2026-12-20T09:00:00Z",
            "原来源可确认：是",
            "直接来源：阿星",
            "转交时间：2026-12-23T09:00:00Z",
            "转交链：",
            "小满 → 阿禾（2026-12-21T09:00:00Z，转交）",
            "阿禾 → 阿星（2026-12-22T09:00:00Z，转交）",
            "阿星 → 阿远（2026-12-23T09:00:00Z，转交）",
            "独立副本，本角色没有亲历。",
            "内容是用户当时的陈述。",
            "正文：你平时更喜欢喝乌龙茶。",
        ] {
            assert!(text.contains(expected), "missing {expected}");
        }
        for forbidden in [
            "m_src",
            "t_b",
            "t_c",
            "t_d",
            "batch-ab",
            "batch-bc",
            "batch-cd",
            "对话整理",
            "role_ref",
            "batch_id",
            "details/",
            "http://",
            "https://",
        ] {
            assert!(!text.contains(forbidden), "leaked {forbidden}");
        }
        check_budget(&plan);
        let references: Vec<_> = plan.references().collect();
        assert_eq!(references.len(), 2);
        assert_eq!(references[0], "档案");
        assert!(references[1].contains(
            "来源：来自角色『小满』的记忆（迁移；经角色『阿禾』转交；经角色『阿星』转交）"
        ));
        assert!(references[1].contains("迁移归属："));
        let body = request_body(&plan);
        for forbidden in [
            "m_src",
            "t_b",
            "t_c",
            "t_d",
            "batch-ab",
            "batch-bc",
            "batch-cd",
            "对话整理",
            "role_ref",
            "batch_id",
            "details/",
            "http://",
            "https://",
        ] {
            assert!(!body.contains(forbidden), "protocol leaked {forbidden}");
        }
        let json: Value = serde_json::from_str(&body).unwrap();
        let messages = json["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["role"].as_str(), Some("system"));
        assert_eq!(messages[0]["content"].as_str(), Some("角色设定"));
        assert_eq!(messages[1]["role"].as_str(), Some("system"));
        assert_eq!(
            messages[1]["content"].as_str(),
            Some(references[0].as_str())
        );
        assert_eq!(messages[2]["role"].as_str(), Some("system"));
        assert_eq!(
            messages[2]["content"].as_str(),
            Some(references[1].as_str())
        );
        assert_eq!(messages[3]["role"].as_str(), Some("user"));
        assert_eq!(messages[3]["content"].as_str(), Some("乌龙茶"));

        // 不重算 transferable：#32 选取不读取该字段。
        let mut not_transferable = copy.clone();
        not_transferable.entry.transferable = false;
        let plan = select(&chat, "", Some(&empty), &[not_transferable.projection(3)]).unwrap();
        assert_eq!(plan.memory.len(), 1);

        // None 投影保留为未选入/来源无法确认，不丢弃。
        let plan = select(&chat, "", Some(&empty), &[None, copy.projection(3)]).unwrap();
        assert_eq!(plan.memory.len(), 1);
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Unverified)));

        // 无匹配不选，且转交副本不进入核心常备候选。
        let no_match = begin_turn("无关");
        let plan = select(&no_match, "", Some(&empty), &[copy.projection(3)]).unwrap();
        assert!(plan.memory.is_empty());
        assert_eq!(plan.memory_status, Status::NoMatch);
        assert!(!plan
            .omitted
            .iter()
            .any(|(source, _)| matches!(source, Omitted::Memory { .. })));
    }

    #[test]
    fn three_hop_transfer_keeps_type_state_and_verification_and_omits_non_fact_by_reason() {
        let roles = transfer_roles();
        let empty = MemorySnapshot::empty();
        let chat = begin_turn("乌龙茶");

        let mut inference_source = transfer_source();
        inference_source.kind = MemoryKind::RoleInference;
        inference_source.participants = vec!["小满".into(), "你".into()];
        inference_source.body = "小满推断你更喜欢喝乌龙茶".into();
        let inference = three_hop_copy(&inference_source, &roles);
        let plan = select(&chat, "", Some(&empty), &[inference.projection(3)]).unwrap();
        assert_eq!(plan.memory.len(), 1);
        for expected in [
            "类型：角色推断（未经用户确认）",
            "参与者：小满、你",
            "小满的推断未经用户确认，不作为已证实事实。",
            "独立副本，本角色没有亲历。",
            "正文：小满推断你更喜欢喝乌龙茶",
        ] {
            assert!(plan.memory[0].contains(expected), "missing {expected}");
        }

        let mut shared_source = transfer_source();
        shared_source.kind = MemoryKind::SharedExperience;
        shared_source.state = MemoryState::Past;
        shared_source.time = "2026-12-22（至 2026-12-23 已结束）".into();
        shared_source.participants = vec!["你".into(), "小满".into()];
        shared_source.body = "你、小满一起喝过乌龙茶".into();
        shared_source.title = "喝过乌龙茶".into();
        shared_source.tags = vec!["乌龙茶".into()];
        let shared = three_hop_copy(&shared_source, &roles);
        let plan = select(&chat, "", Some(&empty), &[shared.projection(3)]).unwrap();
        assert_eq!(plan.memory.len(), 1);
        for expected in [
            "类型：共同经历",
            "状态：past（过去，已变化）",
            "参与者：你、小满",
            "经历的参与者：你、小满。",
            "独立副本，本角色没有亲历。",
            "正文：你、小满一起喝过乌龙茶",
        ] {
            assert!(plan.memory[0].contains(expected), "missing {expected}");
        }
        assert!(!plan.memory[0].contains("状态：current"));
        check_budget(&plan);

        // 来源不可确认：projection/selection_projection 均为 None，按来源无法确认未选入。
        let mut unverified_source = transfer_source();
        unverified_source.source.verified = false;
        let unverified = three_hop_copy(&unverified_source, &roles);
        assert!(!unverified.origin.original_source_verified);
        assert!(!unverified.entry.source.verified);
        assert!(unverified.projection(3).is_none());
        assert!(unverified.selection_projection(3).is_none());
        let plan = select(&chat, "", Some(&empty), &[unverified.projection(3)]).unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Unverified)));

        // 已移除：旧 projection 为 None，selection_projection 保留 Removed 状态供 #32 记账；
        // 回看只显示数量/原因，不发送占位元数据、旧正文或内部链标识。
        let (removed, _) = memory_transfer::correct(
            &three_hop_copy(&transfer_source(), &roles),
            UserCorrectionAction::Remove,
            None,
            None,
            T4,
        )
        .unwrap();
        assert!(removed.projection(3).is_none());
        let removed_projection = removed.selection_projection(3).unwrap();
        assert_eq!(removed_projection.0.state, MemoryState::Removed);
        let plan = select(&chat, "", Some(&empty), &[Some(removed_projection)]).unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Removed)));
        assert!(!plan
            .omitted
            .iter()
            .any(|(_, reason)| *reason == Reason::Unverified));
        let references: Vec<_> = plan.references().collect();
        assert!(references.is_empty());
        let body = request_body(&plan);
        for forbidden in [
            "已移除",
            "喜欢乌龙茶",
            "你平时更喜欢喝乌龙茶",
            "m_src",
            "t_b",
            "t_c",
            "t_d",
            "batch-ab",
            "batch-bc",
            "batch-cd",
            "role_ref",
            "batch_id",
        ] {
            assert!(!body.contains(forbidden), "removed leaked {forbidden}");
        }

        // 已纠正（Mistaken）：保留 Retracted 状态，旧正文不外发；未选入原因 Corrected。
        let (retracted, _) = memory_transfer::correct(
            &three_hop_copy(&transfer_source(), &roles),
            UserCorrectionAction::Mistaken,
            None,
            None,
            T4,
        )
        .unwrap();
        assert!(retracted.projection(3).is_none());
        assert_eq!(retracted.entry.state, MemoryState::Retracted);
        assert!(retracted.entry.body.contains("你平时更喜欢喝乌龙茶"));
        let retracted_projection = retracted.selection_projection(3).unwrap();
        let plan = select(&chat, "", Some(&empty), &[Some(retracted_projection)]).unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Corrected)));
        assert!(!plan
            .omitted
            .iter()
            .any(|(_, reason)| *reason == Reason::Unverified));
        let references: Vec<_> = plan.references().collect();
        assert!(references.is_empty());
        let body = request_body(&plan);
        for forbidden in [
            "喜欢乌龙茶",
            "你平时更喜欢喝乌龙茶",
            "m_src",
            "t_b",
            "t_c",
            "t_d",
            "batch-ab",
            "batch-bc",
            "batch-cd",
            "role_ref",
            "batch_id",
        ] {
            assert!(!body.contains(forbidden), "retracted leaked {forbidden}");
        }
    }

    #[test]
    fn three_hop_chain_text_counts_toward_budget_and_whole_item_is_omitted() {
        let roles = [
            TransferRole {
                id: 0,
                name: "小满".into(),
            },
            TransferRole {
                id: 1,
                name: "阿禾".into(),
            },
            TransferRole {
                id: 2,
                name: "阿星".into(),
            },
            TransferRole {
                id: 3,
                name: "阿远".repeat(2000),
            },
        ];
        let source = transfer_source();
        let copy = three_hop_copy(&source, &roles);
        let projection = copy.projection(3).unwrap();
        assert!(projection.2.chars().count() > 1500);
        let empty = MemorySnapshot::empty();
        let chat = begin_turn("乌龙茶");
        let plan = select(&chat, "", Some(&empty), &[Some(projection)]).unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan.over_budget());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Budget)));
        assert!(!plan
            .omitted
            .iter()
            .any(|(_, reason)| *reason == Reason::Unverified));
        assert!(plan.references().next().is_none());
        assert_eq!(plan.used, "乌龙茶".chars().count());
        check_budget(&plan);
    }

    #[test]
    fn three_hop_corrected_hop_is_rendered_in_selection() {
        let roles = transfer_roles();
        let source = transfer_source();
        let b = Batch {
            from: &roles[0],
            to: &roles[1],
            at: T1,
            id: "batch-ab",
        }
        .preview(&[(TransferSource::Native(&source), "t_b".into())], &[])
        .unwrap()
        .remove(0)
        .copy;
        let (b_corrected, _) =
            memory_transfer::correct(&b, UserCorrectionAction::Changed, None, Some("上周"), T2)
                .unwrap();
        let c = Batch {
            from: &roles[1],
            to: &roles[2],
            at: T3,
            id: "batch-bc",
        }
        .preview(
            &[(TransferSource::Received(&b_corrected), "t_c".into())],
            &[],
        )
        .unwrap()
        .remove(0)
        .copy;
        let d = Batch {
            from: &roles[2],
            to: &roles[3],
            at: T4,
            id: "batch-cd",
        }
        .preview(&[(TransferSource::Received(&c), "t_d".into())], &[])
        .unwrap()
        .remove(0)
        .copy;
        let chat = begin_turn("乌龙茶");
        let plan = select(
            &chat,
            "",
            Some(&MemorySnapshot::empty()),
            &[d.projection(3)],
        )
        .unwrap();
        assert_eq!(plan.memory.len(), 1);
        for expected in [
            "状态：past（过去，已变化）",
            "来源：来自角色『小满』的记忆（迁移；经角色『阿禾』更正并转交；经角色『阿星』转交）",
            "小满 → 阿禾（2026-12-21T09:00:00Z，转交）",
            "阿禾 → 阿星（2026-12-23T09:00:00Z，更正并转交）",
            "阿星 → 阿远（2026-12-24T09:00:00Z，转交）",
        ] {
            assert!(plan.memory[0].contains(expected), "missing {expected}");
        }
        check_budget(&plan);
    }

    #[test]
    fn recent_window_stops_on_budget_and_marks_earlier_not_checked() {
        let mut chat = Conversation::new();
        complete(&mut chat, "旧问", "旧答");
        complete(&mut chat, "大问", &"大".repeat(2100));
        complete(&mut chat, "近问", &"近".repeat(2000));
        chat.begin_new_turn(&"新".repeat(2000)).unwrap();
        let plan = select(&chat, "", Some(&MemorySnapshot::empty()), &[]).unwrap();
        assert_eq!(plan.selected.len(), 3);
        assert_eq!(plan.selected.first().unwrap().turn_number, 3);
        assert!(plan
            .omitted
            .contains(&(Omitted::Recent { first: 2, last: 2 }, Reason::BudgetStop)));
        assert!(plan
            .omitted
            .contains(&(Omitted::Recent { first: 1, last: 1 }, Reason::NotChecked)));
        assert!(plan.over_budget());
        assert_eq!(plan.history_status, Status::NoMatch);
        assert_eq!(plan.memory_status, Status::Empty);
        check_budget(&plan);
    }

    #[test]
    fn budget_omissions_can_occur_with_budget_left() {
        let mut chat = Conversation::new();
        complete(&mut chat, "饮品", &"长".repeat(5000));
        complete(&mut chat, "近", "答");
        chat.begin_new_turn("饮品").unwrap();
        let plan = select(
            &chat,
            &"档".repeat(1000),
            Some(&MemorySnapshot::empty()),
            &[],
        )
        .unwrap();
        assert!(plan.history.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::History { turn: 1 }, Reason::Budget)));
        assert!(plan
            .omitted
            .contains(&(Omitted::Recent { first: 1, last: 1 }, Reason::BudgetStop)));
        // 未选入按来源顺序：相关历史在近期对话之前。
        assert_eq!(
            plan.omitted,
            vec![
                (Omitted::History { turn: 1 }, Reason::Budget),
                (Omitted::Recent { first: 1, last: 1 }, Reason::BudgetStop),
            ]
        );
        assert!(plan.over_budget());
        assert_eq!(plan.history_status, Status::Excluded);
        assert_eq!(plan.used, 2 + 2 + 1000);
        assert!(plan.used < MAX_CONTEXT_CHARS);
        assert_eq!(
            plan.references().collect::<Vec<_>>(),
            vec!["档".repeat(1000)]
        );
        check_budget(&plan);
    }

    #[test]
    fn retracted_removed_and_unverified_native_entries_are_omitted_by_reason() {
        let (mut chat, snapshot) = fixture("答");
        chat.begin_new_turn("乌龙茶").unwrap();
        let retracted = corrected(&snapshot, UserCorrectionAction::Mistaken, None);
        let plan = select(&chat, "", Some(&retracted), &[]).unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Corrected)));
        assert_eq!(plan.memory_status, Status::Excluded);
        assert!(!plan.over_budget());

        let removed = corrected(&snapshot, UserCorrectionAction::Remove, None);
        let plan = select(&chat, "", Some(&removed), &[]).unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Removed)));
        assert_eq!(plan.memory_status, Status::Excluded);
        assert!(!plan.over_budget());

        let mut unverified = snapshot.clone();
        unverified.entries[0].source.verified = false;
        let plan = select(&chat, "", Some(&unverified), &[]).unwrap();
        assert!(plan.memory.is_empty());
        assert!(plan
            .omitted
            .contains(&(Omitted::Memory { count: 1 }, Reason::Unverified)));
        assert_eq!(plan.memory_status, Status::Excluded);
        assert!(!plan.over_budget());
        // Current 条目的来源无法确认只省略该条，不排除其来源轮次原文。
        assert_eq!(plan.selected.len(), 3);
    }

    #[test]
    fn single_character_tags_and_titles_match_memory_queries() {
        let (mut chat, mut snapshot) = fixture("答");
        snapshot.entries[0].scope = MemoryScope::Detail;
        let mut base = snapshot.entries[0].clone();
        base.source.refs.clear();
        base.source.kind = MemorySourceKind::UserCorrection;
        base.scope = MemoryScope::Detail;
        base.title = "日常".into();
        base.tags = vec!["猫".into()];
        base.id = "m_10".into();
        let mut cat_title = base.clone();
        cat_title.id = "m_11".into();
        cat_title.title = "猫".into();
        cat_title.tags.clear();
        let mut tea_tag = base.clone();
        tea_tag.id = "m_12".into();
        tea_tag.title = "饮品记录".into();
        tea_tag.tags = vec!["茶".into()];
        snapshot.entries.extend([base, cat_title, tea_tag]);

        chat.begin_new_turn("喜欢猫").unwrap();
        let plan = select(&chat, "", Some(&snapshot), &[]).unwrap();
        let titles: Vec<_> = plan
            .memory
            .iter()
            .map(|memory| memory.lines().next().unwrap())
            .collect();
        assert!(titles.contains(&"标题：日常"));
        assert!(titles.contains(&"标题：猫"));
        assert!(!titles.contains(&"标题：饮品记录"));
        assert_eq!(plan.memory_status, Status::Included);
        check_budget(&plan);

        // 单字当前输入也能命中单字标签/标题。
        let mut single = fixture("答").0;
        single.begin_new_turn("猫").unwrap();
        let plan = select(&single, "", Some(&snapshot), &[]).unwrap();
        let titles: Vec<_> = plan
            .memory
            .iter()
            .map(|memory| memory.lines().next().unwrap())
            .collect();
        assert!(titles.contains(&"标题：日常"));
        assert!(titles.contains(&"标题：猫"));
        assert!(!titles.contains(&"标题：饮品记录"));

        let mut tea = fixture("答").0;
        tea.begin_new_turn("茶").unwrap();
        let plan = select(&tea, "", Some(&snapshot), &[]).unwrap();
        let titles: Vec<_> = plan
            .memory
            .iter()
            .map(|memory| memory.lines().next().unwrap())
            .collect();
        assert_eq!(titles, vec!["标题：饮品记录"]);
    }

    #[test]
    fn pair_conflict_in_initial_window_does_not_report_history_no_match() {
        let (mut chat, snapshot) = fixture("旧回复");
        let mut snapshot = corrected(&snapshot, UserCorrectionAction::Mistaken, Some("白茶"));
        snapshot.entries[1].scope = MemoryScope::Detail;
        complete(&mut chat, "近", "答");
        chat.begin_new_turn("其他").unwrap();
        let plan = select(&chat, "", Some(&snapshot), &[]).unwrap();
        // 第 1 轮在初始近期窗口内，因配对条目未选入被冲突截断；它从未作为相关历史候选。
        assert!(plan.history.is_empty());
        assert_eq!(plan.history_status, Status::Empty);
        assert!(plan
            .omitted
            .contains(&(Omitted::Recent { first: 1, last: 1 }, Reason::Conflict)));
        assert_eq!(plan.selected.len(), 3);
        assert!(!plan.over_budget());
    }

    #[test]
    fn omitted_order_groups_sources_and_turns() {
        let mut items = vec![
            (Omitted::Recent { first: 3, last: 4 }, Reason::NotChecked),
            (Omitted::History { turn: 5 }, Reason::Budget),
            (Omitted::Memory { count: 2 }, Reason::Budget),
            (Omitted::Profile, Reason::Budget),
            (Omitted::History { turn: 2 }, Reason::Corrected),
            (Omitted::Recent { first: 1, last: 1 }, Reason::BudgetStop),
        ];
        items.sort_by_key(|&(source, _)| omitted_order(source));
        assert_eq!(
            items.iter().map(|(source, _)| *source).collect::<Vec<_>>(),
            vec![
                Omitted::Profile,
                Omitted::Memory { count: 2 },
                Omitted::History { turn: 2 },
                Omitted::History { turn: 5 },
                Omitted::Recent { first: 1, last: 1 },
                Omitted::Recent { first: 3, last: 4 },
            ]
        );
    }
}
