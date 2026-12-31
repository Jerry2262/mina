//! 单对话模型：消息、轮次/尝试不变量、输入限制与上下文选择。
//! 纯规则，不依赖界面、文件 IO 或平台；可在主机直接测试。

use serde::{Deserialize, Serialize};

/// 单条用户输入上限（Unicode 标量值）。
pub const MAX_USER_TEXT_CHARS: usize = 2000;
/// 一次请求携带的全部消息正文合计上限（Unicode 标量值）。
pub const MAX_CONTEXT_CHARS: usize = 6000;
/// 对话文件版本。
pub const CONVERSATION_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// 聊天链路中的固定错误码；写入 `turn.error`，界面只显示对应固定文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotConfigured,
    Config,
    Network,
    Timeout,
    Auth,
    NotFound,
    RateLimited,
    Rejected,
    Server,
    Redirect,
    TooLarge,
    InvalidResponse,
    Truncated,
    Filtered,
    Storage,
    Interrupted,
    Internal,
    Busy,
}

impl ErrorCode {
    pub fn as_wire(self) -> &'static str {
        match self {
            ErrorCode::NotConfigured => "not_configured",
            ErrorCode::Config => "config",
            ErrorCode::Network => "network",
            ErrorCode::Timeout => "timeout",
            ErrorCode::Auth => "auth",
            ErrorCode::NotFound => "not_found",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::Rejected => "rejected",
            ErrorCode::Server => "server",
            ErrorCode::Redirect => "redirect",
            ErrorCode::TooLarge => "too_large",
            ErrorCode::InvalidResponse => "invalid_response",
            ErrorCode::Truncated => "truncated",
            ErrorCode::Filtered => "filtered",
            ErrorCode::Storage => "storage",
            ErrorCode::Interrupted => "interrupted",
            ErrorCode::Internal => "internal",
            ErrorCode::Busy => "busy",
        }
    }

    pub fn from_wire(code: &str) -> Option<Self> {
        Some(match code {
            "not_configured" => ErrorCode::NotConfigured,
            "config" => ErrorCode::Config,
            "network" => ErrorCode::Network,
            "timeout" => ErrorCode::Timeout,
            "auth" => ErrorCode::Auth,
            "not_found" => ErrorCode::NotFound,
            "rate_limited" => ErrorCode::RateLimited,
            "rejected" => ErrorCode::Rejected,
            "server" => ErrorCode::Server,
            "redirect" => ErrorCode::Redirect,
            "too_large" => ErrorCode::TooLarge,
            "invalid_response" => ErrorCode::InvalidResponse,
            "truncated" => ErrorCode::Truncated,
            "filtered" => ErrorCode::Filtered,
            "storage" => ErrorCode::Storage,
            "interrupted" => ErrorCode::Interrupted,
            "internal" => ErrorCode::Internal,
            "busy" => ErrorCode::Busy,
            _ => return None,
        })
    }

    /// 界面上显示的固定中文文案；服务端正文与异常文本永不进入这里。
    pub fn user_message(self) -> &'static str {
        match self {
            ErrorCode::NotConfigured => "尚未配置模型 API",
            ErrorCode::Config => "模型配置已变化，请重新设置",
            ErrorCode::Network => "网络不可用或无法安全连接模型服务",
            ErrorCode::Timeout => "等待模型回复超时",
            ErrorCode::Auth => "API Key 无效或没有访问权限",
            ErrorCode::NotFound => "接口地址或模型不可用",
            ErrorCode::RateLimited => "请求过于频繁或额度不足",
            ErrorCode::Rejected => "请求被模型服务拒绝，请检查模型名或上下文长度",
            ErrorCode::Server => "模型服务暂时不可用",
            ErrorCode::Redirect => "模型服务地址发生重定向，请检查基础地址",
            ErrorCode::TooLarge => "请求或回复过大",
            ErrorCode::InvalidResponse => "模型返回了无法识别的响应",
            ErrorCode::Truncated => "回复达到长度上限，未保存，请重试",
            ErrorCode::Filtered => "回复被内容过滤拦截，未保存",
            ErrorCode::Storage => "无法保存到本机",
            ErrorCode::Interrupted => "上次发送未完成",
            ErrorCode::Internal => "应用内部错误，请重试",
            ErrorCode::Busy => "上一条消息仍在等待回复",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: u64,
    pub role: Role,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnState {
    Pending,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub user_message_id: u64,
    pub attempt_id: u64,
    pub state: TurnState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorCode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conversation {
    pub version: u32,
    pub last_attempt_id: u64,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<Turn>,
}

/// 发往模型的一条上下文消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMessage {
    pub role: Role,
    pub content: String,
}

/// 选取进请求的一条消息及其所属轮次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedMessage {
    pub role: Role,
    pub content: String,
    /// 所属轮次号：按用户消息先后从 1 计；助手消息归属其回复的用户轮次。
    pub turn_number: u64,
}

/// 未选入轮次的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnselectedReason {
    /// 旧用户消息未获完整回复（失败或未回答），跳过并继续向前选取。
    IncompleteReply,
    /// 完整轮次放不进剩余 6,000 字预算，停止向前选取。
    BudgetStop,
    /// 选取已在更近的轮次停止，更早轮次未再检查。
    NotChecked,
}

/// 共享个人档案在本次上下文选取中的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileSelection {
    /// 未设置（空或全空白）。
    NotSet,
    /// 已整块选入请求。
    Included,
    /// 已设置，但计入会使最近一轮完整对话无法整轮带入，本次不带入。
    ExcludedBudget,
}

/// 一段连续未选入轮次及原因；轮次号含首尾。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnselectedTurns {
    pub first_turn: u64,
    pub last_turn: u64,
    pub reason: UnselectedReason,
}

/// 当前轮次的上下文选取结果：选中消息（历史在前、当前输入最后）与未选入轮次。
/// 未选入项只保留轮次范围和原因，不复制历史正文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPlan {
    pub selected: Vec<PlannedMessage>,
    /// 按轮次从新到旧排列；相邻同原因轮次合并为范围。
    pub unselected: Vec<UnselectedTurns>,
    /// 共享个人档案的选取状态。
    pub profile: ProfileSelection,
}

impl ContextPlan {
    /// 转为请求构造使用的上下文消息；与既有 `context_for_current` 结果一致。
    pub fn context_messages(&self) -> Vec<ContextMessage> {
        self.selected
            .iter()
            .map(|message| ContextMessage {
                role: message.role,
                content: message.content.clone(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputError {
    Empty,
    TooLong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationError {
    EmptyInput,
    InputTooLong,
    PendingTurn,
    NoFailedTurn,
    AttemptMismatch,
    InvalidReply,
}

/// 校验用户输入：仅全空白视为空输入，按 Unicode 标量值计数，原文不裁剪。
pub fn validate_user_input(text: &str) -> Result<(), InputError> {
    if text.trim().is_empty() {
        return Err(InputError::Empty);
    }
    if text.chars().count() > MAX_USER_TEXT_CHARS {
        return Err(InputError::TooLong);
    }
    Ok(())
}

impl Conversation {
    pub fn new() -> Self {
        Self {
            version: CONVERSATION_VERSION,
            last_attempt_id: 0,
            messages: Vec::new(),
            turn: None,
        }
    }

    /// 校验文件形状与不变量；任何失败都按对话损坏处理。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.version != CONVERSATION_VERSION {
            return Err("version");
        }
        for (index, message) in self.messages.iter().enumerate() {
            if message.id != index as u64 + 1 {
                return Err("message id");
            }
            if message.text.trim().is_empty() {
                return Err("empty message");
            }
            match message.role {
                Role::User => {
                    if message.text.chars().count() > MAX_USER_TEXT_CHARS {
                        return Err("user text too long");
                    }
                }
                Role::Assistant => {
                    if index == 0 || self.messages[index - 1].role != Role::User {
                        return Err("assistant without user");
                    }
                }
            }
        }
        if self.messages.is_empty() && self.last_attempt_id != 0 {
            return Err("attempt without messages");
        }
        if !self.messages.is_empty() && self.last_attempt_id == 0 {
            return Err("missing attempt");
        }
        match &self.turn {
            None => {
                if let Some(last) = self.messages.last() {
                    if last.role != Role::Assistant {
                        return Err("unfinished without turn");
                    }
                }
            }
            Some(turn) => {
                let Some(last) = self.messages.last() else {
                    return Err("turn without message");
                };
                if last.role != Role::User || last.id != turn.user_message_id {
                    return Err("turn target");
                }
                if turn.attempt_id == 0 || turn.attempt_id > self.last_attempt_id {
                    return Err("attempt id");
                }
                match turn.state {
                    TurnState::Pending => {
                        if turn.error.is_some() {
                            return Err("pending with error");
                        }
                    }
                    TurnState::Failed => {
                        if turn.error.is_none() {
                            return Err("failed without error");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// 发送新消息：保留旧历史（包括未回答的旧用户消息），替换旧失败轮次，生成新尝试编号。
    pub fn begin_new_turn(&mut self, text: &str) -> Result<u64, ConversationError> {
        validate_user_input(text).map_err(|error| match error {
            InputError::Empty => ConversationError::EmptyInput,
            InputError::TooLong => ConversationError::InputTooLong,
        })?;
        if self
            .turn
            .as_ref()
            .is_some_and(|turn| turn.state == TurnState::Pending)
        {
            return Err(ConversationError::PendingTurn);
        }
        let message_id = self.messages.len() as u64 + 1;
        self.messages.push(Message {
            id: message_id,
            role: Role::User,
            text: text.to_string(),
        });
        self.last_attempt_id += 1;
        let attempt_id = self.last_attempt_id;
        self.turn = Some(Turn {
            user_message_id: message_id,
            attempt_id,
            state: TurnState::Pending,
            error: None,
        });
        Ok(attempt_id)
    }

    /// 重试最新失败轮次：复用同一条用户消息，只换新的尝试编号。
    pub fn begin_retry(&mut self) -> Result<u64, ConversationError> {
        match &self.turn {
            None => return Err(ConversationError::NoFailedTurn),
            Some(turn) if turn.state == TurnState::Pending => {
                return Err(ConversationError::PendingTurn)
            }
            Some(turn) if turn.state == TurnState::Failed => {}
            Some(_) => return Err(ConversationError::NoFailedTurn),
        }
        self.last_attempt_id += 1;
        let attempt_id = self.last_attempt_id;
        let turn = self.turn.as_mut().expect("checked above");
        turn.attempt_id = attempt_id;
        turn.state = TurnState::Pending;
        turn.error = None;
        Ok(attempt_id)
    }

    /// 当前轮次号：按用户消息先后从 1 计，重试不另计。
    pub fn current_turn_number(&self) -> Option<u64> {
        let turn = self.turn.as_ref()?;
        let user_index = self
            .messages
            .iter()
            .position(|message| message.id == turn.user_message_id && message.role == Role::User)?;
        Some(
            self.messages[..=user_index]
                .iter()
                .filter(|message| message.role == Role::User)
                .count() as u64,
        )
    }

    /// 成功：追加助手消息并清除轮次。只接受当前等待中的尝试编号。
    pub fn complete_turn(
        &mut self,
        attempt_id: u64,
        reply: String,
    ) -> Result<(), ConversationError> {
        if reply.trim().is_empty() {
            return Err(ConversationError::InvalidReply);
        }
        let Some(turn) = self.turn.as_ref() else {
            return Err(ConversationError::AttemptMismatch);
        };
        if turn.state != TurnState::Pending || turn.attempt_id != attempt_id {
            return Err(ConversationError::AttemptMismatch);
        }
        let message_id = self.messages.len() as u64 + 1;
        self.messages.push(Message {
            id: message_id,
            role: Role::Assistant,
            text: reply,
        });
        self.turn = None;
        Ok(())
    }

    /// 失败：记录固定错误码，保留用户消息与尝试编号。
    pub fn fail_turn(
        &mut self,
        attempt_id: u64,
        error: ErrorCode,
    ) -> Result<(), ConversationError> {
        let Some(turn) = self.turn.as_mut() else {
            return Err(ConversationError::AttemptMismatch);
        };
        if turn.state != TurnState::Pending || turn.attempt_id != attempt_id {
            return Err(ConversationError::AttemptMismatch);
        }
        turn.state = TurnState::Failed;
        turn.error = Some(error);
        Ok(())
    }

    /// 进程重启后把未完成轮次转为失败 + interrupted；返回是否发生转换。
    pub fn interrupt_pending(&mut self) -> bool {
        let Some(turn) = self.turn.as_mut() else {
            return false;
        };
        if turn.state != TurnState::Pending {
            return false;
        }
        turn.state = TurnState::Failed;
        turn.error = Some(ErrorCode::Interrupted);
        true
    }

    /// 为当前轮次（等待或失败）选取上下文：当前用户消息必含；此前只取完整轮次，
    /// 从新到旧整轮加入，直到 6,000 个 Unicode 标量值预算；放不下即停止。
    pub fn context_for_current(&self) -> Option<Vec<ContextMessage>> {
        self.context_plan().map(|plan| plan.context_messages())
    }

    /// 与 `context_for_current` 同一选取规则，同时给出消息轮次号与未选入轮次/原因。
    pub fn context_plan(&self) -> Option<ContextPlan> {
        self.context_plan_with_profile("")
    }

    /// 在现有上下文预算上纳入共享档案：先保留本次输入与第一个完整最近轮次，
    /// 再整块评估档案（不挤掉最近一轮才可带入），之后继续更早完整轮次。
    pub fn context_plan_with_profile(&self, profile: &str) -> Option<ContextPlan> {
        let turn = self.turn.as_ref()?;
        let current_index = self.messages.len().checked_sub(1)?;
        let current = self.messages.get(current_index)?;
        if current.role != Role::User || current.id != turn.user_message_id {
            return None;
        }

        // 每条消息所属轮次：用户消息从 1 递增，助手消息归属其前面的用户轮次。
        let mut turn_numbers = Vec::with_capacity(self.messages.len());
        let mut turn_count = 0u64;
        for message in &self.messages {
            if message.role == Role::User {
                turn_count += 1;
            }
            turn_numbers.push(turn_count);
        }
        let current_turn = turn_numbers[current_index];

        let mut used = current.text.chars().count();
        let profile_text = profile.trim();
        let profile_chars = profile_text.chars().count();
        let evaluate_profile = |used: usize| -> ProfileSelection {
            if profile_text.is_empty() {
                ProfileSelection::NotSet
            } else if used + profile_chars <= MAX_CONTEXT_CHARS {
                ProfileSelection::Included
            } else {
                ProfileSelection::ExcludedBudget
            }
        };
        let mut profile_selection = ProfileSelection::NotSet;
        let mut profile_evaluated = false;
        let mut first_complete = false;
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        let mut unselected_points: Vec<(u64, UnselectedReason)> = Vec::new();
        let mut cursor = current_index;
        let mut stopped_at: Option<u64> = None;
        let mut malformed = false;
        while cursor >= 2 {
            if self.messages[cursor - 1].role == Role::Assistant {
                if self.messages[cursor - 2].role != Role::User {
                    malformed = true;
                    break;
                }
                let pair_chars = self.messages[cursor - 2].text.chars().count()
                    + self.messages[cursor - 1].text.chars().count();
                if !first_complete {
                    first_complete = true;
                    if used + pair_chars > MAX_CONTEXT_CHARS {
                        let stopped_turn = turn_numbers[cursor - 2];
                        unselected_points.push((stopped_turn, UnselectedReason::BudgetStop));
                        stopped_at = Some(stopped_turn);
                        profile_selection = evaluate_profile(used);
                        profile_evaluated = true;
                        break;
                    }
                    used += pair_chars;
                    pairs.push((cursor - 2, cursor - 1));
                    profile_selection = evaluate_profile(used);
                    if profile_selection == ProfileSelection::Included {
                        used += profile_chars;
                    }
                    profile_evaluated = true;
                    cursor -= 2;
                } else {
                    if used + pair_chars > MAX_CONTEXT_CHARS {
                        let stopped_turn = turn_numbers[cursor - 2];
                        unselected_points.push((stopped_turn, UnselectedReason::BudgetStop));
                        stopped_at = Some(stopped_turn);
                        break;
                    }
                    used += pair_chars;
                    pairs.push((cursor - 2, cursor - 1));
                    cursor -= 2;
                }
            } else {
                // 未回答的旧用户消息不进入后续上下文，继续找更旧的完整轮次。
                unselected_points
                    .push((turn_numbers[cursor - 1], UnselectedReason::IncompleteReply));
                cursor -= 1;
            }
        }
        if !profile_evaluated {
            profile_selection = evaluate_profile(used);
        }

        // 补齐未进入遍历的轮次：预算/结构停止后的更早轮次未再检查；
        // 走到最早端时，未覆盖的轮次是没有完整回复的旧用户消息。
        let mut accounted = vec![false; turn_count as usize + 1];
        accounted[current_turn as usize] = true;
        for &(user_index, _) in &pairs {
            accounted[turn_numbers[user_index] as usize] = true;
        }
        for &(turn_number, _) in &unselected_points {
            accounted[turn_number as usize] = true;
        }
        let stopped_reason = match stopped_at {
            Some(_) => Some(UnselectedReason::NotChecked),
            None if malformed => Some(UnselectedReason::NotChecked),
            None => None,
        };
        let older_until = stopped_at.unwrap_or(current_turn);
        for turn_number in (1..older_until).rev() {
            if !accounted[turn_number as usize] {
                unselected_points.push((
                    turn_number,
                    stopped_reason.unwrap_or(UnselectedReason::IncompleteReply),
                ));
                accounted[turn_number as usize] = true;
            }
        }

        let mut selected = Vec::new();
        for (user_index, assistant_index) in pairs.into_iter().rev() {
            let turn_number = turn_numbers[user_index];
            for message in [&self.messages[user_index], &self.messages[assistant_index]] {
                selected.push(PlannedMessage {
                    role: message.role,
                    content: message.text.clone(),
                    turn_number,
                });
            }
        }
        selected.push(PlannedMessage {
            role: current.role,
            content: current.text.clone(),
            turn_number: current_turn,
        });
        Some(ContextPlan {
            selected,
            unselected: merge_unselected_turns(unselected_points),
            profile: profile_selection,
        })
    }
}

/// 合并从新到旧排列的未选入轮次：相邻且原因相同的轮次合并为一个范围。
fn merge_unselected_turns(points: Vec<(u64, UnselectedReason)>) -> Vec<UnselectedTurns> {
    let mut ranges: Vec<UnselectedTurns> = Vec::new();
    for (turn_number, reason) in points {
        if let Some(last) = ranges.last_mut() {
            if last.reason == reason && last.first_turn == turn_number + 1 {
                last.first_turn = turn_number;
                continue;
            }
        }
        ranges.push(UnselectedTurns {
            first_turn: turn_number,
            last_turn: turn_number,
            reason,
        });
    }
    ranges
}

impl Default for Conversation {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: u64, role: Role, text: &str) -> Message {
        Message {
            id,
            role,
            text: text.to_string(),
        }
    }

    fn pending_turn(user_message_id: u64, attempt_id: u64) -> Turn {
        Turn {
            user_message_id,
            attempt_id,
            state: TurnState::Pending,
            error: None,
        }
    }

    fn failed_turn(user_message_id: u64, attempt_id: u64, error: ErrorCode) -> Turn {
        Turn {
            user_message_id,
            attempt_id,
            state: TurnState::Failed,
            error: Some(error),
        }
    }

    fn conversation(
        messages: Vec<Message>,
        last_attempt_id: u64,
        turn: Option<Turn>,
    ) -> Conversation {
        Conversation {
            version: CONVERSATION_VERSION,
            last_attempt_id,
            messages,
            turn,
        }
    }

    #[test]
    fn validate_accepts_valid_shapes() {
        assert!(Conversation::new().validate().is_ok());
        assert!(conversation(
            vec![
                message(1, Role::User, "hi"),
                message(2, Role::Assistant, "hello")
            ],
            1,
            None
        )
        .validate()
        .is_ok());
        assert!(conversation(
            vec![
                message(1, Role::User, "hi"),
                message(2, Role::Assistant, "hello"),
                message(3, Role::User, "again")
            ],
            2,
            Some(pending_turn(3, 2))
        )
        .validate()
        .is_ok());
        // 旧的未回答用户消息可以留在历史里。
        assert!(conversation(
            vec![
                message(1, Role::User, "first"),
                message(2, Role::User, "second"),
                message(3, Role::Assistant, "answer"),
            ],
            2,
            None
        )
        .validate()
        .is_ok());
        assert!(conversation(
            vec![
                message(1, Role::User, "first"),
                message(2, Role::User, "second")
            ],
            2,
            Some(failed_turn(2, 2, ErrorCode::Auth))
        )
        .validate()
        .is_ok());
    }

    #[test]
    fn validate_rejects_broken_shapes() {
        let base = vec![
            message(1, Role::User, "hi"),
            message(2, Role::Assistant, "hello"),
        ];
        let mut broken = conversation(base.clone(), 1, None);
        broken.version = 2;
        assert!(broken.validate().is_err());

        let mut broken = conversation(base.clone(), 1, None);
        broken.messages[1].id = 3;
        assert!(broken.validate().is_err());

        let broken = conversation(vec![message(1, Role::Assistant, "orphan")], 1, None);
        assert!(broken.validate().is_err());

        let broken = conversation(
            vec![
                message(1, Role::User, "hi"),
                message(2, Role::Assistant, "one"),
                message(3, Role::Assistant, "two"),
            ],
            1,
            None,
        );
        assert!(broken.validate().is_err());

        let broken = conversation(
            vec![message(1, Role::User, "   ")],
            1,
            Some(pending_turn(1, 1)),
        );
        assert!(broken.validate().is_err());

        let broken = conversation(
            vec![message(1, Role::User, &"a".repeat(2001))],
            1,
            Some(pending_turn(1, 1)),
        );
        assert!(broken.validate().is_err());

        let broken = conversation(Vec::new(), 1, None);
        assert!(broken.validate().is_err());

        let broken = conversation(base.clone(), 0, None);
        assert!(broken.validate().is_err());

        let broken = conversation(vec![message(1, Role::User, "hi")], 1, None);
        assert!(broken.validate().is_err());

        let broken = conversation(
            vec![
                message(1, Role::User, "hi"),
                message(2, Role::Assistant, "hello"),
                message(3, Role::User, "x"),
            ],
            2,
            Some(pending_turn(1, 2)),
        );
        assert!(broken.validate().is_err());

        let broken = conversation(
            vec![message(1, Role::User, "hi")],
            1,
            Some(pending_turn(1, 2)),
        );
        assert!(broken.validate().is_err());

        let broken = conversation(
            vec![message(1, Role::User, "hi")],
            1,
            Some(Turn {
                user_message_id: 1,
                attempt_id: 1,
                state: TurnState::Pending,
                error: Some(ErrorCode::Auth),
            }),
        );
        assert!(broken.validate().is_err());

        let broken = conversation(
            vec![message(1, Role::User, "hi")],
            1,
            Some(Turn {
                user_message_id: 1,
                attempt_id: 1,
                state: TurnState::Failed,
                error: None,
            }),
        );
        assert!(broken.validate().is_err());

        let broken = conversation(Vec::new(), 0, Some(pending_turn(1, 1)));
        assert!(broken.validate().is_err());
    }

    #[test]
    fn input_limits_use_unicode_scalars_and_preserve_text() {
        assert_eq!(validate_user_input(""), Err(InputError::Empty));
        assert_eq!(validate_user_input(" \t\n "), Err(InputError::Empty));
        let max = "你".repeat(MAX_USER_TEXT_CHARS);
        assert_eq!(validate_user_input(&max), Ok(()));
        let over = "你".repeat(MAX_USER_TEXT_CHARS + 1);
        assert_eq!(validate_user_input(&over), Err(InputError::TooLong));
        // 表情是单个 Unicode 标量值。
        assert_eq!(
            validate_user_input(&"😀".repeat(MAX_USER_TEXT_CHARS)),
            Ok(())
        );

        let mut conversation = Conversation::new();
        assert_eq!(conversation.begin_new_turn("  hi  "), Ok(1));
        assert_eq!(conversation.messages[0].text, "  hi  ");
        assert_eq!(
            conversation.begin_new_turn(" \t "),
            Err(ConversationError::EmptyInput)
        );
        assert_eq!(
            conversation.begin_new_turn(&over),
            Err(ConversationError::InputTooLong)
        );
        assert_eq!(conversation.messages.len(), 1);
    }

    #[test]
    fn new_turn_retry_and_attempt_numbering() {
        let mut conversation = Conversation::new();
        assert_eq!(conversation.begin_new_turn("first"), Ok(1));
        assert_eq!(conversation.last_attempt_id, 1);
        assert_eq!(conversation.messages.len(), 1);
        assert_eq!(
            conversation.begin_new_turn("blocked"),
            Err(ConversationError::PendingTurn)
        );
        assert_eq!(
            conversation.begin_retry(),
            Err(ConversationError::PendingTurn)
        );

        conversation.fail_turn(1, ErrorCode::Timeout).unwrap();
        assert_eq!(conversation.turn.as_ref().unwrap().state, TurnState::Failed);
        assert_eq!(conversation.begin_retry(), Ok(2));
        assert_eq!(conversation.last_attempt_id, 2);
        assert_eq!(conversation.messages.len(), 1);
        let turn = conversation.turn.as_ref().unwrap();
        assert_eq!(turn.attempt_id, 2);
        assert_eq!(turn.state, TurnState::Pending);
        assert_eq!(turn.error, None);

        conversation.complete_turn(2, "answer".to_string()).unwrap();
        assert_eq!(conversation.turn, None);
        assert_eq!(conversation.messages.len(), 2);
        assert_eq!(conversation.messages[1].role, Role::Assistant);
        assert_eq!(
            conversation.begin_retry(),
            Err(ConversationError::NoFailedTurn)
        );

        // 失败后发新消息：旧用户消息保留，旧失败轮次被替换。
        assert_eq!(conversation.begin_new_turn("second"), Ok(3));
        conversation.fail_turn(3, ErrorCode::Server).unwrap();
        assert_eq!(conversation.begin_new_turn("third"), Ok(4));
        assert_eq!(conversation.messages.len(), 4);
        assert_eq!(conversation.messages[2].role, Role::User);
        assert_eq!(conversation.messages[2].text, "second");
        assert_eq!(conversation.messages[3].text, "third");
        let turn = conversation.turn.as_ref().unwrap();
        assert_eq!(turn.user_message_id, 4);
        assert_eq!(turn.attempt_id, 4);
        conversation.validate().unwrap();
    }

    #[test]
    fn complete_and_fail_require_matching_pending_attempt() {
        let mut conversation = Conversation::new();
        conversation.begin_new_turn("hi").unwrap();
        assert_eq!(
            conversation.complete_turn(99, "reply".to_string()),
            Err(ConversationError::AttemptMismatch)
        );
        assert_eq!(
            conversation.fail_turn(99, ErrorCode::Auth),
            Err(ConversationError::AttemptMismatch)
        );
        assert_eq!(
            conversation.complete_turn(1, "   ".to_string()),
            Err(ConversationError::InvalidReply)
        );
        assert_eq!(conversation.messages.len(), 1);
        conversation.fail_turn(1, ErrorCode::Auth).unwrap();
        assert_eq!(
            conversation.complete_turn(1, "late".to_string()),
            Err(ConversationError::AttemptMismatch)
        );
        assert_eq!(
            conversation.fail_turn(1, ErrorCode::Server),
            Err(ConversationError::AttemptMismatch)
        );
        assert_eq!(conversation.messages.len(), 1);
    }

    #[test]
    fn interrupt_pending_keeps_attempt_and_clears_after_failure() {
        let mut conversation = Conversation::new();
        conversation.begin_new_turn("hi").unwrap();
        assert!(conversation.interrupt_pending());
        let turn = conversation.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Interrupted));
        assert_eq!(turn.attempt_id, 1);
        assert!(!conversation.interrupt_pending());
        assert_eq!(conversation.begin_retry(), Ok(2));
        assert!(conversation.interrupt_pending());
        let turn = conversation.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Interrupted));
        assert_eq!(turn.attempt_id, 2);
        assert_eq!(conversation.messages.len(), 1);
    }

    #[test]
    fn context_uses_newest_complete_rounds_and_current_message() {
        let conversation = conversation(
            vec![
                message(1, Role::User, "u1"),
                message(2, Role::Assistant, "a1"),
                message(3, Role::User, "u2"),
                message(4, Role::Assistant, "a2"),
                message(5, Role::User, "now"),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let context = conversation.context_for_current().unwrap();
        let contents: Vec<&str> = context.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["u1", "a1", "u2", "a2", "now"]);
        let roles: Vec<Role> = context.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                Role::User,
                Role::Assistant,
                Role::User,
                Role::Assistant,
                Role::User
            ]
        );
    }

    #[test]
    fn context_skips_unanswered_old_users_but_keeps_older_rounds() {
        let conversation = conversation(
            vec![
                message(1, Role::User, "u1"),
                message(2, Role::Assistant, "a1"),
                message(3, Role::User, "unanswered"),
                message(4, Role::User, "u3"),
                message(5, Role::Assistant, "a3"),
                message(6, Role::User, "now"),
            ],
            4,
            Some(pending_turn(6, 4)),
        );
        let context = conversation.context_for_current().unwrap();
        let contents: Vec<&str> = context.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["u1", "a1", "u3", "a3", "now"]);
    }

    #[test]
    fn context_budget_is_exact_and_stops_at_first_round_that_does_not_fit() {
        let u1 = "a".repeat(10);
        let a1 = "b".repeat(10);
        let u2 = "c".repeat(3000);
        let a2 = "d".repeat(2900);
        let now = "e".repeat(100);
        let conversation = conversation(
            vec![
                message(1, Role::User, &u1),
                message(2, Role::Assistant, &a1),
                message(3, Role::User, &u2),
                message(4, Role::Assistant, &a2),
                message(5, Role::User, &now),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let context = conversation.context_for_current().unwrap();
        let contents: Vec<&str> = context.iter().map(|m| m.content.as_str()).collect();
        // 100 + 3000 + 2900 = 6000 正好放得下；更旧的轮次即使很小也不再加入。
        assert_eq!(contents, vec![u2.as_str(), a2.as_str(), now.as_str()]);
    }

    #[test]
    fn context_stops_when_newest_round_does_not_fit() {
        let u1 = "a".repeat(5);
        let a1 = "b".repeat(5);
        let u2 = "c".repeat(3000);
        let a2 = "d".repeat(2901);
        let now = "e".repeat(100);
        let conversation = conversation(
            vec![
                message(1, Role::User, &u1),
                message(2, Role::Assistant, &a1),
                message(3, Role::User, &u2),
                message(4, Role::Assistant, &a2),
                message(5, Role::User, &now),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let context = conversation.context_for_current().unwrap();
        let contents: Vec<&str> = context.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec![now.as_str()]);
    }

    #[test]
    fn context_for_retry_includes_current_failed_message_and_skips_other_failures() {
        let conv = conversation(
            vec![
                message(1, Role::User, "u1"),
                message(2, Role::Assistant, "a1"),
                message(3, Role::User, "u2"),
            ],
            2,
            Some(failed_turn(3, 2, ErrorCode::Auth)),
        );
        let context = conv.context_for_current().unwrap();
        let contents: Vec<&str> = context.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["u1", "a1", "u2"]);

        // 旧失败轮次后直接发新消息：旧失败用户消息不进入上下文。
        let conv = conversation(
            vec![
                message(1, Role::User, "old-failed"),
                message(2, Role::User, "new"),
            ],
            2,
            Some(pending_turn(2, 2)),
        );
        let context = conv.context_for_current().unwrap();
        let contents: Vec<&str> = context.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["new"]);
    }

    #[test]
    fn context_requires_a_current_turn() {
        let conversation = conversation(
            vec![
                message(1, Role::User, "hi"),
                message(2, Role::Assistant, "hello"),
            ],
            1,
            None,
        );
        assert!(conversation.context_for_current().is_none());
        assert!(conversation.context_plan().is_none());
    }

    #[test]
    fn context_plan_carries_roles_contents_turn_numbers_and_current_input() {
        let conversation = conversation(
            vec![
                message(1, Role::User, "u1"),
                message(2, Role::Assistant, "a1"),
                message(3, Role::User, "u2"),
                message(4, Role::Assistant, "a2"),
                message(5, Role::User, "now"),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let plan = conversation.context_plan().unwrap();
        let selected: Vec<(&str, Role, u64)> = plan
            .selected
            .iter()
            .map(|message| (message.content.as_str(), message.role, message.turn_number))
            .collect();
        assert_eq!(
            selected,
            vec![
                ("u1", Role::User, 1),
                ("a1", Role::Assistant, 1),
                ("u2", Role::User, 2),
                ("a2", Role::Assistant, 2),
                ("now", Role::User, 3),
            ]
        );
        assert!(plan.unselected.is_empty());
        assert_eq!(
            conversation.context_for_current().unwrap(),
            plan.context_messages()
        );
    }

    #[test]
    fn context_plan_marks_incomplete_old_turns_and_keeps_older_rounds() {
        let conversation = conversation(
            vec![
                message(1, Role::User, "u1"),
                message(2, Role::Assistant, "a1"),
                message(3, Role::User, "unanswered"),
                message(4, Role::User, "u3"),
                message(5, Role::Assistant, "a3"),
                message(6, Role::User, "u4"),
                message(7, Role::User, "now"),
            ],
            4,
            Some(pending_turn(7, 4)),
        );
        let plan = conversation.context_plan().unwrap();
        let selected: Vec<(&str, u64)> = plan
            .selected
            .iter()
            .map(|message| (message.content.as_str(), message.turn_number))
            .collect();
        assert_eq!(
            selected,
            vec![("u1", 1), ("a1", 1), ("u3", 3), ("a3", 3), ("now", 5)]
        );
        assert_eq!(
            plan.unselected,
            vec![
                UnselectedTurns {
                    first_turn: 4,
                    last_turn: 4,
                    reason: UnselectedReason::IncompleteReply,
                },
                UnselectedTurns {
                    first_turn: 2,
                    last_turn: 2,
                    reason: UnselectedReason::IncompleteReply,
                },
            ]
        );
        assert_eq!(
            conversation.context_for_current().unwrap(),
            plan.context_messages()
        );
    }

    #[test]
    fn context_plan_marks_budget_stop_and_unchecked_older_turns() {
        let u1 = "a".repeat(5);
        let a1 = "b".repeat(5);
        let u2 = "c".repeat(5);
        let u3 = "d".repeat(3000);
        let a3 = "e".repeat(2598);
        let u4 = "f".repeat(100);
        let a4 = "g".repeat(100);
        let u5 = "h".repeat(100);
        let a5 = "i".repeat(100);
        let now = "j".repeat(3);
        let conversation = conversation(
            vec![
                message(1, Role::User, &u1),
                message(2, Role::Assistant, &a1),
                message(3, Role::User, &u2),
                message(4, Role::User, &u3),
                message(5, Role::Assistant, &a3),
                message(6, Role::User, &u4),
                message(7, Role::Assistant, &a4),
                message(8, Role::User, &u5),
                message(9, Role::Assistant, &a5),
                message(10, Role::User, &now),
            ],
            7,
            Some(pending_turn(10, 7)),
        );
        let plan = conversation.context_plan().unwrap();
        let selected_contents: Vec<&str> = plan
            .selected
            .iter()
            .map(|message| message.content.as_str())
            .collect();
        assert_eq!(
            selected_contents,
            vec![
                u4.as_str(),
                a4.as_str(),
                u5.as_str(),
                a5.as_str(),
                now.as_str()
            ]
        );
        let selected_turns: Vec<u64> = plan
            .selected
            .iter()
            .map(|message| message.turn_number)
            .collect();
        assert_eq!(selected_turns, vec![4, 4, 5, 5, 6]);
        // 第 3 轮整轮放不下；第 2 轮虽未获完整回复，但停止后不再检查。
        assert_eq!(
            plan.unselected,
            vec![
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
            ]
        );
        assert_eq!(
            conversation.context_for_current().unwrap(),
            plan.context_messages()
        );
    }

    #[test]
    fn context_plan_marks_leading_incomplete_turn_when_selection_reaches_start() {
        let conversation = conversation(
            vec![
                message(1, Role::User, "u1"),
                message(2, Role::User, "u2"),
                message(3, Role::Assistant, "a2"),
                message(4, Role::User, "now"),
            ],
            3,
            Some(pending_turn(4, 3)),
        );
        let plan = conversation.context_plan().unwrap();
        let selected: Vec<(&str, u64)> = plan
            .selected
            .iter()
            .map(|message| (message.content.as_str(), message.turn_number))
            .collect();
        assert_eq!(selected, vec![("u2", 2), ("a2", 2), ("now", 3)]);
        assert_eq!(
            plan.unselected,
            vec![UnselectedTurns {
                first_turn: 1,
                last_turn: 1,
                reason: UnselectedReason::IncompleteReply,
            }]
        );
        assert_eq!(
            conversation.context_for_current().unwrap(),
            plan.context_messages()
        );
    }

    #[test]
    fn error_code_wire_names_match_serde_and_have_messages() {
        let codes = [
            ErrorCode::NotConfigured,
            ErrorCode::Config,
            ErrorCode::Network,
            ErrorCode::Timeout,
            ErrorCode::Auth,
            ErrorCode::NotFound,
            ErrorCode::RateLimited,
            ErrorCode::Rejected,
            ErrorCode::Server,
            ErrorCode::Redirect,
            ErrorCode::TooLarge,
            ErrorCode::InvalidResponse,
            ErrorCode::Truncated,
            ErrorCode::Filtered,
            ErrorCode::Storage,
            ErrorCode::Interrupted,
            ErrorCode::Internal,
            ErrorCode::Busy,
        ];
        for code in codes {
            let wire = code.as_wire();
            assert_eq!(ErrorCode::from_wire(wire), Some(code));
            assert_eq!(serde_json::to_string(&code).unwrap(), format!("\"{wire}\""));
            assert_eq!(
                serde_json::from_str::<ErrorCode>(&format!("\"{wire}\"")).unwrap(),
                code
            );
            assert!(!code.user_message().is_empty());
        }
        assert_eq!(ErrorCode::from_wire("unknown"), None);
    }

    #[test]
    fn context_plan_with_empty_or_whitespace_profile_matches_old_behavior() {
        let conversation = conversation(
            vec![
                message(1, Role::User, "u1"),
                message(2, Role::Assistant, "a1"),
                message(3, Role::User, "u2"),
                message(4, Role::Assistant, "a2"),
                message(5, Role::User, "now"),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let old = conversation.context_plan().unwrap();
        assert_eq!(old.profile, ProfileSelection::NotSet);
        let empty = conversation.context_plan_with_profile("").unwrap();
        assert_eq!(empty, old);
        let whitespace = conversation
            .context_plan_with_profile(" \t\r\n\u{3000} ")
            .unwrap();
        assert_eq!(whitespace.profile, ProfileSelection::NotSet);
        assert_eq!(whitespace.selected, old.selected);
        assert_eq!(whitespace.unselected, old.unselected);
    }

    #[test]
    fn context_plan_with_profile_includes_after_recent_turn_and_drops_older() {
        let conversation = conversation(
            vec![
                message(1, Role::User, &"a".repeat(5)),
                message(2, Role::Assistant, &"b".repeat(5)),
                message(3, Role::User, &"c".repeat(2500)),
                message(4, Role::Assistant, &"d".repeat(2500)),
                message(5, Role::User, "now"),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let profile = "p".repeat(990);
        let plan = conversation.context_plan_with_profile(&profile).unwrap();
        assert_eq!(plan.profile, ProfileSelection::Included);
        let selected: Vec<(&str, u64)> = plan
            .selected
            .iter()
            .map(|message| (message.content.as_str(), message.turn_number))
            .collect();
        assert_eq!(
            selected,
            vec![
                (&"c".repeat(2500) as &str, 2),
                (&"d".repeat(2500) as &str, 2),
                ("now", 3)
            ]
        );
        assert_eq!(
            plan.unselected,
            vec![UnselectedTurns {
                first_turn: 1,
                last_turn: 1,
                reason: UnselectedReason::BudgetStop,
            }]
        );
    }

    #[test]
    fn context_plan_with_profile_excluded_when_it_would_displace_recent_turn() {
        let conversation = conversation(
            vec![
                message(1, Role::User, &"a".repeat(5)),
                message(2, Role::Assistant, &"b".repeat(5)),
                message(3, Role::User, &"c".repeat(2500)),
                message(4, Role::Assistant, &"d".repeat(2500)),
                message(5, Role::User, "now"),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let plan = conversation
            .context_plan_with_profile(&"p".repeat(1000))
            .unwrap();
        assert_eq!(plan.profile, ProfileSelection::ExcludedBudget);
        let selected: Vec<(&str, u64)> = plan
            .selected
            .iter()
            .map(|message| (message.content.as_str(), message.turn_number))
            .collect();
        assert_eq!(
            selected,
            vec![
                (&"a".repeat(5) as &str, 1),
                (&"b".repeat(5) as &str, 1),
                (&"c".repeat(2500) as &str, 2),
                (&"d".repeat(2500) as &str, 2),
                ("now", 3)
            ]
        );
        assert!(plan.unselected.is_empty());
    }

    #[test]
    fn context_plan_with_profile_recent_turn_does_not_fit_still_includes_profile() {
        let conversation = conversation(
            vec![
                message(1, Role::User, &"a".repeat(5)),
                message(2, Role::Assistant, &"b".repeat(5)),
                message(3, Role::User, &"c".repeat(3000)),
                message(4, Role::Assistant, &"d".repeat(2998)),
                message(5, Role::User, "now"),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let plan = conversation
            .context_plan_with_profile(&"p".repeat(1000))
            .unwrap();
        assert_eq!(plan.profile, ProfileSelection::Included);
        assert_eq!(
            plan.selected
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>(),
            vec!["now"]
        );
        assert_eq!(
            plan.unselected,
            vec![
                UnselectedTurns {
                    first_turn: 2,
                    last_turn: 2,
                    reason: UnselectedReason::BudgetStop,
                },
                UnselectedTurns {
                    first_turn: 1,
                    last_turn: 1,
                    reason: UnselectedReason::NotChecked,
                },
            ]
        );
    }

    #[test]
    fn context_plan_with_profile_budget_boundary_and_unicode_scalars() {
        let budgeted = conversation(
            vec![
                message(1, Role::User, &"a".repeat(5)),
                message(2, Role::Assistant, &"b".repeat(5)),
                message(3, Role::User, &"c".repeat(3000)),
                message(4, Role::Assistant, &"d".repeat(2990)),
                message(5, Role::User, "now"),
            ],
            3,
            Some(pending_turn(5, 3)),
        );
        let exact = budgeted.context_plan_with_profile(&"p".repeat(7)).unwrap();
        assert_eq!(exact.profile, ProfileSelection::Included);
        let over = budgeted.context_plan_with_profile(&"p".repeat(8)).unwrap();
        assert_eq!(over.profile, ProfileSelection::ExcludedBudget);
        assert_eq!(
            exact.unselected,
            vec![UnselectedTurns {
                first_turn: 1,
                last_turn: 1,
                reason: UnselectedReason::BudgetStop,
            }]
        );

        let unicode = conversation(
            vec![
                message(1, Role::User, &"a".repeat(1500)),
                message(2, Role::Assistant, &"b".repeat(1500)),
                message(3, Role::User, &"你".repeat(2000)),
            ],
            2,
            Some(pending_turn(3, 2)),
        );
        let plan = unicode
            .context_plan_with_profile(&"😀".repeat(1000))
            .unwrap();
        assert_eq!(plan.profile, ProfileSelection::Included);
        assert_eq!(plan.selected.len(), 3);
        let plan = unicode
            .context_plan_with_profile(&"😀".repeat(1001))
            .unwrap();
        assert_eq!(plan.profile, ProfileSelection::ExcludedBudget);
        assert_eq!(plan.selected.len(), 3);
    }

    #[test]
    fn context_plan_with_profile_without_complete_history_still_includes_profile() {
        let conversation = conversation(
            vec![message(1, Role::User, "old"), message(2, Role::User, "now")],
            2,
            Some(pending_turn(2, 2)),
        );
        let plan = conversation
            .context_plan_with_profile(&"p".repeat(1000))
            .unwrap();
        assert_eq!(plan.profile, ProfileSelection::Included);
        assert_eq!(plan.selected.len(), 1);
        assert_eq!(plan.selected[0].content, "now");
        assert_eq!(
            plan.unselected,
            vec![UnselectedTurns {
                first_turn: 1,
                last_turn: 1,
                reason: UnselectedReason::IncompleteReply,
            }]
        );
    }
}
