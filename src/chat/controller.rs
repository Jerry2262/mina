//! 单请求状态机：先存后发、设置保存、失败重试、尝试编号与旧结果丢弃。
//! 同步、无界面依赖；设置与传输由最小网关注入，方便主机测试。

use super::conversation::{self, Conversation, ErrorCode, InputError, Message, Turn, TurnState};
use super::protocol::{
    self, RequestConfig, RolePromptUpdate, SaveSettingsError, SettingsError, SettingsState,
};
use super::store::{LoadOutcome, Store, UnavailableReason};

/// 设置读取/保存网关。实现方负责把 JNI 失败映射为固定状态/错误。
pub trait SettingsGateway: Send {
    fn summary(&mut self) -> SettingsState;
    fn save(&mut self, request_json: &str) -> Result<SettingsState, SaveSettingsError>;
}

/// 传输网关。正常路径异步回调 `on_result`；返回 `Err` 表示调用本身失败（按 internal）。
pub trait TransportGateway: Send {
    fn send(&mut self, attempt_id: u64, endpoint_url: &str, request_body: &str) -> Result<(), ()>;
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
    Failed,
    Empty,
    Ready,
}

/// 界面渲染所需的完整投影；规则与存档才是真源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSnapshot {
    pub loading: bool,
    pub settings: SettingsState,
    pub conversation: ConversationView,
}

impl ChatSnapshot {
    pub fn loading() -> Self {
        Self {
            loading: true,
            settings: SettingsState::Missing,
            conversation: ConversationView::Loading,
        }
    }

    pub fn phase(&self) -> ChatPhase {
        if self.loading || matches!(&self.conversation, ConversationView::Loading) {
            return ChatPhase::Loading;
        }
        if matches!(&self.conversation, ConversationView::Unavailable(_)) {
            return ChatPhase::Unavailable;
        }
        if !self.settings.is_configured() {
            return if matches!(&self.settings, SettingsState::Unreadable) {
                ChatPhase::ConfigUnreadable
            } else {
                ChatPhase::Unconfigured
            };
        }
        let ConversationView::Ready { conversation, .. } = &self.conversation else {
            return ChatPhase::Unavailable;
        };
        match &conversation.turn {
            Some(turn) if turn.state == TurnState::Pending => ChatPhase::Waiting,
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

    /// 设置入口在读取中与等待回复时禁用；对话不可用或未配置时仍可用。
    pub fn settings_enabled(&self) -> bool {
        !self.loading && self.pending_attempt().is_none()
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryOutcome {
    Accepted { attempt_id: u64 },
    Rejected(RetryRejection),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveSettingsOutcome {
    Saved(SettingsState),
    Invalid,
    KeyRequired,
    /// 角色设定超过 2000 字（桥错误码 role_too_long）。
    RoleTooLong,
    /// 角色设定包含不支持的字符（桥错误码 role_invalid）。
    RoleInvalid,
    Storage,
    /// 请求进行中禁止改配置；界面同时禁用设置入口，这里是控制器层兜底。
    Busy,
}

pub struct ChatController {
    store: Store,
    settings: Box<dyn SettingsGateway>,
    transport: Box<dyn TransportGateway>,
    settings_state: SettingsState,
    conversation: Option<Conversation>,
    unavailable: Option<UnavailableReason>,
    corrupted: bool,
    loaded: bool,
}

impl ChatController {
    pub fn new(
        store: Store,
        settings: Box<dyn SettingsGateway>,
        transport: Box<dyn TransportGateway>,
    ) -> Self {
        Self {
            store,
            settings,
            transport,
            settings_state: SettingsState::Missing,
            conversation: None,
            unavailable: None,
            corrupted: false,
            loaded: false,
        }
    }

    /// 首次读取本机对话与设置摘要；只执行一次，不发起网络请求。
    pub fn load(&mut self) -> ChatSnapshot {
        if !self.loaded {
            self.settings_state = self.settings.summary();
            match self.store.load() {
                LoadOutcome::Loaded {
                    conversation,
                    corrupted,
                } => {
                    self.conversation = Some(conversation);
                    self.unavailable = None;
                    self.corrupted = corrupted;
                }
                LoadOutcome::Unavailable(reason) => {
                    self.conversation = None;
                    self.unavailable = Some(reason);
                    self.corrupted = false;
                }
            }
            self.loaded = true;
        }
        self.snapshot()
    }

    pub fn snapshot(&self) -> ChatSnapshot {
        let conversation = if !self.loaded {
            ConversationView::Loading
        } else if let Some(conversation) = &self.conversation {
            ConversationView::Ready {
                conversation: conversation.clone(),
                corrupted: self.corrupted,
            }
        } else {
            ConversationView::Unavailable(self.unavailable.unwrap_or(UnavailableReason::Storage))
        };
        ChatSnapshot {
            loading: !self.loaded,
            settings: self.settings_state.clone(),
            conversation,
        }
    }

    /// 发送新消息：校验 -> 保存用户消息与等待状态 -> 清空由界面负责 -> 发出请求。
    pub fn send_message(&mut self, text: &str) -> SendOutcome {
        if !self.loaded {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        }
        let Some(current) = self.conversation.clone() else {
            return SendOutcome::Rejected(SendRejection::Unavailable);
        };
        if current
            .turn
            .as_ref()
            .is_some_and(|turn| turn.state == TurnState::Pending)
        {
            return SendOutcome::Rejected(SendRejection::Busy);
        }
        match conversation::validate_user_input(text) {
            Err(InputError::Empty) => return SendOutcome::Rejected(SendRejection::Empty),
            Err(InputError::TooLong) => return SendOutcome::Rejected(SendRejection::TooLong),
            Ok(()) => {}
        }
        let config = match self.prepare_request_config() {
            Ok(config) => config,
            Err(rejection) => return SendOutcome::Rejected(rejection),
        };
        let mut next = current;
        let attempt_id = match next.begin_new_turn(text) {
            Ok(attempt_id) => attempt_id,
            Err(_) => return SendOutcome::Rejected(SendRejection::Unavailable),
        };
        if self.store.save(&next).is_err() {
            return SendOutcome::Rejected(SendRejection::NotSaved);
        }
        self.conversation = Some(next);
        self.dispatch(attempt_id, &config);
        SendOutcome::Accepted { attempt_id }
    }

    /// 重试最新失败轮次：复用用户消息，写入新的等待状态后再发送。
    pub fn retry(&mut self) -> RetryOutcome {
        if !self.loaded {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        }
        let Some(current) = self.conversation.clone() else {
            return RetryOutcome::Rejected(RetryRejection::Unavailable);
        };
        match current.turn.as_ref() {
            Some(turn) if turn.state == TurnState::Pending => {
                return RetryOutcome::Rejected(RetryRejection::Busy)
            }
            Some(turn) if turn.state == TurnState::Failed => {}
            _ => return RetryOutcome::Rejected(RetryRejection::NothingToRetry),
        }
        let config = match self.prepare_request_config() {
            Ok(config) => config,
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
        if self.store.save(&next).is_err() {
            return RetryOutcome::Rejected(RetryRejection::NotSaved);
        }
        self.conversation = Some(next);
        self.dispatch(attempt_id, &config);
        RetryOutcome::Accepted { attempt_id }
    }

    /// 处理传输回调；只有当前等待中的尝试编号才被接受，其余全部丢弃。
    pub fn on_result(&mut self, attempt_id: u64, result_json: &str) {
        let Some(current) = self.conversation.clone() else {
            return;
        };
        let Some(turn) = current.turn.as_ref() else {
            return;
        };
        if turn.state != TurnState::Pending || turn.attempt_id != attempt_id {
            return;
        }
        let result = protocol::parse_transport_result(result_json)
            .and_then(|body| protocol::parse_chat_response(&body));
        match result {
            Ok(content) => {
                let mut next = current;
                if next.complete_turn(attempt_id, content).is_err() {
                    return;
                }
                if self.store.save(&next).is_ok() {
                    self.conversation = Some(next);
                } else {
                    // 回复未能落盘：丢弃回复，该轮按存储失败处理。
                    self.fail_attempt(attempt_id, ErrorCode::Storage);
                }
            }
            Err(code) => {
                self.fail_attempt(attempt_id, code);
                if matches!(code, ErrorCode::Config | ErrorCode::NotConfigured) {
                    self.refresh_settings();
                }
            }
        }
    }

    /// 兜底超时：仅当尝试编号仍是当前等待中的尝试时生效。
    pub fn expire_attempt(&mut self, attempt_id: u64) -> bool {
        let Some(current) = self.conversation.as_ref() else {
            return false;
        };
        let Some(turn) = current.turn.as_ref() else {
            return false;
        };
        if turn.state != TurnState::Pending || turn.attempt_id != attempt_id {
            return false;
        }
        self.fail_attempt(attempt_id, ErrorCode::Timeout);
        true
    }

    /// 旧界面保存入口：省略 rolePrompt，保留当前已保存角色。
    pub fn save_settings(
        &mut self,
        base_url: &str,
        model: &str,
        api_key: &str,
    ) -> SaveSettingsOutcome {
        self.save_settings_with_role(base_url, model, api_key, RolePromptUpdate::Omitted)
    }

    /// 保存设置并提交角色更新；`Omitted` 保留旧值，`Clear` 显式清空。Rust 先校验，
    /// Kotlin 权威；只读写设置文件，不碰对话、不发送。
    pub fn save_settings_with_role(
        &mut self,
        base_url: &str,
        model: &str,
        api_key: &str,
        role_prompt: RolePromptUpdate,
    ) -> SaveSettingsOutcome {
        if self.has_pending_turn() {
            return SaveSettingsOutcome::Busy;
        }
        let validated = match protocol::validate_settings(
            &self.settings_state,
            base_url,
            model,
            api_key,
            role_prompt,
        ) {
            Ok(validated) => validated,
            Err(SettingsError::Invalid) => return SaveSettingsOutcome::Invalid,
            Err(SettingsError::KeyRequired) => return SaveSettingsOutcome::KeyRequired,
            Err(SettingsError::RoleTooLong) => return SaveSettingsOutcome::RoleTooLong,
            Err(SettingsError::RoleInvalid) => return SaveSettingsOutcome::RoleInvalid,
        };
        let request_json = protocol::save_settings_request_json(&validated);
        match self.settings.save(&request_json) {
            Ok(summary) => {
                self.settings_state = summary.clone();
                SaveSettingsOutcome::Saved(summary)
            }
            Err(SaveSettingsError::Invalid) => SaveSettingsOutcome::Invalid,
            Err(SaveSettingsError::KeyRequired) => SaveSettingsOutcome::KeyRequired,
            Err(SaveSettingsError::RoleTooLong) => SaveSettingsOutcome::RoleTooLong,
            Err(SaveSettingsError::RoleInvalid) => SaveSettingsOutcome::RoleInvalid,
            Err(SaveSettingsError::Storage) => SaveSettingsOutcome::Storage,
        }
    }

    fn endpoint_from_settings(&self) -> Result<RequestConfig, SendRejection> {
        match &self.settings_state {
            SettingsState::Ok {
                base_url,
                model,
                has_key: true,
                ..
            } => {
                protocol::prepare_request_config(base_url, model).map_err(|_| SendRejection::Config)
            }
            _ => Err(SendRejection::NotConfigured),
        }
    }

    fn prepare_request_config(&mut self) -> Result<RequestConfig, SendRejection> {
        match self.endpoint_from_settings() {
            Ok(config) => Ok(config),
            Err(SendRejection::Config) => {
                self.refresh_settings();
                self.endpoint_from_settings()
            }
            Err(other) => Err(other),
        }
    }

    fn refresh_settings(&mut self) {
        self.settings_state = self.settings.summary();
    }

    fn has_pending_turn(&self) -> bool {
        self.conversation
            .as_ref()
            .and_then(|conversation| conversation.turn.as_ref())
            .is_some_and(|turn| turn.state == TurnState::Pending)
    }

    fn dispatch(&mut self, attempt_id: u64, config: &RequestConfig) {
        let body = match self
            .conversation
            .as_ref()
            .and_then(|conversation| conversation.context_for_current())
        {
            Some(context) => protocol::build_request_body(
                &config.model,
                &context,
                self.settings_state.role_prompt(),
            ),
            None => Err(ErrorCode::Internal),
        };
        let body = match body {
            Ok(body) => body,
            Err(code) => {
                self.fail_attempt(attempt_id, code);
                return;
            }
        };
        if self
            .transport
            .send(attempt_id, &config.endpoint_url, &body)
            .is_err()
        {
            self.fail_attempt(attempt_id, ErrorCode::Internal);
        }
    }

    fn fail_attempt(&mut self, attempt_id: u64, code: ErrorCode) {
        let Some(conversation) = self.conversation.as_mut() else {
            return;
        };
        if conversation.fail_turn(attempt_id, code).is_ok() {
            // 失败状态先尽力落盘；写不进去也按失败显示。
            let _ = self.store.save(conversation);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::conversation::Role;
    use serde_json::Value;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("mina-chat-ctrl-{}-{n}", std::process::id()));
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
        attempt_id: u64,
        endpoint_url: String,
        request_body: String,
    }

    struct SettingsFake {
        summary: SettingsState,
        summary_calls: usize,
        save_calls: usize,
        save_requests: Vec<String>,
        save_override: Option<Result<SettingsState, SaveSettingsError>>,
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
            fake.save_calls += 1;
            fake.save_requests.push(request_json.to_string());
            if let Some(response) = fake.save_override.clone() {
                return response;
            }
            let value: Value = serde_json::from_str(request_json).unwrap();
            let base_url = value["baseUrl"].as_str().unwrap().to_string();
            let model = value["model"].as_str().unwrap().to_string();
            let has_key = value.get("apiKey").is_some()
                || matches!(&fake.summary, SettingsState::Ok { has_key: true, .. });
            let role_prompt = match value.get("rolePrompt") {
                None => match &fake.summary {
                    SettingsState::Ok { role_prompt, .. } => role_prompt.clone(),
                    _ => String::new(),
                },
                Some(Value::Null) => String::new(),
                Some(Value::String(text)) => {
                    protocol::normalize_role_prompt(text).expect("Rust request carries valid role")
                }
                Some(other) => panic!("unexpected rolePrompt in request: {other}"),
            };
            let summary = SettingsState::Ok {
                base_url,
                model,
                has_key,
                role_prompt,
            };
            fake.summary = summary.clone();
            Ok(summary)
        }
    }

    struct TransportFake {
        sends: Vec<SendCall>,
        fail_jni: bool,
    }

    #[derive(Clone)]
    struct TransportHandle(Arc<Mutex<TransportFake>>);

    impl TransportGateway for TransportHandle {
        fn send(
            &mut self,
            attempt_id: u64,
            endpoint_url: &str,
            request_body: &str,
        ) -> Result<(), ()> {
            let mut fake = self.0.lock().unwrap();
            if fake.fail_jni {
                return Err(());
            }
            fake.sends.push(SendCall {
                attempt_id,
                endpoint_url: endpoint_url.to_string(),
                request_body: request_body.to_string(),
            });
            Ok(())
        }
    }

    fn ok_settings(base_url: &str, model: &str) -> SettingsState {
        ok_settings_with_role(base_url, model, "")
    }

    fn ok_settings_with_role(base_url: &str, model: &str, role_prompt: &str) -> SettingsState {
        SettingsState::Ok {
            base_url: base_url.to_string(),
            model: model.to_string(),
            has_key: true,
            role_prompt: role_prompt.to_string(),
        }
    }

    fn default_settings() -> SettingsState {
        ok_settings("https://api.deepseek.com", "deepseek-flash")
    }

    fn build_controller(
        store_dir: &Path,
        initial: SettingsState,
    ) -> (ChatController, SettingsHandle, TransportHandle) {
        let settings = SettingsHandle(Arc::new(Mutex::new(SettingsFake {
            summary: initial,
            summary_calls: 0,
            save_calls: 0,
            save_requests: Vec::new(),
            save_override: None,
        })));
        let transport = TransportHandle(Arc::new(Mutex::new(TransportFake {
            sends: Vec::new(),
            fail_jni: false,
        })));
        let controller = ChatController::new(
            Store::new(store_dir.to_path_buf()),
            Box::new(settings.clone()),
            Box::new(transport.clone()),
        );
        (controller, settings, transport)
    }

    struct Harness {
        _dir: TempDir,
        store_dir: PathBuf,
        controller: ChatController,
        settings: SettingsHandle,
        transport: TransportHandle,
    }

    impl Harness {
        fn new(initial: SettingsState) -> Self {
            let dir = TempDir::new();
            let store_dir = dir.0.join("chat");
            let (controller, settings, transport) = build_controller(&store_dir, initial);
            Self {
                _dir: dir,
                store_dir,
                controller,
                settings,
                transport,
            }
        }

        fn load(mut self) -> Self {
            self.controller.load();
            self
        }

        fn reopen(
            &self,
            initial: SettingsState,
        ) -> (ChatController, SettingsHandle, TransportHandle) {
            build_controller(&self.store_dir, initial)
        }

        fn sends(&self) -> Vec<SendCall> {
            self.transport.0.lock().unwrap().sends.clone()
        }

        fn last_send(&self) -> SendCall {
            self.sends().last().cloned().unwrap()
        }

        fn summary_calls(&self) -> usize {
            self.settings.0.lock().unwrap().summary_calls
        }

        fn save_calls(&self) -> usize {
            self.settings.0.lock().unwrap().save_calls
        }

        fn save_requests(&self) -> Vec<String> {
            self.settings.0.lock().unwrap().save_requests.clone()
        }

        fn set_summary(&self, state: SettingsState) {
            self.settings.0.lock().unwrap().summary = state;
        }

        fn set_save_override(&self, response: Option<Result<SettingsState, SaveSettingsError>>) {
            self.settings.0.lock().unwrap().save_override = response;
        }

        fn set_fail_jni(&self, fail: bool) {
            self.transport.0.lock().unwrap().fail_jni = fail;
        }

        fn on_disk(&self) -> Option<Conversation> {
            let bytes = fs::read(self.store_dir.join("conversation.v1.json")).ok()?;
            Some(serde_json::from_slice(&bytes).unwrap())
        }

        fn on_disk_bytes(&self) -> Option<Vec<u8>> {
            fs::read(self.store_dir.join("conversation.v1.json")).ok()
        }

        fn sabotage_writes(&self) {
            fs::create_dir_all(self.store_dir.join("conversation.v1.json.tmp")).unwrap();
        }

        fn repair_writes(&self) {
            let _ = fs::remove_dir_all(self.store_dir.join("conversation.v1.json.tmp"));
        }

        fn write_raw(&self, name: &str, bytes: &[u8]) {
            fs::create_dir_all(&self.store_dir).unwrap();
            fs::write(self.store_dir.join(name), bytes).unwrap();
        }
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

    #[test]
    fn load_projects_loading_unconfigured_empty_and_unreadable() {
        let mut harness = Harness::new(SettingsState::Missing);
        assert!(harness.controller.snapshot().loading);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Loading);
        let snapshot = harness.controller.load();
        assert!(!snapshot.loading);
        assert_eq!(snapshot.phase(), ChatPhase::Unconfigured);
        assert_eq!(harness.summary_calls(), 1);
        assert!(harness.sends().is_empty());
        assert!(snapshot.messages().is_empty());

        let harness = Harness::new(default_settings()).load();
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Empty);
        assert!(harness.sends().is_empty());

        let harness = Harness::new(SettingsState::Unreadable).load();
        assert_eq!(
            harness.controller.snapshot().phase(),
            ChatPhase::ConfigUnreadable
        );
    }

    #[test]
    fn send_saves_pending_before_transport_and_success_is_saved_first() {
        let mut harness = Harness::new(ok_settings("https://a.example/v1", "m1")).load();
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);

        let outcome = harness.controller.send_message("hello");
        assert_eq!(outcome, SendOutcome::Accepted { attempt_id: 1 });
        assert_eq!(harness.sends().len(), 1);
        let send = harness.last_send();
        assert_eq!(send.attempt_id, 1);
        assert_eq!(send.endpoint_url, "https://a.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m1");
        assert_eq!(value["stream"], false);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hello".to_string())]
        );

        // 先存后发：发送返回时文件已是等待状态。
        let disk = harness.on_disk().unwrap();
        let turn = disk.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Pending);
        assert_eq!(turn.attempt_id, 1);
        assert_eq!(disk.messages.len(), 1);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Waiting);
        assert_eq!(snapshot.pending_attempt(), Some(1));

        // 单请求闸门。
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Rejected(SendRejection::Busy)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::Busy)
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk().unwrap().messages.len(), 1);

        harness.controller.on_result(1, &success_result("world"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].role, Role::Assistant);
        assert_eq!(snapshot.messages()[1].text, "world");
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.turn, None);
        assert_eq!(disk.messages.len(), 2);
        assert_eq!(disk.last_attempt_id, 1);

        // 重复回调被丢弃。
        harness.controller.on_result(1, &success_result("again"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NothingToRetry)
        );
    }

    #[test]
    fn send_pre_save_failure_does_not_send_or_add_message() {
        let mut harness = Harness::new(default_settings()).load();
        harness.sabotage_writes();
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Rejected(SendRejection::NotSaved)
        );
        assert!(harness.sends().is_empty());
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);
        assert!(harness.controller.snapshot().messages().is_empty());
        assert!(harness.on_disk().is_none());

        harness.repair_writes();
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(harness.sends().len(), 1);
    }

    #[test]
    fn failure_then_retry_reuses_user_message_with_new_attempt() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_result(1, &error_result("auth"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failure_message(),
            Some("API Key 无效或没有访问权限")
        );
        assert_eq!(snapshot.messages().len(), 1);
        let disk = harness.on_disk().unwrap();
        let turn = disk.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Auth));
        assert_eq!(turn.attempt_id, 1);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.sends().len(), 2);
        let send = harness.last_send();
        assert_eq!(send.attempt_id, 2);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.last_attempt_id, 2);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);

        // 重试后旧尝试的迟到结果被丢弃。
        harness.controller.on_result(1, &success_result("stale"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);

        harness.controller.on_result(2, &success_result("fresh"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "fresh");
        assert_eq!(harness.on_disk().unwrap().last_attempt_id, 2);
    }

    #[test]
    fn failed_writeback_retry_requires_successful_pending_save() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.sabotage_writes();
        harness.controller.on_result(1, &error_result("server"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("模型服务暂时不可用"));
        // 失败状态写不进去，文件仍是 pending。
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 1);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NotSaved)
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().state,
            TurnState::Pending
        );

        harness.repair_writes();
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.sends().len(), 2);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn reply_save_failure_discards_reply_and_marks_storage() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.sabotage_writes();
        harness.controller.on_result(1, &success_result("reply"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("无法保存到本机"));
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(snapshot.messages()[0].role, Role::User);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.turn.as_ref().unwrap().state, TurnState::Pending);

        harness.repair_writes();
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        harness.controller.on_result(2, &success_result("reply-2"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "reply-2");
    }

    #[test]
    fn restart_pending_becomes_interrupted_without_auto_send() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        assert_eq!(harness.sends().len(), 1);

        let (mut restarted, _settings, transport) = harness.reopen(default_settings());
        let snapshot = restarted.load();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("上次发送未完成"));
        let turn = snapshot.failed_turn().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Interrupted));
        assert_eq!(turn.attempt_id, 1);
        assert_eq!(snapshot.messages().len(), 1);
        assert!(transport.0.lock().unwrap().sends.is_empty());

        let disk = harness.on_disk().unwrap();
        assert_eq!(
            disk.turn.as_ref().unwrap().error,
            Some(ErrorCode::Interrupted)
        );
        assert_eq!(disk.last_attempt_id, 1);

        assert_eq!(restarted.retry(), RetryOutcome::Accepted { attempt_id: 2 });
        assert_eq!(transport.0.lock().unwrap().sends.len(), 1);
        assert_eq!(transport.0.lock().unwrap().sends[0].attempt_id, 2);
    }

    #[test]
    fn last_attempt_id_continues_after_restart_for_new_message() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_result(1, &error_result("rejected"));

        let (mut restarted, _settings, transport) = harness.reopen(default_settings());
        restarted.load();
        assert_eq!(
            restarted.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let snapshot = restarted.snapshot();
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].text, "hi");
        assert_eq!(snapshot.messages()[1].text, "next");
        let send = transport.0.lock().unwrap().sends[0].clone();
        assert_eq!(send.attempt_id, 2);
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "next".to_string())]
        );
    }

    #[test]
    fn old_and_duplicate_callbacks_never_overwrite_new_attempts() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_result(1, &error_result("timeout"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness.controller.on_result(1, &success_result("late"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().messages().len(), 1);
        harness.controller.on_result(2, &success_result("fresh"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages()[1].text, "fresh");

        // 重复回调。
        harness
            .controller
            .on_result(2, &success_result("duplicate"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(harness.controller.snapshot().messages()[1].text, "fresh");

        // 兜底超时：只对当前等待尝试生效；旧尝试迟到结果仍被丢弃。
        harness.controller.send_message("third");
        assert_eq!(
            harness.controller.send_message("blocked"),
            SendOutcome::Rejected(SendRejection::Busy)
        );
        assert!(harness.controller.expire_attempt(3));
        assert!(!harness.controller.expire_attempt(3));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.controller.snapshot().failure_message(),
            Some("等待模型回复超时")
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 4 }
        );
        assert!(!harness.controller.expire_attempt(3));
        harness.controller.on_result(3, &success_result("late-3"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        harness.controller.on_result(4, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn new_message_after_failure_keeps_old_user_but_excludes_it_from_context() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("first");
        harness.controller.on_result(1, &error_result("rejected"));
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Waiting);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].text, "first");
        assert_eq!(snapshot.messages()[1].text, "second");
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![("user".to_string(), "second".to_string())]
        );
        // 旧失败尝试的迟到结果不能覆盖新消息的等待状态。
        harness.controller.on_result(1, &success_result("late-old"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);

        harness.controller.on_result(2, &success_result("answer"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 3);
        assert_eq!(snapshot.messages()[1].role, Role::User);
        assert_eq!(snapshot.messages()[2].role, Role::Assistant);

        assert_eq!(
            harness.controller.send_message("third"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        assert_eq!(
            body_messages(&harness.last_send().request_body),
            vec![
                ("user".to_string(), "second".to_string()),
                ("assistant".to_string(), "answer".to_string()),
                ("user".to_string(), "third".to_string()),
            ]
        );
        let disk = harness.on_disk().unwrap();
        disk.validate().unwrap();
    }

    #[test]
    fn config_changes_keep_history_and_do_not_send() {
        let mut harness = Harness::new(ok_settings("https://a.example/v1", "m1")).load();
        harness.controller.send_message("q1");
        harness.controller.on_result(1, &success_result("a1"));
        assert_eq!(harness.sends().len(), 1);
        let bytes_before_save = harness.on_disk_bytes().unwrap();

        let outcome = harness
            .controller
            .save_settings("https://b.example/v1", "m2", "new-key");
        assert_eq!(
            outcome,
            SaveSettingsOutcome::Saved(ok_settings("https://b.example/v1", "m2"))
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_save);
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["baseUrl"], "https://b.example/v1");
        assert_eq!(request["model"], "m2");
        assert_eq!(request["apiKey"], "new-key");
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);

        // 新配置发送：本机历史连续，新请求只带新模型与新地址。
        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://b.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m2");
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string()),
            ]
        );
        assert!(!send.request_body.contains("new-key"));
        harness.controller.on_result(2, &success_result("a2"));

        // 同源改路径与模型：留空密钥，请求里省略 apiKey。
        let outcome = harness
            .controller
            .save_settings("https://b.example/v2", "m3", "");
        assert!(matches!(outcome, SaveSettingsOutcome::Saved(_)));
        assert_eq!(harness.sends().len(), 2);
        let request: Value = serde_json::from_str(&harness.save_requests()[1]).unwrap();
        assert!(request.get("apiKey").is_none());
        assert_eq!(request["baseUrl"], "https://b.example/v2");
        assert_eq!(
            harness.controller.snapshot().settings,
            ok_settings("https://b.example/v2", "m3")
        );

        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://b.example/v2/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m3");
        assert_eq!(value["messages"].as_array().unwrap().len(), 5);
        harness.controller.on_result(3, &success_result("a3"));

        // 换源留空密钥：拒绝，不调用 Kotlin，不发送。
        let saves_before = harness.save_calls();
        assert_eq!(
            harness
                .controller
                .save_settings("https://c.example/v1", "m4", ""),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(harness.save_calls(), saves_before);
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(
            harness.controller.snapshot().settings,
            ok_settings("https://b.example/v2", "m3")
        );

        // 换源并填写新密钥：覆盖旧密钥，历史继续保留。
        assert!(matches!(
            harness
                .controller
                .save_settings("https://c.example/v1", "m4", "key-c"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.sends().len(), 3);
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["apiKey"], "key-c");
        assert_eq!(harness.controller.snapshot().messages().len(), 6);

        // 切回旧服务商并重填密钥：历史仍连续，旧密钥不参与新请求。
        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example/v1", "m1", "key-a2"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(
            harness.controller.send_message("q4"),
            SendOutcome::Accepted { attempt_id: 4 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://a.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m1");
        assert_eq!(
            body_messages(&send.request_body),
            vec![
                ("user".to_string(), "q1".to_string()),
                ("assistant".to_string(), "a1".to_string()),
                ("user".to_string(), "q2".to_string()),
                ("assistant".to_string(), "a2".to_string()),
                ("user".to_string(), "q3".to_string()),
                ("assistant".to_string(), "a3".to_string()),
                ("user".to_string(), "q4".to_string()),
            ]
        );
        assert!(!send.request_body.contains("key-a2"));
        assert!(!send.request_body.contains("key-c"));
        assert_eq!(harness.controller.snapshot().messages().len(), 7);
    }

    #[test]
    fn settings_save_works_when_conversation_is_unavailable_and_never_touches_it() {
        let mut harness = Harness::new(SettingsState::Missing);
        let high_version =
            br#"{"version":2,"last_attempt_id":5,"messages":[],"future":true}"#.to_vec();
        harness.write_raw("conversation.v1.json", &high_version);
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.phase(), ChatPhase::Unavailable);
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::Unavailable)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::Unavailable)
        );

        let outcome = harness
            .controller
            .save_settings("https://a.example", "m", "k");
        assert!(matches!(outcome, SaveSettingsOutcome::Saved(_)));
        assert_eq!(harness.sends().len(), 0);
        assert_eq!(
            fs::read(harness.store_dir.join("conversation.v1.json")).unwrap(),
            high_version
        );
        assert_eq!(
            harness.controller.snapshot().phase(),
            ChatPhase::Unavailable
        );
        assert!(harness.controller.snapshot().settings_enabled());
    }

    #[test]
    fn config_failure_rereads_settings_and_retry_uses_current_config() {
        let mut harness = Harness::new(ok_settings("https://a.example/v1", "m1")).load();
        harness.controller.send_message("hi");
        assert_eq!(harness.summary_calls(), 1);

        // 模拟 Kotlin 侧已保存配置变化。
        harness.set_summary(ok_settings("https://b.example/v1", "m2"));
        harness.controller.on_result(1, &error_result("config"));
        assert_eq!(harness.summary_calls(), 2);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failure_message(),
            Some("模型配置已变化，请重新设置")
        );
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().error,
            Some(ErrorCode::Config)
        );

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://b.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m2");
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );

        // 重试失败且配置随后缺失：历史保留，不能重试；重新配置后可用当前配置重试。
        harness.set_summary(SettingsState::Missing);
        harness.controller.on_result(2, &error_result("config"));
        assert_eq!(harness.summary_calls(), 3);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Unconfigured);
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NotConfigured)
        );
        assert_eq!(harness.sends().len(), 2);

        assert!(matches!(
            harness
                .controller
                .save_settings("https://c.example/v1", "m3", "k3"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://c.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m3");
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        harness.controller.on_result(3, &success_result("done"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[1].text, "done");
    }

    #[test]
    fn unreadable_config_keeps_history_and_reconfigured_retry_works() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.controller.on_result(1, &error_result("auth"));

        let (mut restarted, settings, transport) = harness.reopen(SettingsState::Unreadable);
        let snapshot = restarted.load();
        assert_eq!(snapshot.phase(), ChatPhase::ConfigUnreadable);
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            restarted.send_message("more"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert_eq!(
            restarted.retry(),
            RetryOutcome::Rejected(RetryRejection::NotConfigured)
        );
        assert!(transport.0.lock().unwrap().sends.is_empty());

        assert!(matches!(
            restarted.save_settings("https://new.example/v1", "m-new", "k-new"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(restarted.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(restarted.snapshot().messages().len(), 1);
        assert_eq!(restarted.retry(), RetryOutcome::Accepted { attempt_id: 2 });
        let send = transport.0.lock().unwrap().sends[0].clone();
        assert_eq!(send.endpoint_url, "https://new.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m-new");
        assert_eq!(
            body_messages(&send.request_body),
            vec![("user".to_string(), "hi".to_string())]
        );
        let settings_before = settings.0.lock().unwrap().save_calls;
        assert_eq!(settings_before, 1);
        restarted.on_result(2, &success_result("ok"));
        assert_eq!(restarted.snapshot().messages().len(), 2);
    }

    #[test]
    fn not_configured_result_refreshes_summary_and_keeps_history() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        harness.set_summary(SettingsState::Missing);
        harness
            .controller
            .on_result(1, &error_result("not_configured"));
        assert_eq!(harness.summary_calls(), 2);
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Unconfigured);
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().error,
            Some(ErrorCode::NotConfigured)
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Rejected(RetryRejection::NotConfigured)
        );
        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example", "m", "k"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
    }

    #[test]
    fn settings_validation_and_bridge_errors_are_mapped() {
        let mut harness = Harness::new(SettingsState::Missing).load();
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example", "m", ""),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(harness.save_calls(), 0);
        assert_eq!(
            harness
                .controller
                .save_settings("http://a.example", "m", "k"),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example", "  ", "k"),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(harness.save_calls(), 0);

        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example/v1/", " m ", " k "),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.save_calls(), 1);
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["baseUrl"], "https://a.example/v1");
        assert_eq!(request["model"], "m");
        assert_eq!(request["apiKey"], "k");
        assert_eq!(
            harness.controller.snapshot().settings,
            ok_settings("https://a.example/v1", "m")
        );

        // 同源路径变化保留旧密钥。
        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example/v2", "m", ""),
            SaveSettingsOutcome::Saved(_)
        ));
        let request: Value = serde_json::from_str(&harness.save_requests()[1]).unwrap();
        assert!(request.get("apiKey").is_none());
        assert_eq!(
            harness.controller.snapshot().settings,
            ok_settings("https://a.example/v2", "m")
        );

        // Kotlin 返回的错误映射到固定结果，且不改变摘要。
        let before = harness.controller.snapshot().settings;
        for (error, expected) in [
            (SaveSettingsError::Storage, SaveSettingsOutcome::Storage),
            (SaveSettingsError::Invalid, SaveSettingsOutcome::Invalid),
            (
                SaveSettingsError::KeyRequired,
                SaveSettingsOutcome::KeyRequired,
            ),
            (
                SaveSettingsError::RoleTooLong,
                SaveSettingsOutcome::RoleTooLong,
            ),
            (
                SaveSettingsError::RoleInvalid,
                SaveSettingsOutcome::RoleInvalid,
            ),
        ] {
            harness.set_save_override(Some(Err(error)));
            assert_eq!(
                harness
                    .controller
                    .save_settings("https://b.example", "m2", "k2"),
                expected
            );
            assert_eq!(harness.controller.snapshot().settings, before);
        }
        harness.set_save_override(None);
        assert!(matches!(
            harness
                .controller
                .save_settings("https://b.example", "m2", "k2"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert!(harness.sends().is_empty());
    }

    #[test]
    fn jni_transport_failure_marks_internal() {
        let mut harness = Harness::new(default_settings()).load();
        harness.set_fail_jni(true);
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("应用内部错误，请重试"));
        assert_eq!(
            harness.on_disk().unwrap().turn.as_ref().unwrap().error,
            Some(ErrorCode::Internal)
        );
        assert!(harness.sends().is_empty());

        harness.set_fail_jni(false);
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        assert_eq!(harness.sends().len(), 1);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn malformed_and_error_results_map_to_fixed_codes() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");

        harness.controller.on_result(1, "not json");
        assert_eq!(
            harness.controller.snapshot().failed_turn().unwrap().error,
            Some(ErrorCode::Internal)
        );

        let cases = [
            (
                serde_json::json!({"ok": true, "body": "not json"}).to_string(),
                ErrorCode::InvalidResponse,
            ),
            (
                serde_json::json!({"ok": true, "body": r#"{"choices":[{"message":{"content":"   "}}]}"#})
                    .to_string(),
                ErrorCode::InvalidResponse,
            ),
            (error_result("too_large"), ErrorCode::TooLarge),
            (error_result("weird"), ErrorCode::Internal),
            (error_result("rate_limited"), ErrorCode::RateLimited),
            (error_result("redirect"), ErrorCode::Redirect),
        ];
        let mut attempt = 1;
        for (result, expected) in cases {
            assert_eq!(
                harness.controller.retry(),
                RetryOutcome::Accepted {
                    attempt_id: attempt + 1
                }
            );
            attempt += 1;
            harness.controller.on_result(attempt, &result);
            assert_eq!(
                harness.controller.snapshot().failed_turn().unwrap().error,
                Some(expected),
                "{result}"
            );
        }
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted {
                attempt_id: attempt + 1
            }
        );
        harness
            .controller
            .on_result(attempt + 1, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn input_rejections_do_not_save_or_send() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(
            harness.controller.send_message(" \t\n "),
            SendOutcome::Rejected(SendRejection::Empty)
        );
        assert_eq!(
            harness.controller.send_message(&"a".repeat(2001)),
            SendOutcome::Rejected(SendRejection::TooLong)
        );
        assert!(harness.sends().is_empty());
        assert!(harness.on_disk().is_none());
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);

        assert_eq!(
            harness.controller.send_message("  keep  "),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(harness.on_disk().unwrap().messages[0].text, "  keep  ");
        assert_eq!(
            body_messages(&harness.last_send().request_body)[0].1,
            "  keep  "
        );
    }

    #[test]
    fn send_without_usable_config_is_rejected_before_saving() {
        let mut missing = Harness::new(SettingsState::Missing).load();
        assert_eq!(
            missing.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert!(missing.sends().is_empty());
        assert!(missing.on_disk().is_none());

        let mut unreadable = Harness::new(SettingsState::Unreadable).load();
        assert_eq!(
            unreadable.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );
        assert!(unreadable.sends().is_empty());

        let mut keyless = Harness::new(SettingsState::Ok {
            base_url: "https://a.example".to_string(),
            model: "m".to_string(),
            has_key: false,
            role_prompt: String::new(),
        })
        .load();
        assert_eq!(
            keyless.controller.snapshot().phase(),
            ChatPhase::Unconfigured
        );
        assert_eq!(
            keyless.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::NotConfigured)
        );

        // 摘要标为 ok 但基础地址不可用：按 config 拒绝，并重新读取摘要。
        let mut invalid = Harness::new(SettingsState::Ok {
            base_url: "http://bad.example".to_string(),
            model: "m".to_string(),
            has_key: true,
            role_prompt: String::new(),
        })
        .load();
        let calls = invalid.summary_calls();
        assert_eq!(
            invalid.controller.send_message("hi"),
            SendOutcome::Rejected(SendRejection::Config)
        );
        assert_eq!(invalid.summary_calls(), calls + 1);
        assert!(invalid.sends().is_empty());
        assert!(invalid.on_disk().is_none());
    }

    #[test]
    fn request_body_too_large_fails_after_saving_message() {
        // 用大量极短完整轮次撑大 JSON 开销：正文合计仍在上限内，但请求体超过 64 KiB。
        let mut conversation = Conversation::new();
        for _ in 0..2000 {
            conversation.begin_new_turn("a").unwrap();
            let attempt_id = conversation.last_attempt_id;
            conversation
                .complete_turn(attempt_id, "b".to_string())
                .unwrap();
        }
        conversation.validate().unwrap();
        let mut harness = Harness::new(default_settings());
        let (controller, settings, transport) =
            build_controller(&harness.store_dir, default_settings());
        harness.controller = controller;
        harness.settings = settings;
        harness.transport = transport;
        Store::new(harness.store_dir.clone())
            .save(&conversation)
            .unwrap();
        harness.controller.load();

        let outcome = harness.controller.send_message("now");
        assert_eq!(outcome, SendOutcome::Accepted { attempt_id: 2001 });
        assert!(harness.sends().is_empty());
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(snapshot.failure_message(), Some("请求或回复过大"));
        assert_eq!(snapshot.messages().len(), 4001);
        let disk = harness.on_disk().unwrap();
        let turn = disk.turn.as_ref().unwrap();
        assert_eq!(turn.error, Some(ErrorCode::TooLarge));
        assert_eq!(turn.attempt_id, 2001);
    }

    #[test]
    fn phase_projection_matches_design_states() {
        let mut harness = Harness::new(default_settings()).load();
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);
        assert!(harness.controller.snapshot().settings_enabled());
        harness.controller.send_message("hi");
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert!(!harness.controller.snapshot().settings_enabled());
        harness.controller.on_result(1, &error_result("network"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Failed);
        assert!(harness.controller.snapshot().settings_enabled());
        assert_eq!(
            harness.controller.snapshot().failure_message(),
            Some("网络不可用或无法安全连接模型服务")
        );
        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 2 }
        );
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
    }

    #[test]
    fn corrupted_conversation_is_reported_and_usable() {
        let mut harness = Harness::new(default_settings());
        harness.write_raw("conversation.v1.json", b"broken");
        let snapshot = harness.controller.load();
        assert_eq!(snapshot.phase(), ChatPhase::Empty);
        assert!(snapshot.corrupted());
        assert!(snapshot.messages().is_empty());
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        assert_eq!(harness.sends().len(), 1);
        assert!(harness.controller.snapshot().corrupted());
    }

    #[test]
    fn settings_save_is_rejected_while_request_pending() {
        let mut harness = Harness::new(default_settings()).load();
        harness.controller.send_message("hi");
        let sends_before = harness.sends().len();
        let saves_before = harness.save_calls();
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example", "m", "k"),
            SaveSettingsOutcome::Busy
        );
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                RolePromptUpdate::explicit("角色"),
            ),
            SaveSettingsOutcome::Busy
        );
        assert_eq!(harness.save_calls(), saves_before);
        assert_eq!(harness.controller.snapshot().settings, default_settings());
        assert_eq!(harness.sends().len(), sends_before);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Waiting);
        assert_eq!(harness.controller.snapshot().pending_attempt(), Some(1));
        harness.controller.on_result(1, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);

        // 请求结束后设置保存恢复可用。
        assert!(matches!(
            harness
                .controller
                .save_settings("https://a.example", "m", "k"),
            SaveSettingsOutcome::Saved(_)
        ));
        assert_eq!(harness.save_calls(), saves_before + 1);
    }

    #[test]
    fn role_prompt_system_message_on_send_and_empty_role_omits_system() {
        let role = "ROLE-UNIQUE-SECRET-11F3\n温和";
        let mut harness =
            Harness::new(ok_settings_with_role("https://a.example/v1", "m", role)).load();
        assert_eq!(harness.controller.snapshot().settings.role_prompt(), role);
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[0],
            serde_json::json!({"role": "system", "content": role})
        );
        assert_eq!(
            messages[1],
            serde_json::json!({"role": "user", "content": "hello"})
        );
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 3);
        assert_eq!(value["stream"], false);
        assert!(!object.contains_key("developer"));
        assert!(!object.contains_key("reasoning_effort"));
        assert!(messages.iter().all(|m| m["role"] != "developer"));
        assert_eq!(messages.iter().filter(|m| m["role"] == "system").count(), 1);

        harness.controller.on_result(1, &success_result("reply"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Ready);
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].role, Role::User);
        assert_eq!(snapshot.messages()[1].role, Role::Assistant);
        assert_eq!(snapshot.messages()[1].text, "reply");
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(role));
        assert!(!disk.contains("\"system\""));
        let conv = harness.on_disk().unwrap();
        assert_eq!(conv.messages.len(), 2);
        assert_eq!(conv.messages[0].role, Role::User);
        assert_eq!(conv.messages[1].role, Role::Assistant);

        for empty_role in ["", " \t\n\r ", "\u{3000}"] {
            let mut harness = Harness::new(ok_settings_with_role(
                "https://a.example/v1",
                "m",
                empty_role,
            ))
            .load();
            assert_eq!(
                harness.controller.send_message("hi"),
                SendOutcome::Accepted { attempt_id: 1 }
            );
            let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
            let messages = value["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 1, "{empty_role:?}");
            assert_eq!(
                messages[0],
                serde_json::json!({"role": "user", "content": "hi"})
            );
            assert_eq!(value.as_object().unwrap().len(), 3);
            assert_eq!(value["stream"], false);
        }
    }

    #[test]
    fn save_role_prompt_trims_preserves_clears_and_does_not_send() {
        let mut harness = Harness::new(default_settings()).load();
        let saved_role = "温和\n简洁";
        let saved = ok_settings_with_role("https://api.deepseek.com", "deepseek-flash", saved_role);
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "sk-role-1",
                RolePromptUpdate::explicit("  温和\n简洁  "),
            ),
            SaveSettingsOutcome::Saved(saved.clone())
        );
        assert_eq!(harness.save_calls(), 1);
        assert_eq!(harness.sends().len(), 0);
        let request: Value = serde_json::from_str(&harness.save_requests()[0]).unwrap();
        assert_eq!(request["rolePrompt"], saved_role);
        assert_eq!(request["apiKey"], "sk-role-1");
        assert_eq!(harness.controller.snapshot().settings, saved);
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Empty);
        assert!(harness.on_disk_bytes().is_none());

        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": saved_role})
        );
        harness.controller.on_result(1, &success_result("a1"));
        let bytes_after_q1 = harness.on_disk_bytes().unwrap();
        assert_eq!(harness.controller.snapshot().messages().len(), 2);

        // 旧保存入口/缺省 rolePrompt：保留已保存角色；不请求、不改历史。
        assert_eq!(
            harness
                .controller
                .save_settings("https://api.deepseek.com", "deepseek-flash", ""),
            SaveSettingsOutcome::Saved(saved.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("rolePrompt").is_none());
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_after_q1);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        assert_eq!(
            harness.controller.snapshot().settings.role_prompt(),
            saved_role
        );

        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": saved_role})
        );
        harness.controller.on_result(2, &success_result("a2"));

        // 保存失败保留旧设置与历史，不触发请求。
        let bytes_before_failure = harness.on_disk_bytes().unwrap();
        let role_before_failure = harness.controller.snapshot().settings.clone();
        harness.set_save_override(Some(Err(SaveSettingsError::Storage)));
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                RolePromptUpdate::explicit("新角色"),
            ),
            SaveSettingsOutcome::Storage
        );
        assert_eq!(harness.controller.snapshot().settings, role_before_failure);
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_failure);
        assert_eq!(harness.controller.snapshot().messages().len(), 4);
        harness.set_save_override(None);

        // 显式清空写空串（非 null）；摘要与后续请求回到无 system。
        let cleared = ok_settings("https://api.deepseek.com", "deepseek-flash");
        let bytes_before_clear = harness.on_disk_bytes().unwrap();
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                RolePromptUpdate::explicit(" \n\t "),
            ),
            SaveSettingsOutcome::Saved(cleared.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "");
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_clear);
        assert_eq!(harness.controller.snapshot().settings, cleared);
        assert_eq!(harness.controller.snapshot().settings.role_prompt(), "");
        assert_eq!(harness.controller.snapshot().messages().len(), 4);

        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 5);
        assert_eq!(
            messages.last().unwrap(),
            &serde_json::json!({"role": "user", "content": "q3"})
        );
        assert_eq!(
            messages[0],
            serde_json::json!({"role": "user", "content": "q1"})
        );
        assert!(messages.iter().all(|m| m["role"] != "system"));
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(saved_role));
        assert!(!disk.contains("新角色"));
    }

    #[test]
    fn role_validation_errors_follow_field_order_and_do_not_call_bridge() {
        let mut missing = Harness::new(SettingsState::Missing).load();
        let too_long = "a".repeat(protocol::MAX_ROLE_CHARS + 1);
        let invalid = "bad\0role";
        assert_eq!(
            missing.controller.save_settings_with_role(
                "http://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "",
                "k",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::Invalid
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "bad\nkey",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::Invalid
        );
        // API Key 缺失/换源规则先于角色校验。
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "",
                RolePromptUpdate::explicit(invalid),
            ),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::RoleTooLong
        );
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(invalid),
            ),
            SaveSettingsOutcome::RoleInvalid
        );
        assert_eq!(missing.save_calls(), 0);
        assert_eq!(missing.sends().len(), 0);
        assert_eq!(
            missing.controller.snapshot().settings,
            SettingsState::Missing
        );

        // 同源已有密钥时留空：密钥通过后角色错误照常返回，不调用桥。
        let old = ok_settings_with_role("https://a.example/v1", "m", "旧角色");
        let mut retained = Harness::new(old.clone()).load();
        assert_eq!(
            retained.controller.save_settings_with_role(
                "https://a.example/v2",
                "m",
                "",
                RolePromptUpdate::explicit(too_long.as_str()),
            ),
            SaveSettingsOutcome::RoleTooLong
        );
        assert_eq!(retained.save_calls(), 0);
        assert_eq!(retained.sends().len(), 0);
        assert_eq!(retained.controller.snapshot().settings, old);

        // 2000 字边界可保存；请求不被截断。
        let exact = "你".repeat(protocol::MAX_ROLE_CHARS);
        let target = ok_settings_with_role("https://a.example", "m", &exact);
        assert_eq!(
            missing.controller.save_settings_with_role(
                "https://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(exact.as_str()),
            ),
            SaveSettingsOutcome::Saved(target.clone())
        );
        assert_eq!(missing.save_calls(), 1);
        let request: Value =
            serde_json::from_str(&missing.save_requests().last().unwrap()).unwrap();
        assert_eq!(
            request["rolePrompt"].as_str().unwrap().chars().count(),
            protocol::MAX_ROLE_CHARS
        );
        assert_eq!(request["rolePrompt"], exact);
        assert_eq!(missing.controller.snapshot().settings, target);
        assert_eq!(
            missing
                .controller
                .snapshot()
                .settings
                .role_prompt()
                .chars()
                .count(),
            protocol::MAX_ROLE_CHARS
        );
        assert_eq!(missing.sends().len(), 0);
    }

    #[test]
    fn role_survives_source_and_model_switches_without_sending_or_losing_history() {
        let mut harness =
            Harness::new(ok_settings_with_role("https://a.example/v1", "m1", "角色A")).load();
        assert_eq!(
            harness.controller.send_message("q1"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness.controller.on_result(1, &success_result("a1"));
        assert_eq!(harness.sends().len(), 1);
        let messages_before = harness.controller.snapshot().messages().len();
        let bytes_before = harness.on_disk_bytes().unwrap();

        // 换模型（同源、留空密钥）：缺省保存不清角色，历史不变，不发送。
        let model_changed = ok_settings_with_role("https://a.example/v1", "m2", "角色A");
        assert_eq!(
            harness
                .controller
                .save_settings("https://a.example/v1", "m2", ""),
            SaveSettingsOutcome::Saved(model_changed.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("rolePrompt").is_none());
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.controller.snapshot().settings, model_changed);
        assert_eq!(
            harness.controller.snapshot().settings.role_prompt(),
            "角色A"
        );
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        assert_eq!(
            harness.controller.send_message("q2"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m2");
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness.controller.on_result(2, &success_result("a2"));
        assert_eq!(harness.sends().len(), 2);
        let messages_before = harness.controller.snapshot().messages().len();
        let bytes_before = harness.on_disk_bytes().unwrap();

        // 换源（需新密钥）：角色保留；换源留空密钥仍被拒绝。
        assert_eq!(
            harness
                .controller
                .save_settings("https://c.example/v1", "m3", ""),
            SaveSettingsOutcome::KeyRequired
        );
        assert_eq!(
            harness.controller.snapshot().settings.role_prompt(),
            "角色A"
        );
        assert_eq!(harness.sends().len(), 2);
        let source_changed = ok_settings_with_role("https://b.example/v1", "m3", "角色A");
        assert_eq!(
            harness
                .controller
                .save_settings("https://b.example/v1", "m3", "key-b"),
            SaveSettingsOutcome::Saved(source_changed.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert!(request.get("rolePrompt").is_none());
        assert_eq!(request["apiKey"], "key-b");
        assert_eq!(harness.controller.snapshot().settings, source_changed);
        assert_eq!(
            harness.controller.snapshot().settings.role_prompt(),
            "角色A"
        );
        assert_eq!(harness.sends().len(), 2);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        assert_eq!(
            harness.controller.send_message("q3"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        assert_eq!(send.endpoint_url, "https://b.example/v1/chat/completions");
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(value["model"], "m3");
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness.controller.on_result(3, &success_result("a3"));
        assert_eq!(harness.sends().len(), 3);
        let messages_before = harness.controller.snapshot().messages().len();
        let bytes_before = harness.on_disk_bytes().unwrap();

        // 显式更新角色（同源空密钥）：不发送、不改历史；后续请求使用新角色。
        let role_changed = ok_settings_with_role("https://b.example/v1", "m3", "角色B");
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://b.example/v1",
                "m3",
                "",
                RolePromptUpdate::explicit("  角色B  "),
            ),
            SaveSettingsOutcome::Saved(role_changed.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "角色B");
        assert!(request.get("apiKey").is_none());
        assert_eq!(harness.controller.snapshot().settings, role_changed);
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
        assert_eq!(
            harness.controller.snapshot().messages().len(),
            messages_before
        );

        assert_eq!(
            harness.controller.send_message("q4"),
            SendOutcome::Accepted { attempt_id: 4 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色B"})
        );
        harness.controller.on_result(4, &success_result("a4"));
        assert_eq!(harness.controller.snapshot().messages().len(), 8);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains("角色A"));
        assert!(!disk.contains("角色B"));
        assert!(!disk.contains("\"system\""));
        assert_eq!(harness.sends().len(), 4);
    }

    #[test]
    fn manual_retry_uses_current_role_and_reuses_user_message() {
        let mut harness =
            Harness::new(ok_settings_with_role("https://a.example/v1", "m", "角色A")).load();
        assert_eq!(
            harness.controller.send_message("hi"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色A"})
        );
        harness.controller.on_result(1, &error_result("rejected"));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.phase(), ChatPhase::Failed);
        assert_eq!(
            snapshot.failed_turn().unwrap().error,
            Some(ErrorCode::Rejected)
        );
        assert_eq!(snapshot.messages().len(), 1);
        assert_eq!(snapshot.settings.role_prompt(), "角色A");
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.save_calls(), 0);

        let bytes_before = harness.on_disk_bytes().unwrap();
        let role_b = ok_settings_with_role("https://a.example/v1", "m", "角色B");
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://a.example/v1",
                "m",
                "",
                RolePromptUpdate::explicit("  角色B  "),
            ),
            SaveSettingsOutcome::Saved(role_b.clone())
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "角色B");
        assert_eq!(harness.controller.snapshot().settings, role_b);
        assert_eq!(harness.sends().len(), 1);
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before);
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
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": "角色B"},
                {"role": "user", "content": "hi"}
            ])
        );
        assert_eq!(harness.sends().len(), 2);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 1);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 2);
        harness.controller.on_result(2, &success_result("ok"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 2);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains("角色A"));
        assert!(!disk.contains("角色B"));

        // 再次失败后显式清空角色；重试复用同一用户消息且不带 system。
        assert_eq!(
            harness.controller.send_message("second"),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": "角色B"})
        );
        harness.controller.on_result(3, &error_result("server"));
        let bytes_before_clear = harness.on_disk_bytes().unwrap();
        assert_eq!(
            harness.controller.save_settings_with_role(
                "https://a.example/v1",
                "m",
                "",
                RolePromptUpdate::explicit(""),
            ),
            SaveSettingsOutcome::Saved(ok_settings("https://a.example/v1", "m"))
        );
        let request: Value =
            serde_json::from_str(&harness.save_requests().last().unwrap()).unwrap();
        assert_eq!(request["rolePrompt"], "");
        assert_eq!(harness.on_disk_bytes().unwrap(), bytes_before_clear);
        assert_eq!(harness.sends().len(), 3);
        assert_eq!(harness.controller.snapshot().messages().len(), 3);

        assert_eq!(
            harness.controller.retry(),
            RetryOutcome::Accepted { attempt_id: 4 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": "second"}
            ])
        );
        assert_eq!(harness.sends().len(), 4);
        let disk = harness.on_disk().unwrap();
        assert_eq!(disk.messages.len(), 3);
        assert_eq!(disk.turn.as_ref().unwrap().attempt_id, 4);
        harness.controller.on_result(4, &success_result("done"));
        assert_eq!(harness.controller.snapshot().phase(), ChatPhase::Ready);
        assert_eq!(harness.controller.snapshot().messages().len(), 4);
    }

    #[test]
    fn role_is_not_stored_in_history_or_counted_against_context_budget() {
        let secret_role = "ROLE-UNIQUE-SECRET-11F3";
        let mut harness = Harness::new(ok_settings_with_role(
            "https://a.example/v1",
            "m",
            secret_role,
        ))
        .load();
        assert_eq!(
            harness.controller.send_message("hello"),
            SendOutcome::Accepted { attempt_id: 1 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({"role": "system", "content": secret_role})
        );
        harness.controller.on_result(1, &success_result("reply"));
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(secret_role));
        assert!(!disk.contains("\"system\""));
        let snapshot = harness.controller.snapshot();
        assert_eq!(snapshot.messages().len(), 2);
        assert_eq!(snapshot.messages()[0].role, Role::User);
        assert_eq!(snapshot.messages()[1].role, Role::Assistant);

        assert_eq!(
            harness.controller.send_message("next"),
            SendOutcome::Accepted { attempt_id: 2 }
        );
        let value: Value = serde_json::from_str(&harness.last_send().request_body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": secret_role},
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": "reply"},
                {"role": "user", "content": "next"}
            ])
        );
        assert_eq!(
            value["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "system")
                .count(),
            1
        );

        // 6000 字对话上下文 + 2000 字角色：角色不计入 6000 预算，请求仍完整。
        let mut conversation = Conversation::new();
        assert_eq!(conversation.begin_new_turn(&"a".repeat(1000)), Ok(1));
        conversation.complete_turn(1, "b".repeat(1000)).unwrap();
        assert_eq!(conversation.begin_new_turn(&"c".repeat(1500)), Ok(2));
        conversation.complete_turn(2, "d".repeat(1500)).unwrap();
        conversation.validate().unwrap();
        let role = "r".repeat(protocol::MAX_ROLE_CHARS);
        let settings = ok_settings_with_role("https://api.deepseek.com", "deepseek-flash", &role);
        let mut harness = Harness::new(settings.clone());
        let (controller, settings_handle, transport) =
            build_controller(&harness.store_dir, settings);
        harness.controller = controller;
        harness.settings = settings_handle;
        harness.transport = transport;
        Store::new(harness.store_dir.clone())
            .save(&conversation)
            .unwrap();
        harness.controller.load();

        let current = "e".repeat(1000);
        assert_eq!(
            harness.controller.send_message(&current),
            SendOutcome::Accepted { attempt_id: 3 }
        );
        let send = harness.last_send();
        let value: Value = serde_json::from_str(&send.request_body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 6);
        assert_eq!(
            messages[0],
            serde_json::json!({"role": "system", "content": role})
        );
        assert_eq!(
            messages[0]["content"].as_str().unwrap().chars().count(),
            protocol::MAX_ROLE_CHARS
        );
        let context_chars: usize = messages[1..]
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count())
            .sum();
        assert_eq!(context_chars, 6000);
        let context_lens: Vec<usize> = messages[1..]
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count())
            .collect();
        assert_eq!(context_lens, vec![1000, 1000, 1500, 1500, 1000]);
        assert_eq!(messages.iter().filter(|m| m["role"] == "system").count(), 1);
        assert!(send.request_body.len() < protocol::MAX_REQUEST_BODY_BYTES);
        let disk = String::from_utf8(harness.on_disk_bytes().unwrap()).unwrap();
        assert!(!disk.contains(&role));
    }
}
