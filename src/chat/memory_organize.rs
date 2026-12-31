//! 角色记忆整理（#31）：完整轮次、来源锚点、整理范围、请求体构造与提案严格解析。
//! 纯规则：不联网、不落盘、不写日志；请求体只在内存中构造并交给控制器/传输层。

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Map, Value};

use super::conversation::{Conversation, Role};
use super::memory::{
    turn_fingerprint, MemoryEntry, MemoryKind, MemoryProposalDraft, MemoryScope, MemorySnapshot,
    MemoryState, ProposedEntry, SourceRef, MAX_MEMORY_BODY_CHARS, MAX_MEMORY_PARTICIPANTS,
    MAX_MEMORY_PARTICIPANT_CHARS, MAX_MEMORY_TAGS, MAX_MEMORY_TAG_CHARS, MAX_MEMORY_TIME_CHARS,
    MAX_MEMORY_TITLE_CHARS, MAX_ORGANIZE_PROPOSALS, SOURCE_LABEL_ORGANIZE_PREFIX, USER_PARTICIPANT,
};
use super::protocol::MAX_REQUEST_BODY_BYTES;

/// 数据段的固定分节标题（#26 核对与测试依赖这些固定标题）。
pub const HEADING_TURNS: &str = "## 待整理对话";
pub const HEADING_CORE: &str = "## 当前核心记忆";
pub const HEADING_INDEX: &str = "## 记忆索引";
pub const HEADING_CONSTRAINTS: &str = "## 已纠正与已过去约束";
pub const HEADING_REMOVED: &str = "## 已移除来源锚点约束";
/// 分节无内容时的固定占位。
pub const NO_CONTENT: &str = "（无）";

/// 固定整理指令模板；仅替换当前角色名，不包含时间、角色设定、档案或密钥。
/// 输出格式、字段限制、来源轮次与允许的提案种类在此固定。
pub const ORGANIZE_INSTRUCTION_TEMPLATE: &str = r#"你是角色长期记忆整理器。请阅读数据段中的待整理对话、当前核心记忆、记忆索引和约束，把对话中值得长期记住的内容整理为记忆提案。只输出一个严格 JSON 对象，不要输出 Markdown 代码块、解释或任何其他文字。

输出格式（所有字段必须出现且不得增加、改名或省略）：
{"proposals":[{"op":"add","entry":{"title":"…","body":"…","kind":"user_statement","time":"…","participants":["你"],"tags":["…"],"source_turns":[1]}},{"op":"change","target_id":"m_…","new_entry":{"title":"…","body":"…","kind":"user_statement","time":"…","participants":["你"],"tags":["…"],"source_turns":[2]}}]}

规则：
1. 只允许 add 与 change 两种提案。add 只含 op 和 entry；change 只含 op、target_id 和 new_entry，表示“现在变了”：用 new_entry 取代 target_id 指向的当前条目（应用会把旧条目改为过去并保留）。没有值得记住的内容时输出 {"proposals":[]}。
2. 不得改写或删除既有条目，不得改变既有条目的类型，不得产生 retracted 或 removed，不得把已纠正、已移除或已过去的条目重新激活；只能新增条目，或对当前核心记忆/记忆索引中状态为现在的条目提出 change。同一 target_id 最多出现一次。
3. entry 字段固定为 title、body、kind、time、participants、tags、source_turns：
   - title：短标题，1–80 字符，不得含换行；
   - body：自包含陈述，一条只讲一件可独立理解的事，1–300 字符，不得截断；
   - kind：user_statement（用户明确说出）、role_inference（角色对用户的理解或猜测）、shared_experience（用户与角色共同经历）；
   - time：语义时间（如“现在”“2026-12-28 周末”“2026-12 以前”），1–80 字符，不得含换行，不得编造；当前条目不能把旧情况写成现在，过去情况要写明过去或结束语义；
   - participants：1–8 个可读标签，每个 1–40 字符；user_statement 必须含“你”；role_inference 与 shared_experience 必须含“你”和当前角色名“{ROLE_NAME}”；
   - tags：0–8 个自由主题/关键词，每个 1–32 字符；
   - source_turns：非空轮次号数组，只能使用本次待整理对话中出现的轮次号，且该轮内容确实支持该条记忆。
4. 一条只讲一件事；不要重复已有条目；不要记录一次性闲聊、无依据的猜测或与长期记忆无关的内容；role_inference 保持推断语气，不得写成用户事实。
5. 参考当前核心记忆和记忆索引避免重复；已纠正与已过去约束中的条目不得再作为事实或现在；已移除来源锚点约束中的轮次不得重新提取。
6. 只输出 JSON。"#;

/// 一个已保存的完整轮次（用户消息 + 完整助手回复）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganizeTurn {
    /// 轮次号：按用户消息从 1 计；重试不另计。
    pub turn_number: u64,
    pub user_message_id: u64,
    pub assistant_message_id: u64,
    pub user_text: String,
    pub assistant_text: String,
    /// 轮次指纹：`user_text + "\0" + assistant_text` 的 FNV-1a 64。
    pub fingerprint: u64,
}

/// 本次整理请求的组成摘要（供 #26 记录与界面核对）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganizeComposition {
    pub turn_count: usize,
    pub remaining: usize,
    pub core_entries: usize,
    pub index_entries: usize,
    pub retracted_constraints: usize,
    pub past_constraints: usize,
    /// 已移除来源锚点约束中列出的不同轮次数。
    pub removed_anchor_turns: usize,
}

/// 一次整理请求的完整计划：整轮批次、剩余可整理轮数、交给传输层的最终请求体与组成摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganizePlan {
    pub turns: Vec<OrganizeTurn>,
    pub remaining: usize,
    pub body: String,
    pub composition: OrganizeComposition,
}

/// 整理计划错误：没有可整理的完整轮次，或固定指令/记忆摘要/首轮放不进请求体上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrganizeError {
    NoTurns,
    TooLarge,
}

/// 提案响应解析错误；任何一项非法都整份拒绝，不做部分采用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrganizeParseError {
    Empty,
    InvalidJson,
    InvalidStructure,
    TooManyProposals,
    InvalidEntry,
    InvalidSourceTurns,
    InvalidParticipants,
    InvalidTarget,
    DuplicateTarget,
}

/// 固定整理指令：模板只填入当前角色名；时间只出现在数据段首行。
pub fn system_instruction(role_name: &str) -> String {
    ORGANIZE_INSTRUCTION_TEMPLATE.replace("{ROLE_NAME}", role_name.trim())
}

/// 已保存的完整轮次：只取相邻的 user+assistant 成对消息；当前等待/失败轮次、
/// 未回答的用户消息与空白残文都不进入，也不占整理范围。
pub fn complete_turns(conversation: &Conversation) -> Vec<OrganizeTurn> {
    let current_turn_user_id = conversation.turn.as_ref().map(|turn| turn.user_message_id);
    let messages = &conversation.messages;
    let mut turns = Vec::new();
    let mut turn_number = 0u64;
    let mut index = 0usize;
    while index < messages.len() {
        let message = &messages[index];
        if message.role != Role::User {
            index += 1;
            continue;
        }
        turn_number += 1;
        let reply = messages
            .get(index + 1)
            .filter(|reply| reply.role == Role::Assistant);
        let Some(reply) = reply else {
            index += 1;
            continue;
        };
        let is_current_turn = current_turn_user_id == Some(message.id);
        if is_current_turn || message.text.trim().is_empty() || reply.text.trim().is_empty() {
            index += 1;
            continue;
        }
        let fingerprint = turn_fingerprint(&message.text, &reply.text);
        turns.push(OrganizeTurn {
            turn_number,
            user_message_id: message.id,
            assistant_message_id: reply.id,
            user_text: message.text.clone(),
            assistant_text: reply.text.clone(),
            fingerprint,
        });
        index += 2;
    }
    turns
}

/// 轮次的两个来源锚点：用户消息与助手消息，共享同一轮次指纹。
pub fn anchors_for_turn(turn: &OrganizeTurn) -> Vec<SourceRef> {
    vec![
        SourceRef {
            turn_number: turn.turn_number,
            message_id: turn.user_message_id,
            fingerprint: turn.fingerprint,
        },
        SourceRef {
            turn_number: turn.turn_number,
            message_id: turn.assistant_message_id,
            fingerprint: turn.fingerprint,
        },
    ]
}

/// 可整理的完整轮次：排除已整理轮次与含 Removed 来源锚点的轮次，按轮次升序。
/// 移除锚点匹配必须轮次号与指纹同时一致，且消息 ID 是该轮的用户或助手消息之一。
pub fn eligible_turns(conversation: &Conversation, snapshot: &MemorySnapshot) -> Vec<OrganizeTurn> {
    let removed_refs = snapshot.removed_refs();
    let mut turns = complete_turns(conversation);
    turns.retain(|turn| {
        if snapshot.organized_turns.contains(&turn.turn_number) {
            return false;
        }
        !removed_refs.iter().any(|reference| {
            reference.turn_number == turn.turn_number
                && reference.fingerprint == turn.fingerprint
                && (reference.message_id == turn.user_message_id
                    || reference.message_id == turn.assistant_message_id)
        })
    });
    turns.sort_by_key(|turn| turn.turn_number);
    turns
}

struct MemorySections {
    core: String,
    index: String,
    constraints: String,
    removed: String,
    core_entries: usize,
    index_entries: usize,
    retracted_constraints: usize,
    past_constraints: usize,
    removed_anchor_turns: usize,
}

fn participants_text(entry: &MemoryEntry) -> String {
    if entry.participants.is_empty() {
        NO_CONTENT.to_string()
    } else {
        entry.participants.join("、")
    }
}

fn tags_text(entry: &MemoryEntry) -> String {
    if entry.tags.is_empty() {
        NO_CONTENT.to_string()
    } else {
        entry.tags.join("、")
    }
}

fn source_text(entry: &MemoryEntry) -> String {
    if entry.source.verified {
        entry.source.label.clone()
    } else {
        format!("{}（来源不可确认）", entry.source.label)
    }
}

fn render_core_entry(entry: &MemoryEntry) -> String {
    format!(
        "### {}\n- 类型：{}\n- 参与者：{}\n- 时间：{}\n- 来源：{}\n- 编号：{}\n\n{}",
        entry.title,
        entry.kind.label(),
        participants_text(entry),
        entry.time,
        source_text(entry),
        entry.id,
        entry.body
    )
}

fn render_index_entry(entry: &MemoryEntry) -> String {
    format!(
        "- 编号：{}｜标题：{}｜类型：{}｜时间：{}｜标签：{}",
        entry.id,
        entry.title,
        entry.kind.label(),
        entry.time,
        tags_text(entry)
    )
}

fn render_retracted_constraint(entry: &MemoryEntry) -> String {
    format!("- {}「{}」已纠正，不得再作为事实", entry.id, entry.title)
}

fn render_past_constraint(entry: &MemoryEntry) -> String {
    format!(
        "- {}「{}」（{}）只作过去，不得写成现在",
        entry.id, entry.title, entry.time
    )
}

/// 从快照构造数据段的记忆部分；只读原生核心/明细与纠正、移除记录，不含明细正文与移除正文。
fn memory_sections(snapshot: &MemorySnapshot) -> MemorySections {
    let mut core_parts = Vec::new();
    let mut index_parts = Vec::new();
    let mut retracted_parts = Vec::new();
    let mut past_parts = Vec::new();
    let mut removed_turns = BTreeSet::new();
    for entry in &snapshot.entries {
        // 原生整理只读写原生核心/明细；转交区副本不属于整理输入或约束。
        if entry.scope == MemoryScope::Transfer {
            continue;
        }
        match entry.state {
            MemoryState::Current | MemoryState::Past => {
                if entry.scope == MemoryScope::Core {
                    core_parts.push(render_core_entry(entry));
                } else if entry.scope == MemoryScope::Detail {
                    index_parts.push(render_index_entry(entry));
                }
            }
            MemoryState::Retracted => {
                retracted_parts.push(render_retracted_constraint(entry));
            }
            MemoryState::Removed => {
                for reference in &entry.source.refs {
                    removed_turns.insert(reference.turn_number);
                }
            }
        }
        if entry.state == MemoryState::Past {
            past_parts.push(render_past_constraint(entry));
        }
    }
    let core = if core_parts.is_empty() {
        NO_CONTENT.to_string()
    } else {
        core_parts.join("\n\n")
    };
    let core_entries = core_parts.len();
    let index = if index_parts.is_empty() {
        NO_CONTENT.to_string()
    } else {
        index_parts.join("\n")
    };
    let index_entries = index_parts.len();
    let retracted_constraints = retracted_parts.len();
    let past_constraints = past_parts.len();
    let constraints = if retracted_parts.is_empty() && past_parts.is_empty() {
        NO_CONTENT.to_string()
    } else {
        let mut parts = retracted_parts;
        parts.extend(past_parts);
        parts.join("\n")
    };
    let removed = if removed_turns.is_empty() {
        NO_CONTENT.to_string()
    } else {
        removed_turns
            .iter()
            .map(|turn| format!("- 第 {turn} 轮：含已移除条目的来源锚点，不得重新提取或作为事实"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    MemorySections {
        core,
        index,
        constraints,
        removed,
        core_entries,
        index_entries,
        retracted_constraints,
        past_constraints,
        removed_anchor_turns: removed_turns.len(),
    }
}

fn render_turn(turn: &OrganizeTurn, role_name: &str) -> String {
    format!(
        "### 第 {} 轮\n你：{}\n{}：{}",
        turn.turn_number, turn.user_text, role_name, turn.assistant_text
    )
}

#[derive(Serialize)]
struct RequestBody<'a> {
    model: &'a str,
    messages: [BodyMessage<'a>; 2],
    stream: bool,
}

#[derive(Serialize)]
struct BodyMessage<'a> {
    role: &'a str,
    content: &'a str,
}

fn serialize_body(model: &str, system: &str, data: &str) -> String {
    let body = RequestBody {
        model,
        messages: [
            BodyMessage {
                role: "system",
                content: system,
            },
            BodyMessage {
                role: "user",
                content: data,
            },
        ],
        stream: false,
    };
    serde_json::to_string(&body).expect("organize request body serializes")
}

/// JSON 字符串内容的转义后字节数（不含两端引号）；用于精确计算最终请求体大小。
fn escaped_len(text: &str) -> usize {
    serde_json::to_string(text)
        .map(|json| json.len().saturating_sub(2))
        .unwrap_or(usize::MAX)
}

/// 构造整理请求：从最早 eligible 起按序加入整轮，整轮不截断；总请求体 UTF-8 字节
/// 不超过 `MAX_REQUEST_BODY_BYTES`。记忆摘要本身放不下或首轮放不进返回 `TooLarge`。
pub fn plan_organize(
    model: &str,
    role_name: &str,
    snapshot: &MemorySnapshot,
    conversation: &Conversation,
    now: &str,
) -> Result<OrganizePlan, OrganizeError> {
    let eligible = eligible_turns(conversation, snapshot);
    if eligible.is_empty() {
        return Err(OrganizeError::NoTurns);
    }
    let role_name = role_name.trim();
    let system = system_instruction(role_name);
    let sections = memory_sections(snapshot);
    let prefix = format!("当前时间：{now}\n\n{HEADING_TURNS}\n\n");
    let rest = format!(
        "{HEADING_CORE}\n\n{}\n\n{HEADING_INDEX}\n\n{}\n\n{HEADING_CONSTRAINTS}\n\n{}\n\n{HEADING_REMOVED}\n\n{}",
        sections.core, sections.index, sections.constraints, sections.removed
    );
    let base_body = serialize_body(model, &system, &format!("{prefix}{rest}"));
    if base_body.len() > MAX_REQUEST_BODY_BYTES {
        return Err(OrganizeError::TooLarge);
    }
    // 最终数据段 = prefix + blocks.join("\n\n") + "\n\n" + rest；
    // 相对 base（prefix + rest）固定多出分隔用的 "\n\n"（JSON 转义后 4 字节）。
    let mut batch: Vec<OrganizeTurn> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    let mut added_bytes = 4usize;
    for turn in &eligible {
        let block = render_turn(turn, role_name);
        let separator_bytes = if blocks.is_empty() { 0 } else { 4 };
        let extra = separator_bytes + escaped_len(&block);
        if base_body
            .len()
            .saturating_add(added_bytes)
            .saturating_add(extra)
            > MAX_REQUEST_BODY_BYTES
        {
            break;
        }
        added_bytes += extra;
        blocks.push(block);
        batch.push(turn.clone());
    }
    if batch.is_empty() {
        return Err(OrganizeError::TooLarge);
    }
    // 精确复核最终 JSON 长度；理论上上面的字节计算已一致，这里只做兜底。
    let body = loop {
        if batch.is_empty() {
            return Err(OrganizeError::TooLarge);
        }
        let data = format!("{prefix}{}\n\n{rest}", blocks.join("\n\n"));
        let body = serialize_body(model, &system, &data);
        if body.len() <= MAX_REQUEST_BODY_BYTES {
            break body;
        }
        batch.pop();
        blocks.pop();
    };
    let turn_count = batch.len();
    let remaining = eligible.len() - turn_count;
    let composition = OrganizeComposition {
        turn_count,
        remaining,
        core_entries: sections.core_entries,
        index_entries: sections.index_entries,
        retracted_constraints: sections.retracted_constraints,
        past_constraints: sections.past_constraints,
        removed_anchor_turns: sections.removed_anchor_turns,
    };
    Ok(OrganizePlan {
        turns: batch,
        remaining,
        body,
        composition,
    })
}

/// 轮次号标签：单轮「第 N 轮」；连续区间「第 X–Y 轮」；非连续「第 12、14–15 轮」。
/// 输入会先排序去重；空输入返回「（无）」。
pub fn turns_label(turns: &[u64]) -> String {
    let mut numbers: Vec<u64> = turns.to_vec();
    numbers.sort_unstable();
    numbers.dedup();
    if numbers.is_empty() {
        return NO_CONTENT.to_string();
    }
    let mut parts = Vec::new();
    let mut index = 0usize;
    while index < numbers.len() {
        let start = numbers[index];
        let mut end = start;
        while index + 1 < numbers.len() && end.checked_add(1) == Some(numbers[index + 1]) {
            index += 1;
            end = numbers[index];
        }
        if start == end {
            parts.push(start.to_string());
        } else {
            parts.push(format!("{start}–{end}"));
        }
        index += 1;
    }
    format!("第 {} 轮", parts.join("、"))
}

/// 整理来源标签：`对话整理（第…轮）`。
pub fn source_label(turns: &[u64]) -> String {
    format!("{}{}）", SOURCE_LABEL_ORGANIZE_PREFIX, turns_label(turns))
}

fn object_with_exact_keys<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    let object = value.as_object()?;
    if object.len() != keys.len() {
        return None;
    }
    for key in keys {
        if !object.contains_key(*key) {
            return None;
        }
    }
    Some(object)
}

fn bounded_text(
    value: &Value,
    max_chars: usize,
    single_line: bool,
) -> Result<String, OrganizeParseError> {
    let text = value.as_str().ok_or(OrganizeParseError::InvalidEntry)?;
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max_chars
        || (single_line && trimmed.contains(['\n', '\r']))
    {
        return Err(OrganizeParseError::InvalidEntry);
    }
    Ok(trimmed.to_string())
}

fn parse_labels(
    value: &Value,
    max_count: usize,
    max_chars: usize,
    error: OrganizeParseError,
) -> Result<Vec<String>, OrganizeParseError> {
    let array = value.as_array().ok_or(error)?;
    if array.len() > max_count {
        return Err(error);
    }
    let mut labels = Vec::with_capacity(array.len());
    for item in array {
        let text = item.as_str().ok_or(error)?;
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > max_chars {
            return Err(error);
        }
        labels.push(trimmed.to_string());
    }
    Ok(labels)
}

fn parse_kind(value: &str) -> Result<MemoryKind, OrganizeParseError> {
    match value {
        "user_statement" => Ok(MemoryKind::UserStatement),
        "role_inference" => Ok(MemoryKind::RoleInference),
        "shared_experience" => Ok(MemoryKind::SharedExperience),
        _ => Err(OrganizeParseError::InvalidEntry),
    }
}

fn validate_participants(
    kind: MemoryKind,
    participants: &[String],
    role_name: &str,
) -> Result<(), OrganizeParseError> {
    let has_user = participants
        .iter()
        .any(|participant| participant == USER_PARTICIPANT);
    if !has_user {
        return Err(OrganizeParseError::InvalidParticipants);
    }
    if matches!(
        kind,
        MemoryKind::RoleInference | MemoryKind::SharedExperience
    ) {
        let role_name = role_name.trim();
        if role_name.is_empty()
            || !participants
                .iter()
                .any(|participant| participant == role_name)
        {
            return Err(OrganizeParseError::InvalidParticipants);
        }
    }
    Ok(())
}

fn parse_source_turns(
    value: &Value,
    batch_turns: &BTreeSet<u64>,
) -> Result<Vec<u64>, OrganizeParseError> {
    let array = value
        .as_array()
        .ok_or(OrganizeParseError::InvalidSourceTurns)?;
    if array.is_empty() {
        return Err(OrganizeParseError::InvalidSourceTurns);
    }
    let mut turns = Vec::with_capacity(array.len());
    for item in array {
        let turn = item
            .as_u64()
            .ok_or(OrganizeParseError::InvalidSourceTurns)?;
        if !batch_turns.contains(&turn) {
            return Err(OrganizeParseError::InvalidSourceTurns);
        }
        turns.push(turn);
    }
    turns.sort_unstable();
    turns.dedup();
    Ok(turns)
}

fn parse_entry(
    value: &Value,
    batch_turns: &BTreeSet<u64>,
    role_name: &str,
) -> Result<ProposedEntry, OrganizeParseError> {
    let object = object_with_exact_keys(
        value,
        &[
            "title",
            "body",
            "kind",
            "time",
            "participants",
            "tags",
            "source_turns",
        ],
    )
    .ok_or(OrganizeParseError::InvalidEntry)?;
    let title = bounded_text(
        object.get("title").expect("key checked"),
        MAX_MEMORY_TITLE_CHARS,
        true,
    )?;
    let body = bounded_text(
        object.get("body").expect("key checked"),
        MAX_MEMORY_BODY_CHARS,
        false,
    )?;
    let time = bounded_text(
        object.get("time").expect("key checked"),
        MAX_MEMORY_TIME_CHARS,
        true,
    )?;
    let kind = parse_kind(
        object
            .get("kind")
            .and_then(Value::as_str)
            .ok_or(OrganizeParseError::InvalidEntry)?,
    )?;
    let participants = parse_labels(
        object.get("participants").expect("key checked"),
        MAX_MEMORY_PARTICIPANTS,
        MAX_MEMORY_PARTICIPANT_CHARS,
        OrganizeParseError::InvalidParticipants,
    )?;
    let tags = parse_labels(
        object.get("tags").expect("key checked"),
        MAX_MEMORY_TAGS,
        MAX_MEMORY_TAG_CHARS,
        OrganizeParseError::InvalidEntry,
    )?;
    let source_turns = parse_source_turns(
        object.get("source_turns").expect("key checked"),
        batch_turns,
    )?;
    validate_participants(kind, &participants, role_name)?;
    Ok(ProposedEntry {
        title,
        body,
        kind,
        time,
        participants,
        tags,
        source_turns,
    })
}

fn target_is_current(snapshot: &MemorySnapshot, target_id: &str) -> bool {
    snapshot.entries.iter().any(|entry| {
        entry.id == target_id
            && entry.state == MemoryState::Current
            && matches!(entry.scope, MemoryScope::Core | MemoryScope::Detail)
    })
}

/// 严格解析整理响应：只接受 `{"proposals":[...]}`；未知/缺字段、类型错、超 32 项、
/// 字段长度/数量/类型非法、source_turns 越出批次、participants 不合规则、
/// change 目标不存在/非当前/重复，任何一项非法都整份拒绝。
///
/// `body` 是模型助手输出内容（严格 JSON 对象），不是 HTTP 响应信封。
pub fn parse_organize_response(
    body: &str,
    snapshot: &MemorySnapshot,
    batch: &[OrganizeTurn],
    role_name: &str,
) -> Result<Vec<MemoryProposalDraft>, OrganizeParseError> {
    if body.trim().is_empty() {
        return Err(OrganizeParseError::Empty);
    }
    let value: Value = serde_json::from_str(body).map_err(|_| OrganizeParseError::InvalidJson)?;
    let root = object_with_exact_keys(&value, &["proposals"])
        .ok_or(OrganizeParseError::InvalidStructure)?;
    let proposals = root
        .get("proposals")
        .and_then(Value::as_array)
        .ok_or(OrganizeParseError::InvalidStructure)?;
    if proposals.len() > MAX_ORGANIZE_PROPOSALS {
        return Err(OrganizeParseError::TooManyProposals);
    }
    let batch_turns: BTreeSet<u64> = batch.iter().map(|turn| turn.turn_number).collect();
    let mut targets = BTreeSet::new();
    let mut drafts = Vec::with_capacity(proposals.len());
    for proposal in proposals {
        let object = proposal
            .as_object()
            .ok_or(OrganizeParseError::InvalidStructure)?;
        let op = object
            .get("op")
            .and_then(Value::as_str)
            .ok_or(OrganizeParseError::InvalidStructure)?;
        match op {
            "add" => {
                let fields = object_with_exact_keys(proposal, &["op", "entry"])
                    .ok_or(OrganizeParseError::InvalidStructure)?;
                let entry = parse_entry(
                    fields.get("entry").expect("key checked"),
                    &batch_turns,
                    role_name,
                )?;
                drafts.push(MemoryProposalDraft::Add { entry });
            }
            "change" => {
                let fields = object_with_exact_keys(proposal, &["op", "target_id", "new_entry"])
                    .ok_or(OrganizeParseError::InvalidStructure)?;
                let target_id = fields
                    .get("target_id")
                    .and_then(Value::as_str)
                    .ok_or(OrganizeParseError::InvalidStructure)?;
                if target_id.is_empty() || !target_is_current(snapshot, target_id) {
                    return Err(OrganizeParseError::InvalidTarget);
                }
                if !targets.insert(target_id.to_string()) {
                    return Err(OrganizeParseError::DuplicateTarget);
                }
                let entry = parse_entry(
                    fields.get("new_entry").expect("key checked"),
                    &batch_turns,
                    role_name,
                )?;
                drafts.push(MemoryProposalDraft::Change {
                    target_id: target_id.to_string(),
                    new_entry: entry,
                });
            }
            _ => return Err(OrganizeParseError::InvalidStructure),
        }
    }
    Ok(drafts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::conversation::{
        Conversation, ErrorCode, Message, Turn, TurnState, CONVERSATION_VERSION,
    };
    use crate::chat::memory::{MemoryLinks, MemorySource, MemorySourceKind, MEMORY_VERSION};
    use serde_json::json;

    const NOW: &str = "2026-12-31T15:00:00Z";

    fn message(id: u64, role: Role, text: &str) -> Message {
        Message {
            id,
            role,
            text: text.to_string(),
        }
    }

    fn conversation(messages: Vec<Message>, turn: Option<Turn>) -> Conversation {
        Conversation {
            version: CONVERSATION_VERSION,
            last_attempt_id: 10,
            messages,
            turn,
        }
    }

    fn paired(messages: &mut Vec<Message>, user: &str, assistant: &str) {
        let user_id = messages.len() as u64 + 1;
        messages.push(message(user_id, Role::User, user));
        let assistant_id = messages.len() as u64 + 1;
        messages.push(message(assistant_id, Role::Assistant, assistant));
    }

    fn complete_conversation(pairs: &[(&str, &str)]) -> Conversation {
        let mut messages = Vec::new();
        for (user, assistant) in pairs {
            paired(&mut messages, user, assistant);
        }
        conversation(messages, None)
    }

    fn base_entry(id: &str, title: &str, body: &str) -> MemoryEntry {
        MemoryEntry {
            id: id.to_string(),
            version: 1,
            title: title.to_string(),
            body: body.to_string(),
            kind: MemoryKind::UserStatement,
            state: MemoryState::Current,
            time: "现在".to_string(),
            recorded_at: "2026-12-31T00:00:00Z".to_string(),
            participants: vec!["你".to_string()],
            source: MemorySource {
                label: "对话整理（第 1 轮）".to_string(),
                kind: MemorySourceKind::Organize,
                refs: Vec::new(),
                verified: true,
            },
            tags: Vec::new(),
            links: MemoryLinks::default(),
            scope: MemoryScope::Core,
            transferable: crate::chat::memory::transferable_content(title, &[], body),
        }
    }

    fn memory_snapshot(entries: Vec<MemoryEntry>, organized_turns: Vec<u64>) -> MemorySnapshot {
        MemorySnapshot {
            version: MEMORY_VERSION,
            memory_revision: 1,
            native_revision: 1,
            next_entry_seq: 100,
            organized_turns,
            entries,
        }
    }

    fn batch_turns(turn_numbers: &[u64]) -> Vec<OrganizeTurn> {
        turn_numbers
            .iter()
            .map(|&turn_number| OrganizeTurn {
                turn_number,
                user_message_id: turn_number * 10,
                assistant_message_id: turn_number * 10 + 1,
                user_text: format!("u{turn_number}"),
                assistant_text: format!("a{turn_number}"),
                fingerprint: turn_fingerprint(
                    &format!("u{turn_number}"),
                    &format!("a{turn_number}"),
                ),
            })
            .collect()
    }

    fn add_entry_value(
        title: &str,
        body: &str,
        kind: &str,
        time: &str,
        participants: &[&str],
        tags: &[&str],
        source_turns: &[u64],
    ) -> Value {
        json!({
            "title": title,
            "body": body,
            "kind": kind,
            "time": time,
            "participants": participants,
            "tags": tags,
            "source_turns": source_turns,
        })
    }

    fn simple_add() -> Value {
        json!({
            "op": "add",
            "entry": add_entry_value(
                "新标题",
                "新正文",
                "user_statement",
                "现在",
                &["你"],
                &["生活"],
                &[1],
            ),
        })
    }

    fn parse_body(proposals: Vec<Value>) -> String {
        json!({ "proposals": proposals }).to_string()
    }

    fn parse_snapshot() -> MemorySnapshot {
        let mut core = base_entry("m_1", "核心当前", "核心当前正文");
        core.source.refs = vec![SourceRef {
            turn_number: 1,
            message_id: 10,
            fingerprint: 123,
        }];
        let mut detail = base_entry("m_2", "明细当前", "明细当前正文");
        detail.scope = MemoryScope::Detail;
        let mut past = base_entry("m_3", "核心过去", "核心过去正文");
        past.state = MemoryState::Past;
        past.time = "2026-12 以前".to_string();
        let mut retracted = base_entry("m_4", "已纠正", "已纠正正文");
        retracted.state = MemoryState::Retracted;
        let mut removed = base_entry("m_5", "", "");
        removed.state = MemoryState::Removed;
        removed.participants.clear();
        removed.time = "已移除（2026-12-31T00:00:00Z）".to_string();
        removed.source.refs = vec![SourceRef {
            turn_number: 2,
            message_id: 20,
            fingerprint: 456,
        }];
        memory_snapshot(vec![core, detail, past, retracted, removed], vec![])
    }

    #[test]
    fn complete_turns_pairs_saved_user_and_assistant_only() {
        let mut messages = Vec::new();
        paired(&mut messages, "第一轮用户", "第一轮助手");
        messages.push(message(3, Role::User, "未回答用户"));
        paired(&mut messages, "第三轮用户", "第三轮助手");
        let pending = Turn {
            user_message_id: 6,
            attempt_id: 2,
            state: TurnState::Pending,
            error: None,
        };
        messages.push(message(6, Role::User, "等待回复用户"));
        let conversation = conversation(messages, Some(pending));
        let turns = complete_turns(&conversation);
        assert_eq!(
            turns
                .iter()
                .map(|turn| turn.turn_number)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(turns[0].user_message_id, 1);
        assert_eq!(turns[0].assistant_message_id, 2);
        assert_eq!(turns[1].user_message_id, 4);
        assert_eq!(turns[1].assistant_message_id, 5);
        assert_eq!(turns[0].user_text, "第一轮用户");
        assert_eq!(turns[0].assistant_text, "第一轮助手");
        assert_eq!(
            turns[0].fingerprint,
            turn_fingerprint("第一轮用户", "第一轮助手")
        );
    }

    #[test]
    fn complete_turns_excludes_failed_pending_and_blank_partial() {
        let mut messages = Vec::new();
        paired(&mut messages, "第一轮用户", "第一轮助手");
        messages.push(message(3, Role::User, "失败用户"));
        let failed = Turn {
            user_message_id: 3,
            attempt_id: 2,
            state: TurnState::Failed,
            error: Some(ErrorCode::Interrupted),
        };
        let failed_conversation = conversation(messages, Some(failed));
        assert_eq!(
            complete_turns(&failed_conversation)
                .iter()
                .map(|turn| turn.turn_number)
                .collect::<Vec<_>>(),
            vec![1]
        );

        let mut messages = Vec::new();
        messages.push(message(1, Role::User, "残文用户"));
        messages.push(message(2, Role::Assistant, "   "));
        paired(&mut messages, "第二轮用户", "第二轮助手");
        let partial = conversation(messages, None);
        let turns = complete_turns(&partial);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn_number, 2);
        assert_eq!(turns[0].user_text, "第二轮用户");
    }

    #[test]
    fn anchors_share_turn_and_fingerprint() {
        let turns = batch_turns(&[7]);
        let anchors = anchors_for_turn(&turns[0]);
        assert_eq!(anchors.len(), 2);
        assert_eq!(anchors[0].turn_number, 7);
        assert_eq!(anchors[0].message_id, 70);
        assert_eq!(anchors[1].message_id, 71);
        assert_eq!(anchors[0].fingerprint, turns[0].fingerprint);
        assert_eq!(anchors[1].fingerprint, turns[0].fingerprint);
    }

    #[test]
    fn fingerprint_matches_fnv1a_reference_vectors() {
        // FNV-1a 64 of user + "\0" + assistant.
        assert_eq!(turn_fingerprint("", ""), 0xaf63_bd4c_8601_b7df);
        assert_eq!(turn_fingerprint("hello", "world"), 0x9297_92d3_2ae4_9607);
        assert_eq!(turn_fingerprint("ab", "c"), 0xfd61_c083_ef20_0867);
        assert_ne!(turn_fingerprint("ab", "c"), turn_fingerprint("a", "bc"));
        assert_ne!(
            turn_fingerprint("same", "reply"),
            turn_fingerprint("same", "other")
        );
    }

    #[test]
    fn eligible_excludes_organized_and_removed_anchor_turns() {
        let conversation = complete_conversation(&[
            ("一", "答一"),
            ("二", "答二"),
            ("三", "答三"),
            ("四", "答四"),
            ("五", "答五"),
        ]);
        let fp2 = turn_fingerprint("二", "答二");
        let fp3 = turn_fingerprint("三", "答三");
        let fp4 = turn_fingerprint("四", "答四");
        let fp5 = turn_fingerprint("五", "答五");
        let mut removed = base_entry("m_1", "", "");
        removed.state = MemoryState::Removed;
        removed.participants.clear();
        removed.time = "已移除（2026-12-31T00:00:00Z）".to_string();
        removed.source.refs = vec![
            // 第二轮：轮次号+指纹+用户消息 ID 匹配 → 排除。
            SourceRef {
                turn_number: 2,
                message_id: 3,
                fingerprint: fp2,
            },
            // 第三轮：指纹不匹配 → 不排除。
            SourceRef {
                turn_number: 3,
                message_id: 5,
                fingerprint: fp3 ^ 1,
            },
            // 第四轮：消息 ID 不是该轮的用户/助手消息 → 不排除。
            SourceRef {
                turn_number: 4,
                message_id: 999,
                fingerprint: fp4,
            },
            // 第五轮：助手消息 ID 匹配 → 排除。
            SourceRef {
                turn_number: 5,
                message_id: 10,
                fingerprint: fp5,
            },
        ];
        let snapshot = memory_snapshot(vec![removed], vec![1]);
        let eligible = eligible_turns(&conversation, &snapshot);
        assert_eq!(
            eligible
                .iter()
                .map(|turn| turn.turn_number)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        // 已整理进度不重复进入；移除锚点轮次不计入剩余。
        let plan = plan_organize("model", "阿禾", &snapshot, &conversation, NOW).unwrap();
        assert_eq!(
            plan.turns
                .iter()
                .map(|turn| turn.turn_number)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert_eq!(plan.remaining, 0);
        assert_eq!(plan.composition.removed_anchor_turns, 4);
    }

    #[test]
    fn plan_without_eligible_turns_is_no_turns() {
        let empty = MemorySnapshot::empty();
        assert_eq!(
            plan_organize("model", "阿禾", &empty, &Conversation::new(), NOW),
            Err(OrganizeError::NoTurns)
        );
        let conversation = complete_conversation(&[("一", "答一")]);
        let mut snapshot = empty;
        snapshot.organized_turns = vec![1];
        assert_eq!(
            plan_organize("model", "阿禾", &snapshot, &conversation, NOW),
            Err(OrganizeError::NoTurns)
        );
        // 仅剩移除锚点轮次同样不可整理。
        let mut removed = base_entry("m_1", "", "");
        removed.state = MemoryState::Removed;
        removed.participants.clear();
        removed.time = "已移除（2026-12-31T00:00:00Z）".to_string();
        removed.source.refs = vec![SourceRef {
            turn_number: 1,
            message_id: 1,
            fingerprint: turn_fingerprint("一", "答一"),
        }];
        let snapshot = memory_snapshot(vec![removed], vec![]);
        assert_eq!(
            plan_organize("model", "阿禾", &snapshot, &conversation, NOW),
            Err(OrganizeError::NoTurns)
        );
    }

    #[test]
    fn plan_ignores_transfer_entries_and_their_source_anchors() {
        let conversation = complete_conversation(&[("一", "答一")]);
        let mut transfer = base_entry("t_1", "迁移标题", "迁移正文");
        transfer.scope = MemoryScope::Transfer;
        transfer.state = MemoryState::Removed;
        transfer.title.clear();
        transfer.body.clear();
        transfer.participants.clear();
        transfer.time = "已移除（2026-12-31T00:00:00Z）".to_string();
        transfer.source = MemorySource {
            label: "来自角色『小满』的记忆（迁移）".to_string(),
            kind: MemorySourceKind::Transfer,
            refs: vec![SourceRef {
                turn_number: 1,
                message_id: 1,
                fingerprint: turn_fingerprint("一", "答一"),
            }],
            verified: true,
        };
        let snapshot = memory_snapshot(vec![transfer], vec![]);
        let plan = plan_organize("model", "阿禾", &snapshot, &conversation, NOW).unwrap();
        assert_eq!(plan.turns.len(), 1);
        assert_eq!(plan.turns[0].turn_number, 1);
        assert!(!plan.body.contains("迁移"));
        assert!(!plan.body.contains("来自角色"));
        assert_eq!(plan.composition.removed_anchor_turns, 0);
    }

    #[test]
    fn plan_request_body_contains_only_allowed_sections_and_content() {
        let mut messages = Vec::new();
        paired(&mut messages, "第一轮用户", "第一轮助手");
        paired(&mut messages, "第二轮用户", "第二轮助手");
        paired(&mut messages, "第三轮用户", "第三轮助手");
        messages.push(message(7, Role::User, "未完成用户标记"));
        paired(&mut messages, "第五轮用户", "第五轮助手");
        let pending = Turn {
            user_message_id: 10,
            attempt_id: 2,
            state: TurnState::Pending,
            error: None,
        };
        messages.push(message(10, Role::User, "待处理用户标记"));
        let conversation = conversation(messages, Some(pending));

        let mut core_now = base_entry("m_1", "核心现在标题", "核心现在正文标记");
        core_now.participants = vec!["你".to_string(), "阿禾".to_string()];
        core_now.source.label = "对话整理（第 1 轮）".to_string();
        core_now.source.refs = vec![SourceRef {
            turn_number: 1,
            message_id: 987_654_321,
            fingerprint: 11_223_344_556_677_88,
        }];
        core_now.tags = vec!["生活".to_string()];

        let mut core_past = base_entry("m_2", "核心过去标题", "核心过去正文");
        core_past.state = MemoryState::Past;
        core_past.time = "2026-12 以前".to_string();
        core_past.kind = MemoryKind::SharedExperience;
        core_past.participants = vec!["你".to_string(), "阿禾".to_string()];
        core_past.source.label = "你的更正".to_string();
        core_past.source.kind = MemorySourceKind::UserCorrection;
        core_past.source.refs.clear();

        let mut detail_now = base_entry("m_3", "明细现在标题", "明细正文标记");
        detail_now.scope = MemoryScope::Detail;
        detail_now.kind = MemoryKind::RoleInference;
        detail_now.participants = vec!["你".to_string(), "阿禾".to_string()];
        detail_now.time = "现在".to_string();
        detail_now.tags = vec!["旅行".to_string(), "计划".to_string()];

        let mut detail_past = base_entry("m_4", "明细过去标题", "明细过去正文");
        detail_past.scope = MemoryScope::Detail;
        detail_past.state = MemoryState::Past;
        detail_past.time = "至 2026-12-01 已结束".to_string();
        detail_past.source.label = "你的更正".to_string();
        detail_past.source.kind = MemorySourceKind::UserCorrection;

        let mut retracted = base_entry("m_5", "已纠正标题", "已纠正正文标记");
        retracted.state = MemoryState::Retracted;

        let mut removed = base_entry("m_6", "移除标题标记", "移除正文标记");
        removed.state = MemoryState::Removed;
        removed.participants.clear();
        removed.tags.clear();
        removed.time = "已移除（2026-12-31T00:00:00Z）".to_string();
        removed.source.label = "其他角色秘密来源".to_string();
        removed.source.refs = vec![SourceRef {
            turn_number: 3,
            message_id: 5,
            fingerprint: turn_fingerprint("第三轮用户", "第三轮助手"),
        }];

        let snapshot = memory_snapshot(
            vec![
                core_now,
                core_past,
                detail_now,
                detail_past,
                retracted,
                removed,
            ],
            vec![1],
        );
        let plan = plan_organize("model-x", "阿禾", &snapshot, &conversation, NOW).unwrap();
        assert_eq!(
            plan.turns
                .iter()
                .map(|turn| turn.turn_number)
                .collect::<Vec<_>>(),
            vec![2, 5]
        );
        assert_eq!(plan.remaining, 0);
        assert_eq!(
            plan.composition,
            OrganizeComposition {
                turn_count: 2,
                remaining: 0,
                core_entries: 2,
                index_entries: 2,
                retracted_constraints: 1,
                past_constraints: 2,
                removed_anchor_turns: 1,
            }
        );
        assert!(plan.body.len() <= MAX_REQUEST_BODY_BYTES);

        let value: Value = serde_json::from_str(&plan.body).unwrap();
        let object = value.as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["messages", "model", "stream"]);
        assert_eq!(object.get("model"), Some(&json!("model-x")));
        assert_eq!(object.get("stream"), Some(&json!(false)));
        let messages = object.get("messages").unwrap().as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].get("role"), Some(&json!("system")));
        assert_eq!(messages[1].get("role"), Some(&json!("user")));
        let system = messages[0].get("content").unwrap().as_str().unwrap();
        let data = messages[1].get("content").unwrap().as_str().unwrap();

        // 固定指令模板 + 当前角色名；时间只出现在数据段首行。
        assert!(system.contains("只输出一个严格 JSON 对象"));
        assert!(system.contains("user_statement"));
        assert!(system.contains("当前角色名“阿禾”"));
        assert!(!system.contains(NOW));
        assert!(data.starts_with(&format!("当前时间：{NOW}\n\n{HEADING_TURNS}\n\n")));
        let order = [
            HEADING_TURNS,
            HEADING_CORE,
            HEADING_INDEX,
            HEADING_CONSTRAINTS,
            HEADING_REMOVED,
        ]
        .iter()
        .map(|heading| data.find(heading).unwrap())
        .collect::<Vec<_>>();
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]));

        // 可整理对话原文：只含第二轮与第五轮，原文不改写。
        assert!(data.contains("### 第 2 轮\n你：第二轮用户\n阿禾：第二轮助手"));
        assert!(data.contains("### 第 5 轮\n你：第五轮用户\n阿禾：第五轮助手"));
        assert!(!data.contains("第一轮用户"));
        assert!(!data.contains("第三轮用户"));
        assert!(!data.contains("第三轮助手"));
        assert!(!data.contains("未完成用户标记"));
        assert!(!data.contains("待处理用户标记"));

        // 核心全文；索引仅摘要；纠正/过去约束；移除锚点仅轮次号。
        assert!(data.contains("### 核心现在标题"));
        assert!(data.contains("核心现在正文标记"));
        assert!(data.contains("### 核心过去标题"));
        assert!(data.contains("核心过去正文"));
        assert!(data.contains("明细现在标题"));
        assert!(data.contains("类型：角色推断"));
        assert!(data.contains("标签：旅行、计划"));
        assert!(data.contains("- m_5「已纠正标题」已纠正，不得再作为事实"));
        assert!(data.contains("- m_2「核心过去标题」（2026-12 以前）只作过去，不得写成现在"));
        assert!(
            data.contains("- m_4「明细过去标题」（至 2026-12-01 已结束）只作过去，不得写成现在")
        );
        assert!(data.contains("- 第 3 轮：含已移除条目的来源锚点，不得重新提取或作为事实"));

        // 禁止内容：明细/已纠正/移除正文与标题、移除来源、内部 refs、未完成轮次。
        assert!(!data.contains("明细正文标记"));
        assert!(!data.contains("已纠正正文标记"));
        assert!(!data.contains("移除标题标记"));
        assert!(!data.contains("移除正文标记"));
        assert!(!data.contains("其他角色秘密来源"));
        assert!(!plan.body.contains("987654321"));
        assert!(!plan.body.contains("1122334455667788"));
        // 请求体只有 model/messages/stream 与两条 system/user 消息，不带设定、档案、思考或密钥字段。
        assert!(!plan.body.contains("reasoning_effort"));
        assert!(!plan.body.contains("role_prompt"));
        assert!(!plan.body.contains("api_key"));
        assert!(!plan.body.contains("profile"));
        assert!(!plan.body.contains("Authorization"));
    }

    #[test]
    fn plan_uses_placeholder_for_empty_memory_sections() {
        let conversation = complete_conversation(&[("u", "a")]);
        let plan = plan_organize(
            "model",
            "阿禾",
            &MemorySnapshot::empty(),
            &conversation,
            NOW,
        )
        .unwrap();
        let value: Value = serde_json::from_str(&plan.body).unwrap();
        let data = value["messages"][1]["content"].as_str().unwrap();
        assert_eq!(data.matches(NO_CONTENT).count(), 4);
        assert_eq!(
            plan.composition,
            OrganizeComposition {
                turn_count: 1,
                remaining: 0,
                core_entries: 0,
                index_entries: 0,
                retracted_constraints: 0,
                past_constraints: 0,
                removed_anchor_turns: 0,
            }
        );
    }

    #[test]
    fn plan_stops_at_first_turn_that_does_not_fit_and_counts_remaining() {
        let big = "b".repeat(70_000);
        let conversation = complete_conversation(&[
            ("第一轮用户", "第一轮助手"),
            ("第二轮用户", big.as_str()),
            ("第三轮用户", "第三轮助手"),
        ]);
        let plan = plan_organize(
            "model",
            "阿禾",
            &MemorySnapshot::empty(),
            &conversation,
            NOW,
        )
        .unwrap();
        assert_eq!(
            plan.turns
                .iter()
                .map(|turn| turn.turn_number)
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert_eq!(plan.remaining, 2);
        assert_eq!(plan.composition.turn_count, 1);
        assert_eq!(plan.composition.remaining, 2);
        let value: Value = serde_json::from_str(&plan.body).unwrap();
        let data = value["messages"][1]["content"].as_str().unwrap();
        assert!(data.contains("第一轮用户"));
        assert!(data.contains("第一轮助手"));
        assert!(!data.contains("第二轮用户"));
        assert!(!data.contains("第三轮用户"));
        assert!(!data.contains(&"b".repeat(100)));
    }

    #[test]
    fn plan_too_large_when_first_turn_or_memory_summary_does_not_fit() {
        let huge = "x".repeat(70_000);
        let conversation =
            complete_conversation(&[("首轮用户", huge.as_str()), ("次轮用户", "小回复")]);
        assert_eq!(
            plan_organize(
                "model",
                "阿禾",
                &MemorySnapshot::empty(),
                &conversation,
                NOW
            ),
            Err(OrganizeError::TooLarge)
        );

        // 记忆摘要本身超过上限：不截断记忆，直接 TooLarge。
        let mut huge_core = base_entry("m_1", "超长核心", &"记".repeat(70_000));
        huge_core.time = "现在".to_string();
        let snapshot = memory_snapshot(vec![huge_core], vec![]);
        let conversation = complete_conversation(&[("u", "a")]);
        assert_eq!(
            plan_organize("model", "阿禾", &snapshot, &conversation, NOW),
            Err(OrganizeError::TooLarge)
        );
    }

    #[test]
    fn plan_request_body_never_exceeds_64kib_and_whole_turns_shrink() {
        let big = "a".repeat(25_000);
        let conversation = complete_conversation(&[
            ("第一轮用户", big.as_str()),
            ("第二轮用户", big.as_str()),
            ("第三轮用户", big.as_str()),
        ]);
        let plan = plan_organize(
            "model",
            "阿禾",
            &MemorySnapshot::empty(),
            &conversation,
            NOW,
        )
        .unwrap();
        assert_eq!(plan.turns.len(), 2);
        assert_eq!(plan.remaining, 1);
        assert!(plan.body.len() <= MAX_REQUEST_BODY_BYTES);
        let value: Value = serde_json::from_str(&plan.body).unwrap();
        let data = value["messages"][1]["content"].as_str().unwrap();
        assert!(data.contains(&"a".repeat(25_000)));
        assert!(!data.contains("第三轮用户"));
        assert!(!data.contains(&"a".repeat(25_001)));
    }

    #[test]
    fn plan_enforces_exact_64kib_boundary_without_truncation() {
        let plan_with_len = |len: usize| {
            let assistant = "a".repeat(len);
            let conversation = complete_conversation(&[("u", assistant.as_str())]);
            plan_organize(
                "model",
                "阿禾",
                &MemorySnapshot::empty(),
                &conversation,
                NOW,
            )
        };
        assert!(plan_with_len(1).is_ok());
        let mut low = 1usize;
        let mut high = MAX_REQUEST_BODY_BYTES + 1;
        while low + 1 < high {
            let mid = low + (high - low) / 2;
            if plan_with_len(mid).is_ok() {
                low = mid;
            } else {
                high = mid;
            }
        }
        let plan = plan_with_len(low).unwrap();
        assert_eq!(plan.body.len(), MAX_REQUEST_BODY_BYTES);
        assert_eq!(plan_with_len(low + 1).unwrap_err(), OrganizeError::TooLarge);
    }

    #[test]
    fn parse_accepts_add_and_change_and_normalizes_fields() {
        let snapshot = parse_snapshot();
        let batch = batch_turns(&[1, 2, 3]);
        let body = parse_body(vec![
            json!({
                "op": "add",
                "entry": add_entry_value(
                    "  新标题  ",
                    " 新正文 ",
                    "user_statement",
                    " 现在 ",
                    &[" 你 "],
                    &[" 标签 ", "生活"],
                    &[2, 1, 2],
                ),
            }),
            json!({
                "op": "add",
                "entry": add_entry_value(
                    "推断",
                    "推断正文",
                    "role_inference",
                    "现在",
                    &["阿禾", "你"],
                    &[],
                    &[3],
                ),
            }),
            json!({
                "op": "add",
                "entry": add_entry_value(
                    "共同",
                    "共同正文",
                    "shared_experience",
                    "2026-12-30 周末",
                    &["你", "阿禾"],
                    &["旅行"],
                    &[1],
                ),
            }),
            json!({
                "op": "change",
                "target_id": "m_1",
                "new_entry": add_entry_value(
                    "核心更新",
                    "核心更新正文",
                    "user_statement",
                    "现在",
                    &["你"],
                    &["生活"],
                    &[2],
                ),
            }),
            json!({
                "op": "change",
                "target_id": "m_2",
                "new_entry": add_entry_value(
                    "明细更新",
                    "明细更新正文",
                    "shared_experience",
                    "现在",
                    &["你", "阿禾"],
                    &[],
                    &[1, 3],
                ),
            }),
        ]);
        let drafts = parse_organize_response(&body, &snapshot, &batch, "阿禾").unwrap();
        assert_eq!(drafts.len(), 5);
        match &drafts[0] {
            MemoryProposalDraft::Add { entry } => {
                assert_eq!(entry.title, "新标题");
                assert_eq!(entry.body, "新正文");
                assert_eq!(entry.kind, MemoryKind::UserStatement);
                assert_eq!(entry.time, "现在");
                assert_eq!(entry.participants, vec!["你".to_string()]);
                assert_eq!(entry.tags, vec!["标签".to_string(), "生活".to_string()]);
                assert_eq!(entry.source_turns, vec![1, 2]);
            }
            _ => panic!("expected add"),
        }
        match &drafts[1] {
            MemoryProposalDraft::Add { entry } => {
                assert_eq!(entry.kind, MemoryKind::RoleInference);
                assert_eq!(
                    entry.participants,
                    vec!["阿禾".to_string(), "你".to_string()]
                );
                assert!(entry.tags.is_empty());
            }
            _ => panic!("expected add"),
        }
        match &drafts[2] {
            MemoryProposalDraft::Add { entry } => {
                assert_eq!(entry.kind, MemoryKind::SharedExperience);
                assert_eq!(entry.time, "2026-12-30 周末");
            }
            _ => panic!("expected add"),
        }
        match &drafts[3] {
            MemoryProposalDraft::Change {
                target_id,
                new_entry,
            } => {
                assert_eq!(target_id, "m_1");
                assert_eq!(new_entry.title, "核心更新");
            }
            _ => panic!("expected change"),
        }
        match &drafts[4] {
            MemoryProposalDraft::Change {
                target_id,
                new_entry,
            } => {
                assert_eq!(target_id, "m_2");
                assert_eq!(new_entry.source_turns, vec![1, 3]);
            }
            _ => panic!("expected change"),
        }
        assert_eq!(
            parse_organize_response(
                &json!({ "proposals": [] }).to_string(),
                &snapshot,
                &batch,
                "阿禾"
            )
            .unwrap(),
            Vec::new()
        );
    }

    #[test]
    fn parse_rejects_empty_malformed_and_unknown_structure() {
        let snapshot = parse_snapshot();
        let batch = batch_turns(&[1, 2, 3]);
        let check = |body: &str, expected: OrganizeParseError| {
            assert_eq!(
                parse_organize_response(body, &snapshot, &batch, "阿禾"),
                Err(expected),
                "body: {body}"
            );
        };
        check("", OrganizeParseError::Empty);
        check("   \n\t", OrganizeParseError::Empty);
        check("{", OrganizeParseError::InvalidJson);
        check(
            "{\"proposals\":[]} trailing",
            OrganizeParseError::InvalidJson,
        );
        check(
            "```json\n{\"proposals\":[]}\n```",
            OrganizeParseError::InvalidJson,
        );
        check("[]", OrganizeParseError::InvalidStructure);
        check("null", OrganizeParseError::InvalidStructure);
        check("{}", OrganizeParseError::InvalidStructure);
        check(
            "{\"proposals\":[],\"extra\":1}",
            OrganizeParseError::InvalidStructure,
        );
        check("{\"proposals\":{}}", OrganizeParseError::InvalidStructure);
        check("{\"proposals\":[[]]}", OrganizeParseError::InvalidStructure);
        check(
            "{\"proposals\":[{\"op\":\"add\"}]}",
            OrganizeParseError::InvalidStructure,
        );
        let entry = add_entry_value("标题", "正文", "user_statement", "现在", &["你"], &[], &[1]);
        check(
            &json!({"proposals":[{"op":"add","entry":entry,"extra":1}]}).to_string(),
            OrganizeParseError::InvalidStructure,
        );
        check(
            &json!({"proposals":[{"op":"change","target_id":"m_1","new_entry":entry,"entry":entry}]})
                .to_string(),
            OrganizeParseError::InvalidStructure,
        );
        check(
            &json!({"proposals":[{"op":"delete","entry":entry}]}).to_string(),
            OrganizeParseError::InvalidStructure,
        );
        check(
            &json!({"proposals":[{"op":1,"entry":entry}]}).to_string(),
            OrganizeParseError::InvalidStructure,
        );
        check(
            &json!({"proposals":[{"entry":entry}]}).to_string(),
            OrganizeParseError::InvalidStructure,
        );
    }

    #[test]
    fn parse_rejects_more_than_32_proposals_but_accepts_32() {
        let snapshot = parse_snapshot();
        let batch = batch_turns(&[1]);
        let proposal = simple_add();
        let proposals = vec![proposal; 32];
        assert_eq!(
            parse_organize_response(&parse_body(proposals), &snapshot, &batch, "阿禾")
                .unwrap()
                .len(),
            32
        );
        let proposals = vec![simple_add(); 33];
        assert_eq!(
            parse_organize_response(&parse_body(proposals), &snapshot, &batch, "阿禾"),
            Err(OrganizeParseError::TooManyProposals)
        );
    }

    #[test]
    fn parse_rejects_invalid_entry_fields_and_limits() {
        let snapshot = parse_snapshot();
        let batch = batch_turns(&[1, 2]);
        let valid = add_entry_value(
            "标题",
            "正文",
            "user_statement",
            "现在",
            &["你"],
            &["标签"],
            &[1],
        );
        let check = |entry: Value, expected: OrganizeParseError| {
            let body = parse_body(vec![json!({"op":"add","entry":entry})]);
            assert_eq!(
                parse_organize_response(&body, &snapshot, &batch, "阿禾"),
                Err(expected),
                "entry: {entry}"
            );
        };
        // 缺字段与额外字段。
        for field in [
            "title",
            "body",
            "kind",
            "time",
            "participants",
            "tags",
            "source_turns",
        ] {
            let mut entry = valid.clone();
            entry.as_object_mut().unwrap().remove(field);
            check(entry, OrganizeParseError::InvalidEntry);
        }
        let mut extra = valid.clone();
        extra
            .as_object_mut()
            .unwrap()
            .insert("extra".to_string(), json!("x"));
        check(extra, OrganizeParseError::InvalidEntry);
        // 类型错误。
        let mut entry = valid.clone();
        entry["title"] = json!(1);
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["body"] = json!(null);
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["kind"] = json!(1);
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["time"] = json!(["现在"]);
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["participants"] = json!("你");
        check(entry, OrganizeParseError::InvalidParticipants);
        let mut entry = valid.clone();
        entry["participants"] = json!([1]);
        check(entry, OrganizeParseError::InvalidParticipants);
        let mut entry = valid.clone();
        entry["tags"] = json!({"tag": "x"});
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["tags"] = json!([1]);
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["source_turns"] = json!("1");
        check(entry, OrganizeParseError::InvalidSourceTurns);
        let mut entry = valid.clone();
        entry["source_turns"] = json!(["1"]);
        check(entry, OrganizeParseError::InvalidSourceTurns);
        let mut entry = valid.clone();
        entry["source_turns"] = json!([-1]);
        check(entry, OrganizeParseError::InvalidSourceTurns);
        let mut entry = valid.clone();
        entry["source_turns"] = json!([1.5]);
        check(entry, OrganizeParseError::InvalidSourceTurns);
        // 空值与长度限制（按 Unicode 标量）。
        let mut entry = valid.clone();
        entry["title"] = json!("   ");
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["body"] = json!("");
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["time"] = json!(" ");
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["title"] = json!("题".repeat(81));
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["body"] = json!("文".repeat(301));
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["time"] = json!("时".repeat(81));
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["title"] = json!("标\n题");
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["time"] = json!("现\n在");
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["participants"] = json!(["你", "参".repeat(41)]);
        check(entry, OrganizeParseError::InvalidParticipants);
        let mut entry = valid.clone();
        entry["participants"] = json!(["你", ""]);
        check(entry, OrganizeParseError::InvalidParticipants);
        let mut entry = valid.clone();
        entry["tags"] = json!(["标".repeat(33)]);
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["tags"] = json!([""]);
        check(entry, OrganizeParseError::InvalidEntry);
        let mut entry = valid.clone();
        entry["participants"] = json!(["你", "a", "b", "c", "d", "e", "f", "g", "h"]);
        check(entry, OrganizeParseError::InvalidParticipants);
        let mut entry = valid.clone();
        entry["tags"] = json!(["a", "b", "c", "d", "e", "f", "g", "h", "i"]);
        check(entry, OrganizeParseError::InvalidEntry);
        // 非法 kind（不做 trim/大小写宽容）。
        for kind in [
            "user",
            "UserStatement",
            " user_statement ",
            "role-inference",
            "",
        ] {
            let mut entry = valid.clone();
            entry["kind"] = json!(kind);
            check(entry, OrganizeParseError::InvalidEntry);
        }
        // source_turns 为空、越出批次或 0。
        for turns in [json!([]), json!([0]), json!([3])] {
            let mut entry = valid.clone();
            entry["source_turns"] = turns;
            check(entry, OrganizeParseError::InvalidSourceTurns);
        }
    }

    #[test]
    fn parse_enforces_participant_rules() {
        let snapshot = parse_snapshot();
        let batch = batch_turns(&[1]);
        let check = |kind: &str,
                     participants: &[&str],
                     expected: Result<(), OrganizeParseError>| {
            let entry = add_entry_value("标题", "正文", kind, "现在", participants, &[], &[1]);
            let body = parse_body(vec![json!({"op":"add","entry":entry})]);
            let result = parse_organize_response(&body, &snapshot, &batch, "阿禾").map(|drafts| {
                assert_eq!(drafts.len(), 1);
            });
            assert_eq!(
                result, expected,
                "kind {kind} participants {participants:?}"
            );
        };
        check("user_statement", &["你"], Ok(()));
        check("user_statement", &["你", "阿禾"], Ok(()));
        check(
            "user_statement",
            &["阿禾"],
            Err(OrganizeParseError::InvalidParticipants),
        );
        check("role_inference", &["你", "阿禾"], Ok(()));
        check("role_inference", &["阿禾", "你"], Ok(()));
        check(
            "role_inference",
            &["你"],
            Err(OrganizeParseError::InvalidParticipants),
        );
        check(
            "role_inference",
            &["阿禾"],
            Err(OrganizeParseError::InvalidParticipants),
        );
        check("shared_experience", &["你", "阿禾"], Ok(()));
        check(
            "shared_experience",
            &["你"],
            Err(OrganizeParseError::InvalidParticipants),
        );
        check(
            "shared_experience",
            &["阿禾"],
            Err(OrganizeParseError::InvalidParticipants),
        );
        // 角色名与参与者两侧都 trim。
        let entry = add_entry_value(
            "标题",
            "正文",
            "role_inference",
            "现在",
            &[" 你 ", " 阿禾 "],
            &[],
            &[1],
        );
        let body = parse_body(vec![json!({"op":"add","entry":entry})]);
        assert!(parse_organize_response(&body, &snapshot, &batch, " 阿禾 ").is_ok());
    }

    #[test]
    fn parse_validates_change_targets_and_duplicates() {
        let snapshot = parse_snapshot();
        let batch = batch_turns(&[1]);
        let entry = add_entry_value(
            "更新",
            "更新正文",
            "user_statement",
            "现在",
            &["你"],
            &[],
            &[1],
        );
        let check = |target: Value, expected: OrganizeParseError| {
            let body = parse_body(vec![json!({
                "op": "change",
                "target_id": target,
                "new_entry": entry,
            })]);
            assert_eq!(
                parse_organize_response(&body, &snapshot, &batch, "阿禾"),
                Err(expected)
            );
        };
        // 不存在、Past、Retracted、Removed、空字符串都不可作为 change 目标。
        check(json!("m_99"), OrganizeParseError::InvalidTarget);
        check(json!("m_3"), OrganizeParseError::InvalidTarget);
        check(json!("m_4"), OrganizeParseError::InvalidTarget);
        check(json!("m_5"), OrganizeParseError::InvalidTarget);
        check(json!(""), OrganizeParseError::InvalidTarget);
        check(json!(1), OrganizeParseError::InvalidStructure);
        // 重复 target 整份拒绝。
        let body = parse_body(vec![
            json!({"op":"change","target_id":"m_1","new_entry":entry}),
            json!({"op":"change","target_id":"m_1","new_entry":entry}),
        ]);
        assert_eq!(
            parse_organize_response(&body, &snapshot, &batch, "阿禾"),
            Err(OrganizeParseError::DuplicateTarget)
        );
        // 一个合法 add + 一个非法项 → 整份拒绝，不部分采用。
        let body = parse_body(vec![
            simple_add(),
            json!({"op":"change","target_id":"m_99","new_entry":entry}),
        ]);
        assert_eq!(
            parse_organize_response(&body, &snapshot, &batch, "阿禾"),
            Err(OrganizeParseError::InvalidTarget)
        );
        // 目标为当前核心/明细均可。
        let body = parse_body(vec![
            json!({"op":"change","target_id":"m_1","new_entry":entry}),
            json!({"op":"change","target_id":"m_2","new_entry":entry}),
        ]);
        assert_eq!(
            parse_organize_response(&body, &snapshot, &batch, "阿禾")
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn parse_accepts_boundary_lengths() {
        let snapshot = parse_snapshot();
        let batch = batch_turns(&[1]);
        let title = "题".repeat(MAX_MEMORY_TITLE_CHARS);
        let body_text = "文".repeat(MAX_MEMORY_BODY_CHARS);
        let time = "时".repeat(MAX_MEMORY_TIME_CHARS);
        let long_participant = "参".repeat(MAX_MEMORY_PARTICIPANT_CHARS);
        let long_tag = "签".repeat(MAX_MEMORY_TAG_CHARS);
        let mut participants = vec!["你".to_string()];
        participants.push(long_participant);
        participants.extend((0..6).map(|index| format!("p{index}")));
        assert_eq!(participants.len(), MAX_MEMORY_PARTICIPANTS);
        let tags = (0..MAX_MEMORY_TAGS)
            .map(|index| {
                if index == 0 {
                    long_tag.clone()
                } else {
                    format!("t{index}")
                }
            })
            .collect::<Vec<_>>();
        let entry = json!({
            "title": title,
            "body": body_text,
            "kind": "user_statement",
            "time": time,
            "participants": participants,
            "tags": tags,
            "source_turns": [1],
        });
        let body = parse_body(vec![json!({"op":"add","entry":entry})]);
        let drafts = parse_organize_response(&body, &snapshot, &batch, "阿禾").unwrap();
        assert_eq!(drafts.len(), 1);
    }

    #[test]
    fn turns_label_formats_single_ranges_and_gaps() {
        assert_eq!(turns_label(&[]), "（无）");
        assert_eq!(turns_label(&[5]), "第 5 轮");
        assert_eq!(turns_label(&[1, 2, 3]), "第 1–3 轮");
        assert_eq!(turns_label(&[12, 14, 15]), "第 12、14–15 轮");
        assert_eq!(turns_label(&[9, 1, 2, 4, 5, 6, 6]), "第 1–2、4–6、9 轮");
        assert_eq!(source_label(&[12, 14, 15]), "对话整理（第 12、14–15 轮）");
        assert_eq!(source_label(&[3]), "对话整理（第 3 轮）");
        assert_eq!(source_label(&[1, 2]), "对话整理（第 1–2 轮）");
    }

    #[test]
    fn source_label_matches_memory_organize_source_rules() {
        let label = source_label(&[1, 2]);
        assert!(label.starts_with(SOURCE_LABEL_ORGANIZE_PREFIX));
        assert!(label.ends_with('）'));
    }
}
