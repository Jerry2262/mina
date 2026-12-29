//! 配置校验、URL/源规范化、端点与请求构造、响应解析和错误分类。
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

/// 思考强度档位；只允许 low/high/max，严格区分大小写且不 trim。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningEffort {
    Low,
    High,
    Max,
}

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            ReasoningEffort::Low => "low",
            ReasoningEffort::High => "high",
            ReasoningEffort::Max => "max",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "low" => Some(ReasoningEffort::Low),
            "high" => Some(ReasoningEffort::High),
            "max" => Some(ReasoningEffort::Max),
            _ => None,
        }
    }
}

/// 保存设置时的档位更新：缺省由 Kotlin 保留/清除，清空显式写 null，值写档位字符串。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningEffortUpdate {
    Omitted,
    Clear,
    Value(ReasoningEffort),
}

impl ReasoningEffortUpdate {
    /// 界面显式提交：选中档位则设置，未选档位则显式清空，不触发缺省保留。
    pub fn explicit(value: Option<ReasoningEffort>) -> Self {
        match value {
            Some(effort) => ReasoningEffortUpdate::Value(effort),
            None => ReasoningEffortUpdate::Clear,
        }
    }
}

/// 来自 Kotlin 桥的设置摘要；`Ok` 时不含密钥或可逆材料。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsState {
    Ok {
        base_url: String,
        model: String,
        has_key: bool,
        /// 仅目标配置且有效档位的已保存值。
        reasoning_effort: Option<ReasoningEffort>,
    },
    Missing,
    Unreadable,
}

impl SettingsState {
    pub fn is_configured(&self) -> bool {
        matches!(self, SettingsState::Ok { has_key: true, .. })
    }

    /// 仅目标配置且有有效档位时返回档位；非目标或未设置返回 None。
    pub fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        match self {
            SettingsState::Ok {
                base_url,
                model,
                reasoning_effort,
                ..
            } if is_reasoning_effort_target(base_url, model) => *reasoning_effort,
            _ => None,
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
    /// 保存时提交的档位更新；决定请求 JSON 省略、写 null 或写档位。
    pub reasoning_effort: ReasoningEffortUpdate,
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

/// 目标配置：按现有规则规范化后，基础地址精确为官方地址且模型精确为 deepseek-flash。
pub fn is_reasoning_effort_target(base_url: &str, model: &str) -> bool {
    let Ok(base_url) = normalize_base_url(base_url) else {
        return false;
    };
    let Ok(model) = normalize_model(model) else {
        return false;
    };
    base_url == DEFAULT_BASE_URL && model == DEFAULT_MODEL
}

/// 界面保存前的校验与换源密钥规则；最终由 Kotlin 校验。
pub fn validate_settings(
    current: &SettingsState,
    base_url: &str,
    model: &str,
    api_key: &str,
    reasoning_effort: ReasoningEffortUpdate,
) -> Result<ValidatedSettings, SettingsError> {
    let base_url = normalize_base_url(base_url)?;
    let model = normalize_model(model)?;
    let target = base_url == DEFAULT_BASE_URL && model == DEFAULT_MODEL;
    // 档位设置只允许目标配置；非法组合优先于密钥要求。显式清空/缺省对非目标仍合法。
    if matches!(reasoning_effort, ReasoningEffortUpdate::Value(_)) && !target {
        return Err(SettingsError::Invalid);
    }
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
            reasoning_effort,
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
            reasoning_effort,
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
        #[serde(rename = "reasoningEffort", skip_serializing_if = "Option::is_none")]
        reasoning_effort: Option<Option<&'a str>>,
    }
    let reasoning_effort = match settings.reasoning_effort {
        ReasoningEffortUpdate::Omitted => None,
        ReasoningEffortUpdate::Clear => Some(None),
        ReasoningEffortUpdate::Value(effort) => Some(Some(effort.as_str())),
    };
    serde_json::to_string(&Request {
        base_url: &settings.base_url,
        model: &settings.model,
        api_key: settings.api_key.as_deref(),
        reasoning_effort,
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
        #[serde(rename = "reasoningEffort")]
        reasoning_effort: Option<serde_json::Value>,
    }
    let Ok(raw) = serde_json::from_value::<Raw>(value) else {
        return SettingsState::Unreadable;
    };
    match raw.state.as_str() {
        "ok" => match (raw.base_url, raw.model, raw.has_key) {
            (Some(base_url), Some(model), Some(has_key)) => {
                let reasoning_effort = if is_reasoning_effort_target(&base_url, &model) {
                    raw.reasoning_effort
                        .as_ref()
                        .and_then(serde_json::Value::as_str)
                        .and_then(ReasoningEffort::parse)
                } else {
                    None
                };
                SettingsState::Ok {
                    base_url,
                    model,
                    has_key,
                    reasoning_effort,
                }
            }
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

/// 构造 chat completions 请求体：model、messages、stream:false；目标配置且非默认档位时
/// 追加顶层 reasoning_effort；未启用的档位或其他可选字段（如 #11 system）完全省略。
pub fn build_request_body(
    base_url: &str,
    model: &str,
    context: &[ContextMessage],
    reasoning_effort: Option<ReasoningEffort>,
) -> Result<String, ErrorCode> {
    #[derive(Serialize)]
    struct Body<'a> {
        model: &'a str,
        messages: Vec<BodyMessage<'a>>,
        stream: bool,
        #[serde(rename = "reasoning_effort", skip_serializing_if = "Option::is_none")]
        reasoning_effort: Option<&'a str>,
    }
    #[derive(Serialize)]
    struct BodyMessage<'a> {
        role: &'a str,
        content: &'a str,
    }
    let reasoning_effort = if is_reasoning_effort_target(base_url, model) {
        reasoning_effort.map(ReasoningEffort::as_str)
    } else {
        None
    };
    let body = Body {
        model,
        messages: context
            .iter()
            .map(|message| BodyMessage {
                role: message.role.as_str(),
                content: &message.content,
            })
            .collect(),
        stream: false,
        reasoning_effort,
    };
    let json = serde_json::to_string(&body).map_err(|_| ErrorCode::Internal)?;
    if json.len() > MAX_REQUEST_BODY_BYTES {
        return Err(ErrorCode::TooLarge);
    }
    Ok(json)
}

/// 解析 Kotlin 传输回调 JSON：成功返回响应体，失败映射为固定错误码。
pub fn parse_transport_result(json: &str) -> Result<String, ErrorCode> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|_| ErrorCode::Internal)?;
    let object = value.as_object().ok_or(ErrorCode::Internal)?;
    match object.get("ok").and_then(serde_json::Value::as_bool) {
        Some(true) => object
            .get("body")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or(ErrorCode::Internal),
        Some(false) => {
            let code = object
                .get("error")
                .and_then(serde_json::Value::as_str)
                .ok_or(ErrorCode::Internal)?;
            Err(ErrorCode::from_wire(code).unwrap_or(ErrorCode::Internal))
        }
        None => Err(ErrorCode::Internal),
    }
}

/// 解析 HTTP 200 的 chat completions 响应：只取第一个 choice 的非空白字符串 content。
pub fn parse_chat_response(body: &str) -> Result<String, ErrorCode> {
    if body.len() > MAX_RESPONSE_BODY_BYTES {
        return Err(ErrorCode::TooLarge);
    }
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|_| ErrorCode::InvalidResponse)?;
    let content = value
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(serde_json::Value::as_str)
        .ok_or(ErrorCode::InvalidResponse)?;
    if content.trim().is_empty() {
        return Err(ErrorCode::InvalidResponse);
    }
    Ok(content.to_string())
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
    fn reasoning_effort_target_and_values_match_kotlin_vectors() {
        for (base, model) in [
            ("https://api.deepseek.com", "deepseek-flash"),
            ("https://api.deepseek.com/", "deepseek-flash"),
            ("  https://API.DeepSeek.COM:443/  ", "  deepseek-flash  "),
            ("https://api.deepseek.com:443", "deepseek-flash"),
        ] {
            assert!(is_reasoning_effort_target(base, model), "{base} / {model}");
        }
        for (base, model) in [
            ("https://api.deepseek.com/v1", "deepseek-flash"),
            ("https://api.deepseek.com/openai", "deepseek-flash"),
            ("https://api.deepseek.com:8443", "deepseek-flash"),
            ("https://api.deepseek.com", "deepseek-v4-flash"),
            ("https://api.deepseek.com", "deepseek-v4-pro"),
            ("https://api.deepseek.com", "DeepSeek-Flash"),
            ("https://api.deepseek.com", "deepseek-flash-v2"),
            ("https://api.deepseek.com", "deepseek\nflash"),
            ("https://api.example.com", "deepseek-flash"),
            ("https://proxy.example/v1", "deepseek-flash"),
            ("http://api.deepseek.com", "deepseek-flash"),
            ("https://api.deepseek.com./", "deepseek-flash"),
            (
                "https://api.deepseek.com/chat/completions",
                "deepseek-flash",
            ),
            ("not a url", "deepseek-flash"),
            ("", "deepseek-flash"),
        ] {
            assert!(!is_reasoning_effort_target(base, model), "{base} / {model}");
        }
        for (wire, effort) in [
            ("low", ReasoningEffort::Low),
            ("high", ReasoningEffort::High),
            ("max", ReasoningEffort::Max),
        ] {
            assert_eq!(ReasoningEffort::parse(wire), Some(effort));
            assert_eq!(effort.as_str(), wire);
        }
        for invalid in [
            "", "none", "medium", "minimal", "xhigh", "default", "LOW", "High", "Max", " low",
            "high ", "max\n", "null",
        ] {
            assert_eq!(ReasoningEffort::parse(invalid), None, "{invalid:?}");
        }
        assert_eq!(
            ReasoningEffortUpdate::explicit(Some(ReasoningEffort::High)),
            ReasoningEffortUpdate::Value(ReasoningEffort::High)
        );
        assert_eq!(
            ReasoningEffortUpdate::explicit(None),
            ReasoningEffortUpdate::Clear
        );
        assert_ne!(ReasoningEffortUpdate::Clear, ReasoningEffortUpdate::Omitted);
    }

    #[test]
    fn settings_validation_enforces_key_rules() {
        let ok_saved = SettingsState::Ok {
            base_url: "https://a.example/v1".to_string(),
            model: "m1".to_string(),
            has_key: true,
            reasoning_effort: None,
        };

        // 首次/缺失/不可读：密钥必填。
        for state in [SettingsState::Missing, SettingsState::Unreadable] {
            assert_eq!(
                validate_settings(
                    &state,
                    "https://a.example",
                    "m",
                    "  ",
                    ReasoningEffortUpdate::Omitted
                ),
                Err(SettingsError::KeyRequired)
            );
            let validated = validate_settings(
                &state,
                "https://a.example",
                " m ",
                " sk ",
                ReasoningEffortUpdate::Omitted,
            )
            .unwrap();
            assert_eq!(validated.base_url, "https://a.example");
            assert_eq!(validated.model, "m");
            assert_eq!(validated.api_key.as_deref(), Some("sk"));
        }

        // 同源只改路径/模型可留空密钥；换源留空必须拒绝。
        let same = validate_settings(
            &ok_saved,
            "https://A.example:443/v2/",
            "m2",
            "",
            ReasoningEffortUpdate::Omitted,
        )
        .unwrap();
        assert_eq!(same.base_url, "https://a.example/v2");
        assert_eq!(same.api_key, None);
        assert_eq!(
            validate_settings(
                &ok_saved,
                "https://a.example:8443/v1",
                "m2",
                "",
                ReasoningEffortUpdate::Omitted
            ),
            Err(SettingsError::KeyRequired)
        );
        assert_eq!(
            validate_settings(
                &ok_saved,
                "https://b.example/v1",
                "m2",
                "  ",
                ReasoningEffortUpdate::Omitted
            ),
            Err(SettingsError::KeyRequired)
        );

        // 换源或同源填写新密钥都允许并覆盖。
        let replaced = validate_settings(
            &ok_saved,
            "https://b.example/v1",
            "m2",
            " new ",
            ReasoningEffortUpdate::Omitted,
        )
        .unwrap();
        assert_eq!(replaced.api_key.as_deref(), Some("new"));
        let replaced_same = validate_settings(
            &ok_saved,
            "https://a.example/v2",
            "m2",
            "new",
            ReasoningEffortUpdate::Omitted,
        )
        .unwrap();
        assert_eq!(replaced_same.api_key.as_deref(), Some("new"));

        // 已保存但无密钥时留空仍需新密钥。
        let keyless = SettingsState::Ok {
            base_url: "https://a.example/v1".to_string(),
            model: "m1".to_string(),
            has_key: false,
            reasoning_effort: None,
        };
        assert_eq!(
            validate_settings(
                &keyless,
                "https://a.example/v2",
                "m2",
                "",
                ReasoningEffortUpdate::Omitted
            ),
            Err(SettingsError::KeyRequired)
        );

        // 非法字段一律 invalid。
        assert_eq!(
            validate_settings(
                &ok_saved,
                "http://a.example",
                "m2",
                "k",
                ReasoningEffortUpdate::Omitted
            ),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(
                &ok_saved,
                "https://a.example",
                "",
                "k",
                ReasoningEffortUpdate::Omitted
            ),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(
                &ok_saved,
                "https://a.example",
                "m2",
                "k\nk",
                ReasoningEffortUpdate::Omitted
            ),
            Err(SettingsError::Invalid)
        );
    }

    #[test]
    fn reasoning_effort_validation_enforces_target_and_key_rules() {
        let target_saved = SettingsState::Ok {
            base_url: "https://API.DeepSeek.COM:443/".to_string(),
            model: "  deepseek-flash  ".to_string(),
            has_key: true,
            reasoning_effort: Some(ReasoningEffort::Max),
        };
        for effort in [
            ReasoningEffort::Low,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ] {
            let validated = validate_settings(
                &target_saved,
                "https://api.deepseek.com/",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Value(effort),
            )
            .unwrap();
            assert_eq!(validated.base_url, "https://api.deepseek.com");
            assert_eq!(validated.model, "deepseek-flash");
            assert_eq!(validated.api_key, None);
            assert_eq!(
                validated.reasoning_effort,
                ReasoningEffortUpdate::Value(effort)
            );
        }
        let omitted = validate_settings(
            &target_saved,
            "https://api.deepseek.com",
            "deepseek-flash",
            "",
            ReasoningEffortUpdate::Omitted,
        )
        .unwrap();
        assert_eq!(omitted.reasoning_effort, ReasoningEffortUpdate::Omitted);
        let cleared = validate_settings(
            &target_saved,
            "https://api.deepseek.com",
            "deepseek-flash",
            "",
            ReasoningEffortUpdate::Clear,
        )
        .unwrap();
        assert_eq!(cleared.reasoning_effort, ReasoningEffortUpdate::Clear);
        assert_eq!(target_saved.reasoning_effort(), Some(ReasoningEffort::Max));

        // 非目标配置设置档位一律 invalid，且优先于密钥要求。
        for (base, model) in [
            ("https://api.deepseek.com/v1", "deepseek-flash"),
            ("https://api.deepseek.com", "deepseek-v4-flash"),
            ("https://api.example.com", "deepseek-flash"),
        ] {
            assert_eq!(
                validate_settings(
                    &SettingsState::Missing,
                    base,
                    model,
                    "k",
                    ReasoningEffortUpdate::Value(ReasoningEffort::Low)
                ),
                Err(SettingsError::Invalid),
                "{base} / {model}"
            );
            assert_eq!(
                validate_settings(
                    &target_saved,
                    base,
                    model,
                    "",
                    ReasoningEffortUpdate::Value(ReasoningEffort::Low)
                ),
                Err(SettingsError::Invalid),
                "{base} / {model}"
            );
            assert_eq!(
                validate_settings(
                    &SettingsState::Missing,
                    base,
                    model,
                    "",
                    ReasoningEffortUpdate::Value(ReasoningEffort::Low)
                ),
                Err(SettingsError::Invalid),
                "{base} / {model}"
            );
        }
        // 非目标的显式清空与缺省合法，但仍遵循密钥规则。
        let clear_with_key = validate_settings(
            &SettingsState::Missing,
            "https://api.deepseek.com/v1",
            "deepseek-flash",
            "k",
            ReasoningEffortUpdate::Clear,
        )
        .unwrap();
        assert_eq!(clear_with_key.api_key.as_deref(), Some("k"));
        assert_eq!(
            clear_with_key.reasoning_effort,
            ReasoningEffortUpdate::Clear
        );
        let omitted_with_key = validate_settings(
            &SettingsState::Missing,
            "https://api.deepseek.com/v1",
            "deepseek-flash",
            "k",
            ReasoningEffortUpdate::Omitted,
        )
        .unwrap();
        assert_eq!(
            omitted_with_key.reasoning_effort,
            ReasoningEffortUpdate::Omitted
        );
        assert_eq!(
            validate_settings(
                &SettingsState::Missing,
                "https://api.deepseek.com/v1",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Clear
            ),
            Err(SettingsError::KeyRequired)
        );
        let clear_same_origin = validate_settings(
            &target_saved,
            "https://api.deepseek.com",
            "deepseek-v4-flash",
            "",
            ReasoningEffortUpdate::Clear,
        )
        .unwrap();
        assert_eq!(clear_same_origin.api_key, None);
        assert_eq!(
            clear_same_origin.reasoning_effort,
            ReasoningEffortUpdate::Clear
        );
        // 目标配置设档位时密钥规则不变。
        assert_eq!(
            validate_settings(
                &SettingsState::Missing,
                "https://api.deepseek.com",
                "deepseek-flash",
                "",
                ReasoningEffortUpdate::Value(ReasoningEffort::High)
            ),
            Err(SettingsError::KeyRequired)
        );
        assert_eq!(target_saved.reasoning_effort(), Some(ReasoningEffort::Max));
        let non_target = SettingsState::Ok {
            base_url: "https://api.deepseek.com/v1".to_string(),
            model: "deepseek-flash".to_string(),
            has_key: true,
            reasoning_effort: Some(ReasoningEffort::Max),
        };
        assert_eq!(non_target.reasoning_effort(), None);
    }

    #[test]
    fn settings_request_json_omits_or_includes_key() {
        let without_key = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: None,
            reasoning_effort: ReasoningEffortUpdate::Omitted,
        };
        assert_eq!(
            save_settings_request_json(&without_key),
            r#"{"baseUrl":"https://a.example/v1","model":"m"}"#
        );
        let with_key = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: Some("sk-1".to_string()),
            reasoning_effort: ReasoningEffortUpdate::Omitted,
        };
        assert_eq!(
            save_settings_request_json(&with_key),
            r#"{"baseUrl":"https://a.example/v1","model":"m","apiKey":"sk-1"}"#
        );
        let cleared = ValidatedSettings {
            base_url: "https://api.deepseek.com".to_string(),
            model: "deepseek-flash".to_string(),
            api_key: None,
            reasoning_effort: ReasoningEffortUpdate::Clear,
        };
        assert_eq!(
            save_settings_request_json(&cleared),
            r#"{"baseUrl":"https://api.deepseek.com","model":"deepseek-flash","reasoningEffort":null}"#
        );
        let set_max = ValidatedSettings {
            base_url: "https://api.deepseek.com".to_string(),
            model: "deepseek-flash".to_string(),
            api_key: Some("sk-1".to_string()),
            reasoning_effort: ReasoningEffortUpdate::Value(ReasoningEffort::Max),
        };
        assert_eq!(
            save_settings_request_json(&set_max),
            r#"{"baseUrl":"https://api.deepseek.com","model":"deepseek-flash","apiKey":"sk-1","reasoningEffort":"max"}"#
        );
        for (effort, wire) in [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ] {
            assert_eq!(effort.as_str(), wire);
            assert_eq!(ReasoningEffort::parse(wire), Some(effort));
        }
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
                reasoning_effort: None,
            }
        );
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
    fn summary_reasoning_effort_is_target_only_and_optional() {
        let target_none = parse_settings_summary(
            r#"{"state":"ok","baseUrl":"https://api.deepseek.com","model":"deepseek-flash","hasKey":true}"#,
        );
        assert_eq!(
            target_none,
            SettingsState::Ok {
                base_url: "https://api.deepseek.com".to_string(),
                model: "deepseek-flash".to_string(),
                has_key: true,
                reasoning_effort: None,
            }
        );
        let target_effort = |effort: &str| {
            parse_settings_summary(&format!(
                r#"{{"state":"ok","baseUrl":"https://api.deepseek.com","model":"deepseek-flash","hasKey":true,"reasoningEffort":"{effort}"}}"#
            ))
        };
        for (wire, effort) in [
            ("low", ReasoningEffort::Low),
            ("high", ReasoningEffort::High),
            ("max", ReasoningEffort::Max),
        ] {
            assert_eq!(
                target_effort(wire),
                SettingsState::Ok {
                    base_url: "https://api.deepseek.com".to_string(),
                    model: "deepseek-flash".to_string(),
                    has_key: true,
                    reasoning_effort: Some(effort),
                }
            );
        }
        // 未知/非法可选值按未设置处理，不使整份摘要不可读。
        for extra in [
            r#","reasoningEffort":null"#,
            r#","reasoningEffort":"none""#,
            r#","reasoningEffort":"medium""#,
            r#","reasoningEffort":"LOW""#,
            r#","reasoningEffort":" low""#,
            r#","reasoningEffort":1"#,
            r#","reasoningEffort":true"#,
            r#","reasoningEffort":[]"#,
            r#","reasoningEffort":{}"#,
        ] {
            assert_eq!(
                parse_settings_summary(&format!(
                    r#"{{"state":"ok","baseUrl":"https://api.deepseek.com","model":"deepseek-flash","hasKey":true{extra}}}"#
                )),
                SettingsState::Ok {
                    base_url: "https://api.deepseek.com".to_string(),
                    model: "deepseek-flash".to_string(),
                    has_key: true,
                    reasoning_effort: None,
                },
                "{extra}"
            );
        }
        // 非目标配置即使带有效档位也视为未设置。
        for (base, model) in [
            ("https://api.deepseek.com/v1", "deepseek-flash"),
            ("https://api.deepseek.com", "deepseek-v4-flash"),
            ("https://api.deepseek.com", "deepseek-v4-pro"),
            ("https://api.example.com", "deepseek-flash"),
        ] {
            assert_eq!(
                parse_settings_summary(&format!(
                    r#"{{"state":"ok","baseUrl":"{base}","model":"{model}","hasKey":true,"reasoningEffort":"max"}}"#
                )),
                SettingsState::Ok {
                    base_url: base.to_string(),
                    model: model.to_string(),
                    has_key: true,
                    reasoning_effort: None,
                },
                "{base} / {model}"
            );
        }
        // 目标判定按规范化值；hasKey=false 不丢失有效档位。
        assert_eq!(
            parse_settings_summary(
                r#"{"state":"ok","baseUrl":"https://API.DeepSeek.COM:443/","model":"  deepseek-flash  ","hasKey":false,"reasoningEffort":"high"}"#
            ),
            SettingsState::Ok {
                base_url: "https://API.DeepSeek.COM:443/".to_string(),
                model: "  deepseek-flash  ".to_string(),
                has_key: false,
                reasoning_effort: Some(ReasoningEffort::High),
            }
        );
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
                reasoning_effort: None,
            }
        );
        assert_eq!(
            parse_save_settings_response(
                r#"{"ok":true,"summary":{"state":"ok","baseUrl":"https://api.deepseek.com","model":"deepseek-flash","hasKey":true,"reasoningEffort":"max"}}"#
            )
            .unwrap(),
            SettingsState::Ok {
                base_url: "https://api.deepseek.com".to_string(),
                model: "deepseek-flash".to_string(),
                has_key: true,
                reasoning_effort: Some(ReasoningEffort::Max),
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
    fn request_body_has_only_model_messages_stream_and_optional_reasoning_effort() {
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
        let body = build_request_body("https://a.example/v1", "m", &context, None).unwrap();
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
        assert!(!object.contains_key("reasoning_effort"));
        assert!(!object.contains_key("system"));
        for message in object.get("messages").unwrap().as_array().unwrap() {
            assert_eq!(message.as_object().unwrap().len(), 2);
        }

        // 目标配置 + 非默认档位：追加顶层 reasoning_effort，字段集合保持最小。
        for (effort, wire) in [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ] {
            let body = build_request_body(
                "https://API.DeepSeek.COM:443/",
                "deepseek-flash",
                &context,
                Some(effort),
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            let object = value.as_object().unwrap();
            assert_eq!(object.len(), 4);
            assert_eq!(value["model"], "deepseek-flash");
            assert_eq!(value["stream"], false);
            assert_eq!(value["reasoning_effort"], wire);
            for forbidden in [
                "system",
                "thinking",
                "temperature",
                "top_p",
                "reasoning_content",
                "stream_options",
                "tools",
            ] {
                assert!(
                    !object.contains_key(forbidden),
                    "unexpected field {forbidden}"
                );
            }
        }

        // 目标配置默认档位：省略 reasoning_effort。
        let default_target =
            build_request_body("https://api.deepseek.com", "deepseek-flash", &context, None)
                .unwrap();
        let value: serde_json::Value = serde_json::from_str(&default_target).unwrap();
        assert!(!value.as_object().unwrap().contains_key("reasoning_effort"));
        assert_eq!(value["stream"], false);

        // 非目标配置即使调用方传入档位也不发送 reasoning_effort。
        for (base, model) in [
            ("https://api.deepseek.com/v1", "deepseek-flash"),
            ("https://api.deepseek.com", "deepseek-v4-flash"),
            ("https://api.deepseek.com", "deepseek-v4-pro"),
            ("https://proxy.example/v1", "deepseek-flash"),
            ("http://api.deepseek.com", "deepseek-flash"),
        ] {
            let body =
                build_request_body(base, model, &context, Some(ReasoningEffort::Max)).unwrap();
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            let object = value.as_object().unwrap();
            assert_eq!(object.len(), 3, "{base} / {model}");
            assert!(!object.contains_key("reasoning_effort"), "{base} / {model}");
            assert!(!object.contains_key("system"));
        }
    }

    #[test]
    fn request_body_escapes_content_and_enforces_size_limit() {
        let tricky = "quote \" backslash \\ newline \n unicode 你好 😀".to_string();
        let body = build_request_body(
            "https://a.example/v1",
            "m",
            &[ContextMessage {
                role: Role::User,
                content: tricky.clone(),
            }],
            None,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["messages"][0]["content"].as_str().unwrap(),
            tricky.as_str()
        );

        let fits = "x".repeat(65_000);
        assert!(build_request_body(
            "https://a.example/v1",
            "m",
            &[ContextMessage {
                role: Role::User,
                content: fits
            }],
            None
        )
        .is_ok());
        let too_big = "x".repeat(66_000);
        assert_eq!(
            build_request_body(
                "https://a.example/v1",
                "m",
                &[ContextMessage {
                    role: Role::User,
                    content: too_big
                }],
                None
            ),
            Err(ErrorCode::TooLarge)
        );
    }

    #[test]
    fn response_parsing_extracts_first_choice_content_only() {
        let body = r#"{"id":"x","choices":[{"message":{"role":"assistant","content":"  hello  "},"finish_reason":"stop"},{"message":{"content":"second"}}],"usage":{}}"#;
        assert_eq!(parse_chat_response(body), Ok("  hello  ".to_string()));
        // 思考内容不展示、不保存，解析只取最终 content。
        assert_eq!(
            parse_chat_response(
                r#"{"choices":[{"message":{"role":"assistant","content":"answer","reasoning_content":"secret thinking"}}]}"#
            ),
            Ok("answer".to_string())
        );
        assert_eq!(
            parse_chat_response(
                r#"{"choices":[{"message":{"reasoning_content":"secret thinking"}}]}"#
            ),
            Err(ErrorCode::InvalidResponse)
        );

        for bad in [
            "",
            "not json",
            "{}",
            r#"{"choices":[]}"#,
            r#"{"choices":[{"message":{"content":""}}]}"#,
            r#"{"choices":[{"message":{"content":"   "}}]}"#,
            r#"{"choices":[{"message":{"content":123}}]}"#,
            r#"{"choices":[{"message":{"content":["a"]}}]}"#,
            r#"{"choices":[{"text":"old"}]}"#,
            r#"{"choices":[{"message":{"content":null}}]}"#,
            r#"{"choices":{"message":{"content":"x"}}}"#,
        ] {
            assert_eq!(
                parse_chat_response(bad),
                Err(ErrorCode::InvalidResponse),
                "{bad}"
            );
        }

        let huge = "x".repeat(MAX_RESPONSE_BODY_BYTES + 1);
        assert_eq!(parse_chat_response(&huge), Err(ErrorCode::TooLarge));
    }

    #[test]
    fn transport_result_parsing_maps_errors_and_never_keeps_raw_error_text() {
        assert_eq!(
            parse_transport_result(r#"{"ok":true,"body":"{\"choices\":[]}"}"#),
            Ok("{\"choices\":[]}".to_string())
        );
        let codes = [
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
            "config",
            "busy",
            "internal",
        ];
        for wire in codes {
            assert_eq!(
                parse_transport_result(&format!(r#"{{"ok":false,"error":"{wire}"}}"#)),
                Err(ErrorCode::from_wire(wire).unwrap()),
                "{wire}"
            );
        }
        for bad in [
            "",
            "not json",
            "[]",
            r#"{"ok":true}"#,
            r#"{"ok":true,"body":123}"#,
            r#"{"ok":false}"#,
            r#"{"ok":false,"error":"unknown"}"#,
            r#"{"ok":"yes","body":"x"}"#,
            r#"{"ok":false,"error":"internal","body":"secret"}"#,
        ] {
            assert_eq!(
                parse_transport_result(bad),
                Err(ErrorCode::Internal),
                "{bad}"
            );
        }
    }
}
