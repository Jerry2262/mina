//! 配置校验、URL/源规范化、端点与请求构造、完整响应与 SSE 事件解析、完成分类和错误码。
//! 只做纯数据转换；不联网、不接触已保存密钥、不记录请求或响应正文。

use serde::{Deserialize, Serialize};
use url::Url;

use super::conversation::{ContextMessage, ErrorCode};

pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
pub const DEFAULT_MODEL: &str = "deepseek-flash";
pub const MAX_BASE_URL_CHARS: usize = 2048;
pub const MAX_MODEL_CHARS: usize = 200;
pub const MAX_API_KEY_CHARS: usize = 4096;
pub const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024;
pub const MAX_RESPONSE_BODY_BYTES: usize = 256 * 1024;
/// 流式最终助手内容上限（UTF-8 字节）；与完整响应体上限一致。
pub const MAX_STREAM_CONTENT_BYTES: usize = 256 * 1024;

/// 来自 Kotlin 桥的设置摘要；`Ok` 时不含密钥或可逆材料。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsState {
    Ok {
        base_url: String,
        model: String,
        has_key: bool,
        stream_enabled: bool,
    },
    Missing,
    Unreadable,
}

impl SettingsState {
    pub fn is_configured(&self) -> bool {
        matches!(self, SettingsState::Ok { has_key: true, .. })
    }

    /// 流式输出默认开启；旧配置或摘要缺少 `streamEnabled` 时按开启处理。
    pub fn stream_enabled(&self) -> bool {
        match self {
            SettingsState::Ok { stream_enabled, .. } => *stream_enabled,
            _ => true,
        }
    }
}

/// Rust 侧校验错误；Kotlin 的校验为权威。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsError {
    Invalid,
    KeyRequired,
}

/// `saveSettings` 响应中的错误码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveSettingsError {
    Invalid,
    KeyRequired,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedSettings {
    pub base_url: String,
    pub model: String,
    /// 空白输入转为 `None`，请求里省略 `apiKey` 以保留同源旧密钥。
    pub api_key: Option<String>,
    /// `None` 时请求里省略 `streamEnabled`，由 Kotlin 保留当前值或默认开启。
    pub stream_enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestConfig {
    pub base_url: String,
    pub model: String,
    pub endpoint_url: String,
}

/// 规范化基础地址：只接受 HTTPS；拒绝用户信息、查询串、片段、点段和
/// 以 `/chat/completions` 结尾的地址；去掉末尾斜杠；保留路径前缀。
pub fn normalize_base_url(input: &str) -> Result<String, SettingsError> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_BASE_URL_CHARS {
        return Err(SettingsError::Invalid);
    }
    if !trimmed.is_ascii()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.contains('\\')
    {
        return Err(SettingsError::Invalid);
    }
    if !trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        return Err(SettingsError::Invalid);
    }
    let url = Url::parse(trimmed).map_err(|_| SettingsError::Invalid)?;
    if url.scheme() != "https" || url.host().is_none() {
        return Err(SettingsError::Invalid);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(SettingsError::Invalid);
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(SettingsError::Invalid);
    }
    if url.port() == Some(0) {
        return Err(SettingsError::Invalid);
    }
    let authority = raw_authority(trimmed);
    if authority.is_empty() {
        return Err(SettingsError::Invalid);
    }
    // 任何 userinfo 分隔符都拒绝（包括空 userinfo 的 `https://@host`）。
    if authority.contains('@') {
        return Err(SettingsError::Invalid);
    }
    // 显式空端口（含 IPv6 后的冒号）在 Kotlin 侧会被拒绝。
    if authority.ends_with(':') {
        return Err(SettingsError::Invalid);
    }
    let raw_host = raw_host(authority);
    // 与 Kotlin 的保存校验保持一致：拒绝 IDN/punycode、空标签与尾点主机、
    // 以及会被 URL 解析器改写的非标准数字主机。
    if host_is_ambiguous(&url, raw_host) {
        return Err(SettingsError::Invalid);
    }
    let path = raw_path(trimmed);
    if path_has_dot_segment(path) || !path_chars_valid(path) {
        return Err(SettingsError::Invalid);
    }
    let path = url.path().trim_end_matches('/');
    if path.ends_with("/chat/completions") {
        return Err(SettingsError::Invalid);
    }
    let origin = url.origin().ascii_serialization();
    if path.is_empty() {
        Ok(origin)
    } else {
        Ok(format!("{origin}{path}"))
    }
}

/// 凭据源：scheme + 小写主机 + 有效端口（默认 443 省略）；路径与模型不参与。
pub fn origin_of(base_url: &str) -> Result<String, SettingsError> {
    let normalized = normalize_base_url(base_url)?;
    let url = Url::parse(&normalized).map_err(|_| SettingsError::Invalid)?;
    Ok(url.origin().ascii_serialization())
}

pub fn normalize_model(input: &str) -> Result<String, SettingsError> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_MODEL_CHARS
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(SettingsError::Invalid);
    }
    Ok(trimmed.to_string())
}

pub fn normalize_api_key(input: &str) -> Result<String, SettingsError> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_API_KEY_CHARS
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(SettingsError::Invalid);
    }
    Ok(trimmed.to_string())
}

/// 界面保存前的校验与换源密钥规则；最终由 Kotlin 校验。
pub fn validate_settings(
    current: &SettingsState,
    base_url: &str,
    model: &str,
    api_key: &str,
    stream_enabled: Option<bool>,
) -> Result<ValidatedSettings, SettingsError> {
    let base_url = normalize_base_url(base_url)?;
    let model = normalize_model(model)?;
    let trimmed_key = api_key.trim();
    let api_key = if trimmed_key.is_empty() {
        None
    } else {
        Some(normalize_api_key(trimmed_key)?)
    };
    if api_key.is_some() {
        return Ok(ValidatedSettings {
            base_url,
            model,
            api_key,
            stream_enabled,
        });
    }
    let retain_key = match current {
        SettingsState::Ok {
            base_url: saved_base,
            has_key: true,
            ..
        } => match (origin_of(saved_base), origin_of(&base_url)) {
            (Ok(saved_origin), Ok(new_origin)) => saved_origin == new_origin,
            _ => false,
        },
        _ => false,
    };
    if retain_key {
        Ok(ValidatedSettings {
            base_url,
            model,
            api_key: None,
            stream_enabled,
        })
    } else {
        Err(SettingsError::KeyRequired)
    }
}

pub fn save_settings_request_json(settings: &ValidatedSettings) -> String {
    #[derive(Serialize)]
    struct Request<'a> {
        #[serde(rename = "baseUrl")]
        base_url: &'a str,
        model: &'a str,
        #[serde(rename = "apiKey", skip_serializing_if = "Option::is_none")]
        api_key: Option<&'a str>,
        #[serde(rename = "streamEnabled", skip_serializing_if = "Option::is_none")]
        stream_enabled: Option<bool>,
    }
    serde_json::to_string(&Request {
        base_url: &settings.base_url,
        model: &settings.model,
        api_key: settings.api_key.as_deref(),
        stream_enabled: settings.stream_enabled,
    })
    .expect("settings request contains only strings")
}

/// 解析 `settingsSummary` 的 JSON；任何畸形或缺字段都按不可读处理。
pub fn parse_settings_summary(json: &str) -> SettingsState {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(value) => summary_from_value(value),
        Err(_) => SettingsState::Unreadable,
    }
}

/// 解析 `saveSettings` 的 JSON 响应；畸形响应按存储失败处理。
pub fn parse_save_settings_response(json: &str) -> Result<SettingsState, SaveSettingsError> {
    #[derive(Deserialize)]
    struct Raw {
        ok: bool,
        summary: Option<serde_json::Value>,
        error: Option<String>,
    }
    let raw: Raw = serde_json::from_str(json).map_err(|_| SaveSettingsError::Storage)?;
    if raw.ok {
        let summary = raw.summary.ok_or(SaveSettingsError::Storage)?;
        match summary_from_value(summary) {
            state @ SettingsState::Ok { .. } => Ok(state),
            _ => Err(SaveSettingsError::Storage),
        }
    } else {
        Err(match raw.error.as_deref() {
            Some("invalid") => SaveSettingsError::Invalid,
            Some("key_required") => SaveSettingsError::KeyRequired,
            _ => SaveSettingsError::Storage,
        })
    }
}

fn summary_from_value(value: serde_json::Value) -> SettingsState {
    #[derive(Deserialize)]
    struct Raw {
        state: String,
        #[serde(rename = "baseUrl")]
        base_url: Option<String>,
        model: Option<String>,
        #[serde(rename = "hasKey")]
        has_key: Option<bool>,
        #[serde(rename = "streamEnabled")]
        stream_enabled: Option<bool>,
    }
    let Ok(raw) = serde_json::from_value::<Raw>(value) else {
        return SettingsState::Unreadable;
    };
    match raw.state.as_str() {
        "ok" => match (raw.base_url, raw.model, raw.has_key) {
            (Some(base_url), Some(model), Some(has_key)) => SettingsState::Ok {
                base_url,
                model,
                has_key,
                stream_enabled: raw.stream_enabled.unwrap_or(true),
            },
            _ => SettingsState::Unreadable,
        },
        "missing" => SettingsState::Missing,
        _ => SettingsState::Unreadable,
    }
}

/// 构造当前已保存配置对应的端点与请求配置。
pub fn prepare_request_config(base_url: &str, model: &str) -> Result<RequestConfig, SettingsError> {
    let base_url = normalize_base_url(base_url)?;
    let model = normalize_model(model)?;
    let endpoint_url = format!("{base_url}/chat/completions");
    Ok(RequestConfig {
        base_url,
        model,
        endpoint_url,
    })
}

/// 构造最小 chat completions 请求体：只含 model、messages、stream。
/// 未启用的 #10 `reasoning_effort` 与 #11 角色字段不输出。
pub fn build_request_body(
    model: &str,
    context: &[ContextMessage],
    stream: bool,
) -> Result<String, ErrorCode> {
    #[derive(Serialize)]
    struct Body<'a> {
        model: &'a str,
        messages: Vec<BodyMessage<'a>>,
        stream: bool,
    }
    #[derive(Serialize)]
    struct BodyMessage<'a> {
        role: &'a str,
        content: &'a str,
    }
    let body = Body {
        model,
        messages: context
            .iter()
            .map(|message| BodyMessage {
                role: message.role.as_str(),
                content: &message.content,
            })
            .collect(),
        stream,
    };
    let json = serde_json::to_string(&body).map_err(|_| ErrorCode::Internal)?;
    if json.len() > MAX_REQUEST_BODY_BYTES {
        return Err(ErrorCode::TooLarge);
    }
    Ok(json)
}

/// Kotlin 终态回调：完整 JSON 响应体、SSE 正常结束或固定错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportTerminal {
    Body(String),
    StreamEnd,
    Error(ErrorCode),
}

/// 解析 Kotlin 终态回调 JSON；畸形信封按 internal 处理。
pub fn parse_transport_terminal(json: &str) -> Result<TransportTerminal, ErrorCode> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|_| ErrorCode::Internal)?;
    let object = value.as_object().ok_or(ErrorCode::Internal)?;
    match object.get("ok").and_then(serde_json::Value::as_bool) {
        Some(true) => match object.get("body") {
            None | Some(serde_json::Value::Null) => Ok(TransportTerminal::StreamEnd),
            Some(serde_json::Value::String(body)) => Ok(TransportTerminal::Body(body.clone())),
            Some(_) => Err(ErrorCode::Internal),
        },
        Some(false) => {
            let code = object
                .get("error")
                .and_then(serde_json::Value::as_str)
                .and_then(ErrorCode::from_wire)
                .unwrap_or(ErrorCode::Internal);
            Ok(TransportTerminal::Error(code))
        }
        None => Err(ErrorCode::Internal),
    }
}

/// 完成分类结果：成功内容，或失败码与可保留在内存中的未保存残文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub result: Result<String, ErrorCode>,
    pub partial: Option<String>,
}

impl Completion {
    fn failure(code: ErrorCode) -> Self {
        Self {
            result: Err(code),
            partial: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinishReason {
    Stop,
    Length,
    ContentFilter,
    ToolCalls,
    InsufficientResource,
    Aborted,
    Unknown,
}

#[derive(Debug)]
struct CompletionState {
    content: String,
    filtered: bool,
    finish: Option<FinishReason>,
    done: bool,
    error: Option<ErrorCode>,
}

impl CompletionState {
    fn new() -> Self {
        Self {
            content: String::new(),
            filtered: false,
            finish: None,
            done: false,
            error: None,
        }
    }

    fn record_error(&mut self, code: ErrorCode) {
        if self.error.is_none() {
            self.error = Some(code);
        }
    }

    fn append_stream_content(&mut self, text: &str) {
        if self.finish.is_some() {
            self.record_error(ErrorCode::InvalidResponse);
            return;
        }
        if self.error.is_some() {
            return;
        }
        if self.content.len() + text.len() > MAX_STREAM_CONTENT_BYTES {
            self.record_error(ErrorCode::TooLarge);
            return;
        }
        self.content.push_str(text);
    }

    fn apply_finish(&mut self, value: &serde_json::Value, duplicate_is_error: bool) {
        if self.finish.is_some() {
            if duplicate_is_error {
                self.record_error(ErrorCode::InvalidResponse);
            }
            return;
        }
        let finish = match value.as_str() {
            Some("stop") => FinishReason::Stop,
            Some("length") => FinishReason::Length,
            Some("content_filter") => {
                self.filtered = true;
                FinishReason::ContentFilter
            }
            Some("tool_calls") => FinishReason::ToolCalls,
            Some("insufficient_system_resource") => FinishReason::InsufficientResource,
            Some("aborted") => FinishReason::Aborted,
            _ => FinishReason::Unknown,
        };
        self.finish = Some(finish);
    }

    fn partial_text(&self) -> Option<String> {
        if self.filtered || self.content.trim().is_empty() {
            None
        } else {
            Some(self.content.clone())
        }
    }

    fn finalize(self) -> Completion {
        let has_text = !self.content.trim().is_empty();
        let partial = self.partial_text();
        if let Some(code) = self.error {
            return Completion {
                result: Err(code),
                partial,
            };
        }
        if self.filtered {
            return Completion {
                result: Err(ErrorCode::Filtered),
                partial: None,
            };
        }
        match self.finish {
            Some(FinishReason::Length) => Completion {
                result: Err(ErrorCode::Truncated),
                partial,
            },
            Some(FinishReason::Stop) => {
                if has_text {
                    Completion {
                        result: Ok(self.content),
                        partial: None,
                    }
                } else {
                    Completion::failure(ErrorCode::InvalidResponse)
                }
            }
            Some(FinishReason::ContentFilter) => Completion {
                result: Err(ErrorCode::Filtered),
                partial: None,
            },
            Some(FinishReason::ToolCalls) | Some(FinishReason::Unknown) => Completion {
                result: Err(ErrorCode::InvalidResponse),
                partial,
            },
            Some(FinishReason::InsufficientResource) | Some(FinishReason::Aborted) => Completion {
                result: Err(ErrorCode::Server),
                partial,
            },
            None if self.done => {
                if has_text {
                    Completion {
                        result: Ok(self.content),
                        partial: None,
                    }
                } else {
                    Completion::failure(ErrorCode::InvalidResponse)
                }
            }
            None => Completion {
                result: Err(ErrorCode::Network),
                partial,
            },
        }
    }
}

/// SSE 事件累积器：按到达顺序拼接 `choices[0].delta.content`，记录终止/过滤/错误。
/// `[DONE]` 与 `finish_reason` 都不能覆盖已记录的错误或过滤。
#[derive(Debug)]
pub struct StreamAccumulator {
    state: CompletionState,
    saw_data: bool,
}

impl StreamAccumulator {
    pub fn new() -> Self {
        Self {
            state: CompletionState::new(),
            saw_data: false,
        }
    }

    pub fn saw_data(&self) -> bool {
        self.saw_data
    }

    /// 当前可显示的未保存内容；过滤或空内容时为 `None`。
    pub fn partial(&self) -> Option<&str> {
        if self.state.filtered || self.state.content.trim().is_empty() {
            None
        } else {
            Some(self.state.content.as_str())
        }
    }

    pub fn error(&self) -> Option<ErrorCode> {
        self.state.error
    }

    pub fn filtered(&self) -> bool {
        self.state.filtered
    }

    /// 处理一个 SSE `data` 负载（Kotlin 已去掉 `data:` 前缀并合并多行）。
    pub fn on_data(&mut self, data: &str) {
        self.saw_data = true;
        if self.state.done {
            return;
        }
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed == "[DONE]" {
            self.state.done = true;
            return;
        }
        let value: serde_json::Value = match serde_json::from_str(data) {
            Ok(value) => value,
            Err(_) => {
                self.state.record_error(ErrorCode::InvalidResponse);
                return;
            }
        };
        let Some(object) = value.as_object() else {
            self.state.record_error(ErrorCode::InvalidResponse);
            return;
        };
        if object.get("error").is_some_and(|error| !error.is_null()) {
            self.state.record_error(ErrorCode::Server);
            return;
        }
        let Some(choices_value) = object.get("choices") else {
            return;
        };
        if choices_value.is_null() {
            return;
        }
        let Some(choices) = choices_value.as_array() else {
            self.state.record_error(ErrorCode::InvalidResponse);
            return;
        };
        let Some(choice_value) = choices.first() else {
            return;
        };
        let Some(choice) = choice_value.as_object() else {
            self.state.record_error(ErrorCode::InvalidResponse);
            return;
        };
        if let Some(delta_value) = choice.get("delta") {
            if !delta_value.is_null() {
                let Some(delta) = delta_value.as_object() else {
                    self.state.record_error(ErrorCode::InvalidResponse);
                    return;
                };
                if let Some(refusal_value) = delta.get("refusal") {
                    if !refusal_value.is_null() {
                        match refusal_value.as_str() {
                            Some("") => {}
                            Some(_) => self.state.filtered = true,
                            None => {
                                self.state.record_error(ErrorCode::InvalidResponse);
                                return;
                            }
                        }
                    }
                }
                if let Some(content_value) = delta.get("content") {
                    if !content_value.is_null() {
                        let Some(text) = content_value.as_str() else {
                            self.state.record_error(ErrorCode::InvalidResponse);
                            return;
                        };
                        if !text.is_empty() {
                            self.state.append_stream_content(text);
                        }
                    }
                }
            }
        }
        if let Some(finish_value) = choice.get("finish_reason") {
            if !finish_value.is_null() {
                self.state.apply_finish(finish_value, true);
            }
        }
    }

    pub fn finish(self) -> Completion {
        self.state.finalize()
    }
}

impl Default for StreamAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

/// 解析 HTTP 200 完整 JSON chat completion（stream:false 或 stream:true 的兼容路径）。
/// 与 SSE 共用完成/截断/过滤/错误分类；顶层 error 不展示任何响应内容。
pub fn parse_chat_completion(body: &str) -> Completion {
    if body.len() > MAX_RESPONSE_BODY_BYTES {
        return Completion::failure(ErrorCode::TooLarge);
    }
    let value: serde_json::Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => return Completion::failure(ErrorCode::InvalidResponse),
    };
    let Some(object) = value.as_object() else {
        return Completion::failure(ErrorCode::InvalidResponse);
    };
    let mut state = CompletionState::new();
    state.done = true;
    if object.get("error").is_some_and(|error| !error.is_null()) {
        // 顶层 error 优先，且不读取/保留任何 choices 内容作为残文。
        state.record_error(ErrorCode::Server);
        return state.finalize();
    }
    let Some(choices) = object.get("choices").and_then(serde_json::Value::as_array) else {
        return Completion::failure(ErrorCode::InvalidResponse);
    };
    let Some(choice) = choices.first().and_then(serde_json::Value::as_object) else {
        return Completion::failure(ErrorCode::InvalidResponse);
    };
    let Some(message) = choice.get("message").and_then(serde_json::Value::as_object) else {
        return Completion::failure(ErrorCode::InvalidResponse);
    };
    if let Some(refusal_value) = message.get("refusal") {
        if !refusal_value.is_null() {
            match refusal_value.as_str() {
                Some("") => {}
                Some(_) => state.filtered = true,
                None => state.record_error(ErrorCode::InvalidResponse),
            }
        }
    }
    if let Some(content_value) = message.get("content") {
        if !content_value.is_null() {
            match content_value.as_str() {
                Some(text) => {
                    if text.len() > MAX_STREAM_CONTENT_BYTES {
                        state.record_error(ErrorCode::TooLarge);
                    } else {
                        state.content.push_str(text);
                    }
                }
                None => state.record_error(ErrorCode::InvalidResponse),
            }
        }
    }
    if let Some(finish_value) = choice.get("finish_reason") {
        if !finish_value.is_null() {
            state.apply_finish(finish_value, false);
        }
    }
    state.finalize()
}

fn raw_authority(raw: &str) -> &str {
    let rest = &raw["https://".len()..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    &rest[..end]
}

fn raw_host(authority: &str) -> &str {
    if authority.starts_with('[') {
        match authority.find(']') {
            Some(end) => &authority[..=end],
            None => authority,
        }
    } else {
        authority.split(':').next().unwrap_or(authority)
    }
}

fn raw_path(raw: &str) -> &str {
    let rest = &raw["https://".len()..];
    let Some(start) = rest.find(['/', '?', '#']) else {
        return "";
    };
    if rest.as_bytes()[start] != b'/' {
        return "";
    }
    let after = &rest[start..];
    let end = after.find(['?', '#']).unwrap_or(after.len());
    &after[..end]
}

fn host_is_ambiguous(url: &Url, raw_host: &str) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => raw_host != address.to_string(),
        Some(url::Host::Ipv6(_)) => false,
        Some(url::Host::Domain(domain)) => {
            let domain = domain.to_ascii_lowercase();
            if domain.is_empty() {
                return true;
            }
            let mut last_label = "";
            for label in domain.split('.') {
                if label.is_empty()
                    || label.starts_with("xn--")
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
                {
                    return true;
                }
                last_label = label;
            }
            // 以纯数字标签结尾的主机在 Kotlin 侧按非标准数字主机拒绝。
            !last_label.is_empty() && last_label.bytes().all(|byte| byte.is_ascii_digit())
        }
        None => true,
    }
}

fn path_has_dot_segment(path: &str) -> bool {
    path.split('/').any(is_dot_segment)
}

/// 路径只允许 RFC 3986 pchar、`/` 与合法的百分号编码。
fn path_chars_valid(path: &str) -> bool {
    let bytes = path.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' {
            if index + 2 >= bytes.len()
                || !bytes[index + 1].is_ascii_hexdigit()
                || !bytes[index + 2].is_ascii_hexdigit()
            {
                return false;
            }
            index += 3;
            continue;
        }
        let allowed = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'/'
            );
        if !allowed {
            return false;
        }
        index += 1;
    }
    true
}

fn is_dot_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1] == b'2'
            && (bytes[index + 2] == b'e' || bytes[index + 2] == b'E')
        {
            decoded.push(b'.');
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    decoded == b"." || decoded == b".."
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::conversation::Role;

    #[test]
    fn base_url_normalization_vectors() {
        let accepted = [
            ("https://api.deepseek.com", "https://api.deepseek.com"),
            ("https://api.deepseek.com/", "https://api.deepseek.com"),
            ("  https://api.deepseek.com  ", "https://api.deepseek.com"),
            (
                "https://API.DeepSeek.com:443/v1/",
                "https://api.deepseek.com/v1",
            ),
            ("HTTPS://Example.com/V1", "https://example.com/V1"),
            ("https://example.com:8443/v1", "https://example.com:8443/v1"),
            ("https://[::1]:8443/v1/", "https://[::1]:8443/v1"),
            (
                "https://example.com/openai/v1",
                "https://example.com/openai/v1",
            ),
            ("https://example.com/v1///", "https://example.com/v1"),
            ("https://example.com:443", "https://example.com"),
        ];
        for (input, expected) in accepted {
            assert_eq!(
                normalize_base_url(input),
                Ok(expected.to_string()),
                "input: {input}"
            );
        }
    }

    #[test]
    fn base_url_rejects_invalid_and_ambiguous_forms() {
        let long_ok = format!(
            "https://example.com/{}",
            "a".repeat(MAX_BASE_URL_CHARS - "https://example.com/".len())
        );
        assert_eq!(long_ok.chars().count(), MAX_BASE_URL_CHARS);
        assert!(normalize_base_url(&long_ok).is_ok());
        let long_over = format!("{long_ok}a");
        assert!(normalize_base_url(&long_over).is_err());

        let rejected = [
            "",
            "   ",
            "example.com",
            "http://example.com",
            "ftp://example.com",
            "https://",
            "https:///v1",
            "https://user:pass@example.com",
            "https://user@example.com",
            "https://@example.com",
            "https://:@example.com",
            "https://example.com/?q=1",
            "https://example.com?",
            "https://example.com/#frag",
            "https://example.com#",
            "https://example.com/a/../b",
            "https://example.com/./a",
            "https://example.com/..",
            "https://example.com/%2e%2e/a",
            "https://example.com/a/%2E./b",
            "https://example.com/v1/chat/completions",
            "https://example.com/chat/completions/",
            "https://example.com/v1/chat/completions?x=1",
            "https://example.com/a[b]",
            "https://example.com/a|b",
            "https://example.com/a^b",
            "https://example.com/{x}",
            "https://example.com/\"x\"",
            "https://example.com/<x>",
            "https://example.com/你好",
            "https://example.com/a%zz",
            "https://example.com/a%2",
            "https://example.com/a b",
            "https://example.com/a\nb",
            "https://example.com\\@evil.com",
            "https://example.com%2f@evil.com",
            "https://evil.com@example.com",
        ];
        for input in rejected {
            assert!(
                normalize_base_url(input).is_err(),
                "should reject: {input:?}"
            );
        }
    }

    #[test]
    fn idn_punycode_and_host_shape_rules_match_kotlin() {
        for input in [
            "https://例子.测试/v1",
            "https://xn--fsqu00a.xn--0zwm56d/v1",
            "https://example.com./v1",
            "https://example.com../v1",
            "https://.example.com/v1",
            "https://example..com/v1",
            "https://127.1/v1",
            "https://0x7f.0.0.1/v1",
            "https://example.123/v1",
            "https://127.0.0.1.0/v1",
            "https://example.com:/v1",
            "https://example.com:0/v1",
            "https://api_example.com/v1",
            "https://api-.example.com/v1",
            "https://-api.example.com/v1",
            "https://api~example.com/v1",
        ] {
            assert!(normalize_base_url(input).is_err(), "should reject: {input}");
        }
        // 普通 ASCII 主机、标准 IPv4、IPv6、百分号编码路径不受影响。
        assert!(normalize_base_url("https://example.com/v1").is_ok());
        assert!(normalize_base_url("https://127.0.0.1/v1").is_ok());
        assert!(normalize_base_url("https://example.com:65535/v1").is_ok());
        assert_eq!(
            normalize_base_url("https://example.com/v1/%E4%BD%A0%E5%A5%BD"),
            Ok("https://example.com/v1/%E4%BD%A0%E5%A5%BD".to_string())
        );
        assert_eq!(
            normalize_base_url("https://example.com/v1/a%2fb"),
            Ok("https://example.com/v1/a%2fb".to_string())
        );
        assert!(normalize_base_url("https://example.com/a-b_c.d~e!$&'()*+,;=:@/f").is_ok());
        assert!(normalize_base_url("https://192.0.2.1:8443/v1").is_ok());
        assert!(normalize_base_url("https://[::1]:8443/v1").is_ok());
    }

    #[test]
    fn origins_ignore_path_model_and_default_port_but_keep_effective_port() {
        assert_eq!(
            origin_of("https://EXAMPLE.com:443/v1").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            origin_of("https://example.com/other/path").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            origin_of("https://example.com:8443/v1").unwrap(),
            "https://example.com:8443"
        );
        assert_ne!(
            origin_of("https://example.com/v1").unwrap(),
            origin_of("https://example.com:8443/v1").unwrap()
        );
        assert_eq!(
            origin_of("https://[::1]:8443/v1").unwrap(),
            "https://[::1]:8443"
        );
        assert_eq!(origin_of("https://[::1]/v1").unwrap(), "https://[::1]");
        // 默认地址的源与显式 443 相同。
        assert_eq!(
            origin_of(DEFAULT_BASE_URL).unwrap(),
            origin_of("https://api.deepseek.com:443/other").unwrap()
        );
    }

    #[test]
    fn endpoint_construction_appends_chat_completions() {
        let config = prepare_request_config("https://example.com/v1/", "deepseek-flash").unwrap();
        assert_eq!(config.base_url, "https://example.com/v1");
        assert_eq!(
            config.endpoint_url,
            "https://example.com/v1/chat/completions"
        );
        assert_eq!(config.model, "deepseek-flash");

        let config = prepare_request_config("https://example.com", "m").unwrap();
        assert_eq!(config.endpoint_url, "https://example.com/chat/completions");
    }

    #[test]
    fn model_and_key_validation() {
        assert_eq!(
            normalize_model("  org/model-1.5:latest  "),
            Ok("org/model-1.5:latest".to_string())
        );
        assert!(normalize_model("").is_err());
        assert!(normalize_model("   ").is_err());
        assert!(normalize_model("a\nb").is_err());
        assert!(normalize_model("a\u{7f}b").is_err());
        assert!(normalize_model(&"m".repeat(MAX_MODEL_CHARS)).is_ok());
        assert!(normalize_model(&"m".repeat(MAX_MODEL_CHARS + 1)).is_err());

        assert_eq!(normalize_api_key("  sk-abc  "), Ok("sk-abc".to_string()));
        assert!(normalize_api_key("").is_err());
        assert!(normalize_api_key("  \t ").is_err());
        assert!(normalize_api_key("sk-a\nb").is_err());
        assert!(normalize_api_key("sk-a\rb").is_err());
        assert!(normalize_api_key(&"k".repeat(MAX_API_KEY_CHARS)).is_ok());
        assert!(normalize_api_key(&"k".repeat(MAX_API_KEY_CHARS + 1)).is_err());
    }

    #[test]
    fn settings_validation_enforces_key_rules() {
        let ok_saved = SettingsState::Ok {
            base_url: "https://a.example/v1".to_string(),
            model: "m1".to_string(),
            has_key: true,
            stream_enabled: true,
        };

        // 首次/缺失/不可读：密钥必填。
        for state in [SettingsState::Missing, SettingsState::Unreadable] {
            assert_eq!(
                validate_settings(&state, "https://a.example", "m", "  ", None),
                Err(SettingsError::KeyRequired)
            );
            let validated =
                validate_settings(&state, "https://a.example", " m ", " sk ", None).unwrap();
            assert_eq!(validated.base_url, "https://a.example");
            assert_eq!(validated.model, "m");
            assert_eq!(validated.api_key.as_deref(), Some("sk"));
        }

        // 同源只改路径/模型可留空密钥；换源留空必须拒绝。
        let same =
            validate_settings(&ok_saved, "https://A.example:443/v2/", "m2", "", None).unwrap();
        assert_eq!(same.base_url, "https://a.example/v2");
        assert_eq!(same.api_key, None);
        assert_eq!(
            validate_settings(&ok_saved, "https://a.example:8443/v1", "m2", "", None),
            Err(SettingsError::KeyRequired)
        );
        assert_eq!(
            validate_settings(&ok_saved, "https://b.example/v1", "m2", "  ", None),
            Err(SettingsError::KeyRequired)
        );

        // 换源或同源填写新密钥都允许并覆盖。
        let replaced =
            validate_settings(&ok_saved, "https://b.example/v1", "m2", " new ", None).unwrap();
        assert_eq!(replaced.api_key.as_deref(), Some("new"));
        let replaced_same =
            validate_settings(&ok_saved, "https://a.example/v2", "m2", "new", Some(false)).unwrap();
        assert_eq!(replaced_same.api_key.as_deref(), Some("new"));
        assert_eq!(replaced_same.stream_enabled, Some(false));
        assert_eq!(same.stream_enabled, None);

        // 已保存但无密钥时留空仍需新密钥。
        let keyless = SettingsState::Ok {
            base_url: "https://a.example/v1".to_string(),
            model: "m1".to_string(),
            has_key: false,
            stream_enabled: true,
        };
        assert_eq!(
            validate_settings(&keyless, "https://a.example/v2", "m2", "", None),
            Err(SettingsError::KeyRequired)
        );

        // 非法字段一律 invalid。
        assert_eq!(
            validate_settings(&ok_saved, "http://a.example", "m2", "k", None),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(&ok_saved, "https://a.example", "", "k", None),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(&ok_saved, "https://a.example", "m2", "k\nk", None),
            Err(SettingsError::Invalid)
        );
    }

    #[test]
    fn settings_request_json_omits_or_includes_key() {
        let without_key = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: None,
            stream_enabled: None,
        };
        assert_eq!(
            save_settings_request_json(&without_key),
            r#"{"baseUrl":"https://a.example/v1","model":"m"}"#
        );
        let with_key = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: Some("sk-1".to_string()),
            stream_enabled: None,
        };
        assert_eq!(
            save_settings_request_json(&with_key),
            r#"{"baseUrl":"https://a.example/v1","model":"m","apiKey":"sk-1"}"#
        );
        let with_stream = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: Some("sk-1".to_string()),
            stream_enabled: Some(false),
        };
        assert_eq!(
            save_settings_request_json(&with_stream),
            r#"{"baseUrl":"https://a.example/v1","model":"m","apiKey":"sk-1","streamEnabled":false}"#
        );
        let stream_only = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: None,
            stream_enabled: Some(true),
        };
        assert_eq!(
            save_settings_request_json(&stream_only),
            r#"{"baseUrl":"https://a.example/v1","model":"m","streamEnabled":true}"#
        );
    }

    #[test]
    fn summary_parsing_is_strict_about_state_and_fields() {
        assert_eq!(
            parse_settings_summary(
                r#"{"state":"ok","baseUrl":"https://a.example","model":"m","hasKey":true}"#
            ),
            SettingsState::Ok {
                base_url: "https://a.example".to_string(),
                model: "m".to_string(),
                has_key: true,
                stream_enabled: true,
            }
        );
        assert_eq!(
            parse_settings_summary(
                r#"{"state":"ok","baseUrl":"https://a.example","model":"m","hasKey":true,"streamEnabled":false}"#
            ),
            SettingsState::Ok {
                base_url: "https://a.example".to_string(),
                model: "m".to_string(),
                has_key: true,
                stream_enabled: false,
            }
        );
        assert_eq!(SettingsState::Missing.stream_enabled(), true);
        assert_eq!(SettingsState::Unreadable.stream_enabled(), true);
        assert_eq!(
            parse_settings_summary(r#"{"state":"missing"}"#),
            SettingsState::Missing
        );
        assert_eq!(
            parse_settings_summary(r#"{"state":"unreadable"}"#),
            SettingsState::Unreadable
        );
        for bad in [
            "",
            "not json",
            r#"{"state":"ok"}"#,
            r#"{"state":"ok","baseUrl":"https://a.example","model":"m"}"#,
            r#"{"state":"ok","baseUrl":1,"model":"m","hasKey":true}"#,
            r#"{"state":"ok","baseUrl":"https://a.example","model":"m","hasKey":true,"streamEnabled":"yes"}"#,
            r#"{"state":"ok","baseUrl":"https://a.example","model":"m","hasKey":true,"streamEnabled":1}"#,
            r#"{"state":"weird"}"#,
            "[]",
        ] {
            assert_eq!(
                parse_settings_summary(bad),
                SettingsState::Unreadable,
                "{bad}"
            );
        }
    }

    #[test]
    fn save_settings_response_parsing() {
        let ok = parse_save_settings_response(
            r#"{"ok":true,"summary":{"state":"ok","baseUrl":"https://a.example","model":"m","hasKey":true}}"#,
        )
        .unwrap();
        assert_eq!(
            ok,
            SettingsState::Ok {
                base_url: "https://a.example".to_string(),
                model: "m".to_string(),
                has_key: true,
                stream_enabled: true,
            }
        );
        assert_eq!(
            parse_save_settings_response(
                r#"{"ok":true,"summary":{"state":"ok","baseUrl":"https://a.example","model":"m","hasKey":true,"streamEnabled":false}}"#
            )
            .unwrap(),
            SettingsState::Ok {
                base_url: "https://a.example".to_string(),
                model: "m".to_string(),
                has_key: true,
                stream_enabled: false,
            }
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"invalid"}"#),
            Err(SaveSettingsError::Invalid)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"key_required"}"#),
            Err(SaveSettingsError::KeyRequired)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"storage"}"#),
            Err(SaveSettingsError::Storage)
        );
        for bad in [
            "",
            "not json",
            r#"{"ok":false,"error":"other"}"#,
            r#"{"ok":false}"#,
            r#"{"ok":true}"#,
            r#"{"ok":true,"summary":{"state":"missing"}}"#,
            r#"{"ok":true,"summary":"nope"}"#,
        ] {
            assert_eq!(
                parse_save_settings_response(bad),
                Err(SaveSettingsError::Storage),
                "{bad}"
            );
        }
    }

    #[test]
    fn request_body_has_only_model_messages_and_stream() {
        let context = vec![
            ContextMessage {
                role: Role::User,
                content: "hi".to_string(),
            },
            ContextMessage {
                role: Role::Assistant,
                content: "yo".to_string(),
            },
            ContextMessage {
                role: Role::User,
                content: "again".to_string(),
            },
        ];
        let body = build_request_body("m", &context, false).unwrap();
        assert_eq!(
            body,
            r#"{"model":"m","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"},{"role":"user","content":"again"}],"stream":false}"#
        );
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 3);
        assert!(object.contains_key("model"));
        assert!(object.contains_key("messages"));
        assert_eq!(object.get("stream"), Some(&serde_json::Value::Bool(false)));
        assert!(!object.contains_key("system"));
        for message in object.get("messages").unwrap().as_array().unwrap() {
            assert_eq!(message.as_object().unwrap().len(), 2);
        }
        let streaming = build_request_body("m", &context, true).unwrap();
        assert_eq!(
            streaming,
            r#"{"model":"m","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"},{"role":"user","content":"again"}],"stream":true}"#
        );
        let value: serde_json::Value = serde_json::from_str(&streaming).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 3);
        assert_eq!(object.get("stream"), Some(&serde_json::Value::Bool(true)));
        assert!(!object.contains_key("reasoning_effort"));
        assert!(!object.contains_key("system"));
    }

    #[test]
    fn request_body_escapes_content_and_enforces_size_limit() {
        let tricky = "quote \" backslash \\ newline \n unicode 你好 😀".to_string();
        let body = build_request_body(
            "m",
            &[ContextMessage {
                role: Role::User,
                content: tricky.clone(),
            }],
            true,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["messages"][0]["content"].as_str().unwrap(),
            tricky.as_str()
        );

        let fits = "x".repeat(65_000);
        assert!(build_request_body(
            "m",
            &[ContextMessage {
                role: Role::User,
                content: fits
            }],
            false
        )
        .is_ok());
        let too_big = "x".repeat(66_000);
        assert_eq!(
            build_request_body(
                "m",
                &[ContextMessage {
                    role: Role::User,
                    content: too_big
                }],
                false
            ),
            Err(ErrorCode::TooLarge)
        );
    }

    fn json_response(content: &str, finish: Option<&str>) -> String {
        let finish = finish
            .map(|value| format!(r#","finish_reason":"{value}""#))
            .unwrap_or_default();
        format!(
            r#"{{"choices":[{{"message":{{"role":"assistant","content":"{content}"}}{finish}}}]}}"#
        )
    }

    fn sse(events: &[&str]) -> Completion {
        let mut accumulator = StreamAccumulator::new();
        for event in events {
            accumulator.on_data(event);
        }
        accumulator.finish()
    }

    fn failure(result: Result<String, ErrorCode>, partial: Option<&str>) -> Completion {
        Completion {
            result,
            partial: partial.map(str::to_string),
        }
    }

    #[test]
    fn complete_json_uses_the_same_completion_classification() {
        let ok = parse_chat_completion(
            r#"{"id":"x","choices":[{"message":{"role":"assistant","content":"  hello  "},"finish_reason":"stop"},{"message":{"content":"second"}}],"usage":{}}"#,
        );
        assert_eq!(
            ok,
            Completion {
                result: Ok("  hello  ".to_string()),
                partial: None,
            }
        );
        assert_eq!(
            parse_chat_completion(&json_response("plain", None)),
            Completion {
                result: Ok("plain".to_string()),
                partial: None,
            }
        );
        assert_eq!(
            parse_chat_completion(&json_response("plain", Some("stop"))),
            Completion {
                result: Ok("plain".to_string()),
                partial: None,
            }
        );
        assert_eq!(
            parse_chat_completion(
                r#"{"choices":[{"message":{"content":"plain"},"finish_reason":null}]}"#
            ),
            Completion {
                result: Ok("plain".to_string()),
                partial: None,
            }
        );
        assert_eq!(
            parse_chat_completion(
                r#"{"choices":[{"message":{"content":"plain","refusal":""},"finish_reason":"stop"}]}"#
            ),
            Completion {
                result: Ok("plain".to_string()),
                partial: None,
            }
        );
        assert_eq!(
            parse_chat_completion(
                r#"{"choices":[{"message":{"content":"visible","reasoning_content":"secret"},"finish_reason":"stop"}]}"#
            ),
            Completion {
                result: Ok("visible".to_string()),
                partial: None,
            }
        );
        // 官方 schema 中 content 可为 null；空内容按 invalid_response，不展示 reasoning。
        assert_eq!(
            parse_chat_completion(
                r#"{"choices":[{"message":{"content":null,"reasoning_content":"secret"},"finish_reason":"stop"}]}"#
            ),
            failure(Err(ErrorCode::InvalidResponse), None)
        );
    }

    #[test]
    fn complete_json_classifies_truncation_filtering_and_failures() {
        assert_eq!(
            parse_chat_completion(&json_response("partial", Some("length"))),
            failure(Err(ErrorCode::Truncated), Some("partial"))
        );
        assert_eq!(
            parse_chat_completion(&json_response("hidden", Some("content_filter"))),
            failure(Err(ErrorCode::Filtered), None)
        );
        assert_eq!(
            parse_chat_completion(
                r#"{"choices":[{"message":{"content":"hidden","refusal":"nope"},"finish_reason":"stop"}]}"#
            ),
            failure(Err(ErrorCode::Filtered), None)
        );
        assert_eq!(
            parse_chat_completion(&json_response("partial", Some("tool_calls"))),
            failure(Err(ErrorCode::InvalidResponse), Some("partial"))
        );
        assert_eq!(
            parse_chat_completion(&json_response("partial", Some("unknown_reason"))),
            failure(Err(ErrorCode::InvalidResponse), Some("partial"))
        );
        assert_eq!(
            parse_chat_completion(&json_response(
                "partial",
                Some("insufficient_system_resource")
            )),
            failure(Err(ErrorCode::Server), Some("partial"))
        );
        assert_eq!(
            parse_chat_completion(&json_response("partial", Some("aborted"))),
            failure(Err(ErrorCode::Server), Some("partial"))
        );
        assert_eq!(
            parse_chat_completion(
                r#"{"error":{"message":"secret"},"choices":[{"message":{"content":"hidden"},"finish_reason":"stop"}]}"#
            ),
            failure(Err(ErrorCode::Server), None)
        );
    }

    #[test]
    fn complete_json_rejects_malformed_or_empty_responses() {
        for (bad, partial) in [
            ("", None),
            ("not json", None),
            ("{}", None),
            (r#"{"choices":[]}"#, None),
            (r#"{"choices":[{"message":{"content":""}}]}"#, None),
            (r#"{"choices":[{"message":{"content":"   "}}]}"#, None),
            (r#"{"choices":[{"message":{"content":123}}]}"#, None),
            (r#"{"choices":[{"message":{"content":["a"]}}]}"#, None),
            (r#"{"choices":[{"text":"old"}]}"#, None),
            (r#"{"choices":[{"message":{"content":null}}]}"#, None),
            (r#"{"choices":[{"message":{}}]}"#, None),
            (
                r#"{"choices":[{"message":{"content":"ok","refusal":123}}]}"#,
                Some("ok"),
            ),
            (
                r#"{"choices":[{"message":{"content":"ok"},"finish_reason":123}]}"#,
                Some("ok"),
            ),
            (r#"{"choices":{"message":{"content":"x"}}}"#, None),
        ] {
            assert_eq!(
                parse_chat_completion(bad),
                failure(Err(ErrorCode::InvalidResponse), partial),
                "{bad}"
            );
        }

        let mut huge = "x".repeat(MAX_RESPONSE_BODY_BYTES + 1);
        assert_eq!(
            parse_chat_completion(&huge),
            failure(Err(ErrorCode::TooLarge), None)
        );
        huge.truncate(MAX_RESPONSE_BODY_BYTES);
        assert_eq!(
            parse_chat_completion(&huge),
            failure(Err(ErrorCode::InvalidResponse), None)
        );
    }

    #[test]
    fn complete_json_accepts_only_the_response_body_limit() {
        let overhead = json_response("", Some("stop")).len();
        let fill = MAX_RESPONSE_BODY_BYTES - overhead;
        let body = json_response(&"x".repeat(fill), Some("stop"));
        assert_eq!(body.len(), MAX_RESPONSE_BODY_BYTES);
        let completion = parse_chat_completion(&body);
        assert_eq!(completion.result.map(|text| text.len()), Ok(fill));

        let over = json_response(&"x".repeat(fill + 1), Some("stop"));
        assert_eq!(over.len(), MAX_RESPONSE_BODY_BYTES + 1);
        assert_eq!(
            parse_chat_completion(&over),
            failure(Err(ErrorCode::TooLarge), None)
        );
    }

    #[test]
    fn stream_accumulator_concatenates_content_and_ignores_metadata() {
        let mut accumulator = StreamAccumulator::new();
        assert!(!accumulator.saw_data());
        assert_eq!(accumulator.partial(), None);
        accumulator.on_data(
            r#"{"choices":[{"delta":{"role":"assistant","content":""},"finish_reason":null}]}"#,
        );
        assert!(accumulator.saw_data());
        assert_eq!(accumulator.partial(), None);
        accumulator.on_data(
            r#"{"choices":[{"delta":{"role":"assistant","content":null,"reasoning_content":"hidden thinking"}}]}"#,
        );
        accumulator.on_data("");
        accumulator.on_data("   ");
        assert_eq!(accumulator.partial(), None);
        accumulator.on_data(r#"{"choices":[{"delta":{"reasoning_content":"hidden thinking"}}]}"#);
        accumulator.on_data(r#"{"choices":[{"delta":{"content":"Hel"}}],"usage":null}"#);
        assert_eq!(accumulator.partial(), Some("Hel"));
        accumulator.on_data(
            r#"{"choices":[{"delta":{"content":"lo","unknown":"ignored"}}],"usage":{"total_tokens":3}}"#,
        );
        assert_eq!(accumulator.partial(), Some("Hello"));
        accumulator.on_data(r#"{"choices":[]}"#);
        accumulator.on_data(r#"{"id":"x","choices":null}"#);
        accumulator.on_data(r#"{"unexpected":true}"#);
        accumulator.on_data(r#"{"choices":[{"delta":{"content":"!"}}]}"#);
        accumulator.on_data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#);
        assert_eq!(accumulator.error(), None);
        assert!(!accumulator.filtered());
        accumulator.on_data("[DONE]");
        assert_eq!(
            accumulator.finish(),
            Completion {
                result: Ok("Hello!".to_string()),
                partial: None,
            }
        );
    }

    #[test]
    fn stream_accumulator_requires_done_or_finish_and_non_empty_content() {
        assert_eq!(
            sse(&[r#"{"choices":[{"delta":{"content":"partial"}}]}"#]),
            failure(Err(ErrorCode::Network), Some("partial"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"done by finish"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            ]),
            Completion {
                result: Ok("done by finish".to_string()),
                partial: None,
            }
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"done by marker"}}]}"#,
                "[DONE]",
            ]),
            Completion {
                result: Ok("done by marker".to_string()),
                partial: None,
            }
        );
        assert_eq!(
            sse(&["[DONE]"]),
            failure(Err(ErrorCode::InvalidResponse), None)
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"role":"assistant"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            ]),
            failure(Err(ErrorCode::InvalidResponse), None)
        );
        assert_eq!(
            sse(&[r#"{"choices":[{"delta":{"content":"   "}}]}"#, "[DONE]",]),
            failure(Err(ErrorCode::InvalidResponse), None)
        );
    }

    #[test]
    fn stream_accumulator_classifies_length_filtering_and_finish_reasons() {
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"cut"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#,
                "[DONE]",
            ]),
            failure(Err(ErrorCode::Truncated), Some("cut"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#,
                "[DONE]",
            ]),
            failure(Err(ErrorCode::Truncated), None)
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"hidden"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#,
                "[DONE]",
            ]),
            failure(Err(ErrorCode::Filtered), None)
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"hidden","refusal":"blocked"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                "[DONE]",
            ]),
            failure(Err(ErrorCode::Filtered), None)
        );
        assert_eq!(
            sse(&[r#"{"choices":[{"delta":{"refusal":"blocked"}}]}"#, "[DONE]",]),
            failure(Err(ErrorCode::Filtered), None)
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"partial"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("partial"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"partial"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"something_new"}]}"#,
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("partial"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"partial"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"insufficient_system_resource"}]}"#,
            ]),
            failure(Err(ErrorCode::Server), Some("partial"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"partial"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"aborted"}]}"#,
            ]),
            failure(Err(ErrorCode::Server), Some("partial"))
        );
    }

    #[test]
    fn stream_accumulator_errors_take_priority_and_done_never_overrides_them() {
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                r#"{"error":{"message":"secret provider detail"}}"#,
                "[DONE]",
            ]),
            failure(Err(ErrorCode::Server), Some("kept"))
        );
        assert_eq!(
            sse(&[
                r#"{"error":{"message":"secret provider detail"}}"#,
                r#"{"choices":[{"delta":{"content":"late"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                "[DONE]",
            ]),
            failure(Err(ErrorCode::Server), None)
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                r#"{"error":{"message":"after finish"}}"#,
            ]),
            failure(Err(ErrorCode::Server), Some("kept"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                "{not json",
                "[DONE]",
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("kept"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                r#"{"choices":[{"delta":{"content":123}}]}"#,
                "[DONE]",
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("kept"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                r#"{"choices":[{"delta":{"content":["bad"]}}]}"#,
                "[DONE]",
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("kept"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                r#"{"choices":{"delta":{"content":"bad"}}}"#,
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("kept"))
        );
        assert_eq!(
            sse(&[r#"{"choices":[123]}"#]),
            failure(Err(ErrorCode::InvalidResponse), None)
        );
        assert_eq!(
            sse(&[r#"{"choices":[{"delta":"bad"}]}"#]),
            failure(Err(ErrorCode::InvalidResponse), None)
        );
    }

    #[test]
    fn stream_accumulator_rejects_protocol_violations_after_finish() {
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                r#"{"choices":[{"delta":{"content":"late"}}]}"#,
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("kept"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("kept"))
        );
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            ]),
            failure(Err(ErrorCode::InvalidResponse), Some("kept"))
        );
        // [DONE] 后按契约不再读取；即使收到更多负载也不改变已完成的成功结果。
        assert_eq!(
            sse(&[
                r#"{"choices":[{"delta":{"content":"kept"}}]}"#,
                "[DONE]",
                r#"{"error":{"message":"after done"}}"#,
                r#"{"choices":[{"delta":{"content":"late"}}]}"#,
            ]),
            Completion {
                result: Ok("kept".to_string()),
                partial: None,
            }
        );
    }

    #[test]
    fn stream_accumulator_enforces_final_content_byte_limit_and_keeps_partial() {
        let chunk = "a".repeat(60_000);
        let rest = "a".repeat(MAX_STREAM_CONTENT_BYTES - chunk.len() * 4);
        let mut accumulator = StreamAccumulator::new();
        for text in [&chunk, &chunk, &chunk, &chunk, &rest] {
            accumulator.on_data(&format!(
                r#"{{"choices":[{{"delta":{{"content":"{text}"}}}}]}}"#
            ));
        }
        accumulator.on_data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#);
        accumulator.on_data("[DONE]");
        let completion = accumulator.finish();
        assert_eq!(
            completion.result.map(|text| text.len()),
            Ok(MAX_STREAM_CONTENT_BYTES)
        );

        let overflow = "b".repeat(MAX_STREAM_CONTENT_BYTES - chunk.len() * 4 + 1);
        let mut accumulator = StreamAccumulator::new();
        for text in [&chunk, &chunk, &chunk, &chunk] {
            accumulator.on_data(&format!(
                r#"{{"choices":[{{"delta":{{"content":"{text}"}}}}]}}"#
            ));
        }
        accumulator.on_data(&format!(
            r#"{{"choices":[{{"delta":{{"content":"{overflow}"}}}}]}}"#
        ));
        accumulator.on_data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#);
        accumulator.on_data("[DONE]");
        let completion = accumulator.finish();
        assert_eq!(completion.result, Err(ErrorCode::TooLarge));
        assert_eq!(
            completion.partial.as_deref().map(str::len),
            Some(chunk.len() * 4)
        );

        let single = "a".repeat(MAX_STREAM_CONTENT_BYTES + 1);
        let completion = sse(&[
            &format!(r#"{{"choices":[{{"delta":{{"content":"{single}"}}}}]}}"#),
            "[DONE]",
        ]);
        assert_eq!(completion.result, Err(ErrorCode::TooLarge));
        assert_eq!(completion.partial, None);
    }

    #[test]
    fn transport_terminal_parsing_maps_bodies_stream_ends_and_errors() {
        assert_eq!(
            parse_transport_terminal(r#"{"ok":true,"body":"{\"choices\":[]}"}"#),
            Ok(TransportTerminal::Body("{\"choices\":[]}".to_string()))
        );
        assert_eq!(
            parse_transport_terminal(r#"{"ok":true}"#),
            Ok(TransportTerminal::StreamEnd)
        );
        assert_eq!(
            parse_transport_terminal(r#"{"ok":true,"body":null}"#),
            Ok(TransportTerminal::StreamEnd)
        );
        assert_eq!(
            parse_transport_terminal(r#"{"ok":true,"body":""}"#),
            Ok(TransportTerminal::Body(String::new()))
        );
        let codes = [
            "not_configured",
            "config",
            "network",
            "timeout",
            "auth",
            "not_found",
            "rate_limited",
            "rejected",
            "server",
            "redirect",
            "too_large",
            "invalid_response",
            "truncated",
            "filtered",
            "storage",
            "interrupted",
            "internal",
            "busy",
        ];
        for wire in codes {
            assert_eq!(
                parse_transport_terminal(&format!(r#"{{"ok":false,"error":"{wire}"}}"#)),
                Ok(TransportTerminal::Error(
                    ErrorCode::from_wire(wire).unwrap()
                )),
                "{wire}"
            );
        }
        for bad in [
            "",
            "not json",
            "[]",
            r#"{"ok":true,"body":123}"#,
            r#"{"ok":"yes","body":"x"}"#,
            r#"{"body":"x"}"#,
            r#"{"ok":true,"body":false}"#,
        ] {
            assert_eq!(
                parse_transport_terminal(bad),
                Err(ErrorCode::Internal),
                "{bad}"
            );
        }
        for unknown in [
            r#"{"ok":false}"#,
            r#"{"ok":false,"error":"unknown"}"#,
            r#"{"ok":false,"error":123}"#,
            r#"{"ok":false,"error":"internal","body":"secret"}"#,
        ] {
            assert_eq!(
                parse_transport_terminal(unknown),
                Ok(TransportTerminal::Error(ErrorCode::Internal)),
                "{unknown}"
            );
        }
    }
}
