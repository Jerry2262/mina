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
/// 角色设定上限（Unicode 标量值）。
pub const MAX_ROLE_CHARS: usize = 2000;

/// 保存设置时的角色更新：缺省由 Kotlin 保留旧值，清空写空串，值写合法文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RolePromptUpdate {
    Omitted,
    Clear,
    Value(String),
}

impl RolePromptUpdate {
    /// 界面显式提交角色文本；裁剪、空白清空与校验在保存前完成。
    pub fn explicit(input: impl Into<String>) -> Self {
        RolePromptUpdate::Value(input.into())
    }
}

/// 来自 Kotlin 桥的设置摘要；`Ok` 时不含密钥或可逆材料。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsState {
    Ok {
        base_url: String,
        model: String,
        has_key: bool,
        /// 已保存并规范化的角色文本；未设置或清空为空串。
        role_prompt: String,
    },
    Missing,
    Unreadable,
}

impl SettingsState {
    pub fn is_configured(&self) -> bool {
        matches!(self, SettingsState::Ok { has_key: true, .. })
    }

    pub fn role_prompt(&self) -> &str {
        match self {
            SettingsState::Ok { role_prompt, .. } => role_prompt,
            _ => "",
        }
    }
}

/// Rust 侧校验错误；Kotlin 的校验为权威。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsError {
    Invalid,
    KeyRequired,
    /// 角色设定超过 2000 字（role_too_long）。
    RoleTooLong,
    /// 角色设定包含不支持的字符（role_invalid）。
    RoleInvalid,
}

/// `saveSettings` 响应中的错误码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveSettingsError {
    Invalid,
    KeyRequired,
    /// 角色设定超过 2000 字（role_too_long）。
    RoleTooLong,
    /// 角色设定包含不支持的字符（role_invalid）。
    RoleInvalid,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedSettings {
    pub base_url: String,
    pub model: String,
    /// 空白输入转为 `None`，请求里省略 `apiKey` 以保留同源旧密钥。
    pub api_key: Option<String>,
    pub role_prompt: RolePromptUpdate,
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

/// 角色校验与规范化：裁剪首尾空白 → 全空白清空 → 长度（Unicode 标量）→ 控制字符。
/// 仅允许 LF/CR/制表符作为控制字符；长度错误优先于控制字符错误。
pub fn normalize_role_prompt(input: &str) -> Result<String, SettingsError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > MAX_ROLE_CHARS {
        return Err(SettingsError::RoleTooLong);
    }
    if trimmed
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(SettingsError::RoleInvalid);
    }
    Ok(trimmed.to_string())
}

/// 界面保存前的校验与换源密钥规则；最终由 Kotlin 校验。
pub fn validate_settings(
    current: &SettingsState,
    base_url: &str,
    model: &str,
    api_key: &str,
    role_prompt: RolePromptUpdate,
) -> Result<ValidatedSettings, SettingsError> {
    let base_url = normalize_base_url(base_url)?;
    let model = normalize_model(model)?;
    let trimmed_key = api_key.trim();
    let api_key = if trimmed_key.is_empty() {
        None
    } else {
        Some(normalize_api_key(trimmed_key)?)
    };
    if api_key.is_none() {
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
        if !retain_key {
            return Err(SettingsError::KeyRequired);
        }
    }
    // 角色字段位于基础地址/模型/API Key 之后：密钥规则通过后才校验并规范化角色。
    let role_prompt = match role_prompt {
        RolePromptUpdate::Omitted => RolePromptUpdate::Omitted,
        RolePromptUpdate::Clear => RolePromptUpdate::Clear,
        RolePromptUpdate::Value(text) => {
            let normalized = normalize_role_prompt(&text)?;
            if normalized.is_empty() {
                RolePromptUpdate::Clear
            } else {
                RolePromptUpdate::Value(normalized)
            }
        }
    };
    Ok(ValidatedSettings {
        base_url,
        model,
        api_key,
        role_prompt,
    })
}

pub fn save_settings_request_json(settings: &ValidatedSettings) -> String {
    #[derive(Serialize)]
    struct Request<'a> {
        #[serde(rename = "baseUrl")]
        base_url: &'a str,
        model: &'a str,
        #[serde(rename = "apiKey", skip_serializing_if = "Option::is_none")]
        api_key: Option<&'a str>,
        #[serde(rename = "rolePrompt", skip_serializing_if = "Option::is_none")]
        role_prompt: Option<&'a str>,
    }
    let role_prompt = match &settings.role_prompt {
        RolePromptUpdate::Omitted => None,
        RolePromptUpdate::Clear => Some(""),
        RolePromptUpdate::Value(text) => Some(text.as_str()),
    };
    serde_json::to_string(&Request {
        base_url: &settings.base_url,
        model: &settings.model,
        api_key: settings.api_key.as_deref(),
        role_prompt,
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
            Some("role_too_long") => SaveSettingsError::RoleTooLong,
            Some("role_invalid") => SaveSettingsError::RoleInvalid,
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
        #[serde(rename = "rolePrompt")]
        role_prompt: Option<serde_json::Value>,
    }
    let Ok(raw) = serde_json::from_value::<Raw>(value) else {
        return SettingsState::Unreadable;
    };
    match raw.state.as_str() {
        "ok" => match (raw.base_url, raw.model, raw.has_key) {
            (Some(base_url), Some(model), Some(has_key)) => {
                let role_prompt = raw
                    .role_prompt
                    .as_ref()
                    .and_then(serde_json::Value::as_str)
                    .and_then(|text| normalize_role_prompt(text).ok())
                    .unwrap_or_default();
                SettingsState::Ok {
                    base_url,
                    model,
                    has_key,
                    role_prompt,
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

/// 构造 chat completions 请求体：model、messages（首位按需 system）、stream:false。
/// 空/全空白角色完全省略；角色使用裁剪后的文本，不进入对话上下文或历史。
pub fn build_request_body(
    model: &str,
    context: &[ContextMessage],
    role_prompt: &str,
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
    let role_prompt = role_prompt.trim();
    let mut messages = Vec::with_capacity(context.len() + usize::from(!role_prompt.is_empty()));
    if !role_prompt.is_empty() {
        messages.push(BodyMessage {
            role: "system",
            content: role_prompt,
        });
    }
    messages.extend(context.iter().map(|message| BodyMessage {
        role: message.role.as_str(),
        content: &message.content,
    }));
    let body = Body {
        model,
        messages,
        stream: false,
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
    fn role_prompt_validation_order_and_boundaries() {
        assert_eq!(normalize_role_prompt(""), Ok(String::new()));
        assert_eq!(normalize_role_prompt(" \t\r\n "), Ok(String::new()));
        assert_eq!(normalize_role_prompt("\u{3000}\n"), Ok(String::new()));
        assert_eq!(
            normalize_role_prompt("  line1\nline2\tindented  "),
            Ok("line1\nline2\tindented".to_string())
        );
        assert_eq!(
            normalize_role_prompt("\n  line1\n  line2\n"),
            Ok("line1\n  line2".to_string())
        );

        // 2000 个 Unicode 标量允许（即使 UTF-8 字节数超过 2000）；2001 拒绝。
        let exact = "你".repeat(MAX_ROLE_CHARS);
        assert_eq!(exact.chars().count(), MAX_ROLE_CHARS);
        assert_eq!(
            normalize_role_prompt(&format!("  {exact}  ")),
            Ok(exact.clone())
        );
        assert_eq!(
            normalize_role_prompt(&"你".repeat(MAX_ROLE_CHARS + 1)),
            Err(SettingsError::RoleTooLong)
        );
        assert_eq!(
            normalize_role_prompt(&"a".repeat(MAX_ROLE_CHARS + 1)),
            Err(SettingsError::RoleTooLong)
        );
        // 全空白先于长度判定：超长全空白视为清空。
        assert_eq!(
            normalize_role_prompt(&" ".repeat(MAX_ROLE_CHARS + 1)),
            Ok(String::new())
        );
        // 首尾裁剪后才计长度。
        assert_eq!(
            normalize_role_prompt(&format!(
                "{}a{}",
                " ".repeat(10),
                "b".repeat(MAX_ROLE_CHARS - 1)
            )),
            Ok(format!("a{}", "b".repeat(MAX_ROLE_CHARS - 1)))
        );

        // 允许 LF/CR/制表符；内部其他控制字符拒绝。
        assert_eq!(
            normalize_role_prompt("line1\r\n\tline2"),
            Ok("line1\r\n\tline2".to_string())
        );
        for bad in [
            "\0", "a\0b", "a\u{1}b", "a\u{8}b", "a\u{b}b", "a\u{c}b", "a\u{7f}b", "a\u{85}b",
            "a\u{9f}b", "  \0  ",
        ] {
            assert_eq!(
                normalize_role_prompt(bad),
                Err(SettingsError::RoleInvalid),
                "{bad:?}"
            );
        }
        // 长度错误优先于控制字符错误；恰好 2000 含控制字符报 role_invalid。
        let over_with_control = format!("{}\0", "a".repeat(MAX_ROLE_CHARS));
        assert_eq!(over_with_control.chars().count(), MAX_ROLE_CHARS + 1);
        assert_eq!(
            normalize_role_prompt(&over_with_control),
            Err(SettingsError::RoleTooLong)
        );
        let exact_with_control = format!("{}\0", "a".repeat(MAX_ROLE_CHARS - 1));
        assert_eq!(exact_with_control.chars().count(), MAX_ROLE_CHARS);
        assert_eq!(
            normalize_role_prompt(&exact_with_control),
            Err(SettingsError::RoleInvalid)
        );

        assert_eq!(
            RolePromptUpdate::explicit("  温和  "),
            RolePromptUpdate::Value("  温和  ".to_string())
        );
        assert_eq!(
            RolePromptUpdate::explicit(""),
            RolePromptUpdate::Value(String::new())
        );
        assert_ne!(RolePromptUpdate::Clear, RolePromptUpdate::Omitted);
    }

    #[test]
    fn settings_validation_enforces_key_rules() {
        let ok_saved = SettingsState::Ok {
            base_url: "https://a.example/v1".to_string(),
            model: "m1".to_string(),
            has_key: true,
            role_prompt: String::new(),
        };

        // 首次/缺失/不可读：密钥必填。
        for state in [SettingsState::Missing, SettingsState::Unreadable] {
            assert_eq!(
                validate_settings(
                    &state,
                    "https://a.example",
                    "m",
                    "  ",
                    RolePromptUpdate::Omitted
                ),
                Err(SettingsError::KeyRequired)
            );
            let validated = validate_settings(
                &state,
                "https://a.example",
                " m ",
                " sk ",
                RolePromptUpdate::Omitted,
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
            RolePromptUpdate::Omitted,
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
                RolePromptUpdate::Omitted
            ),
            Err(SettingsError::KeyRequired)
        );
        assert_eq!(
            validate_settings(
                &ok_saved,
                "https://b.example/v1",
                "m2",
                "  ",
                RolePromptUpdate::Omitted
            ),
            Err(SettingsError::KeyRequired)
        );

        // 换源或同源填写新密钥都允许并覆盖。
        let replaced = validate_settings(
            &ok_saved,
            "https://b.example/v1",
            "m2",
            " new ",
            RolePromptUpdate::Omitted,
        )
        .unwrap();
        assert_eq!(replaced.api_key.as_deref(), Some("new"));
        let replaced_same = validate_settings(
            &ok_saved,
            "https://a.example/v2",
            "m2",
            "new",
            RolePromptUpdate::Omitted,
        )
        .unwrap();
        assert_eq!(replaced_same.api_key.as_deref(), Some("new"));

        // 已保存但无密钥时留空仍需新密钥。
        let keyless = SettingsState::Ok {
            base_url: "https://a.example/v1".to_string(),
            model: "m1".to_string(),
            has_key: false,
            role_prompt: String::new(),
        };
        assert_eq!(
            validate_settings(
                &keyless,
                "https://a.example/v2",
                "m2",
                "",
                RolePromptUpdate::Omitted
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
                RolePromptUpdate::Omitted
            ),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(
                &ok_saved,
                "https://a.example",
                "",
                "k",
                RolePromptUpdate::Omitted
            ),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(
                &ok_saved,
                "https://a.example",
                "m2",
                "k\nk",
                RolePromptUpdate::Omitted
            ),
            Err(SettingsError::Invalid)
        );
    }

    #[test]
    fn role_setting_validation_follows_field_order_and_normalizes_role() {
        let saved_with_key = SettingsState::Ok {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            has_key: true,
            role_prompt: "旧角色".to_string(),
        };
        let too_long = "a".repeat(MAX_ROLE_CHARS + 1);
        let invalid = "bad\0role".to_string();

        // 字段顺序：基础地址 → 模型名 → API Key/换源规则 → 角色；首个错误优先。
        assert_eq!(
            validate_settings(
                &saved_with_key,
                "http://a.example",
                "m",
                "",
                RolePromptUpdate::explicit(too_long.as_str())
            ),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(
                &saved_with_key,
                "https://a.example",
                "",
                "",
                RolePromptUpdate::explicit(invalid.as_str())
            ),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(
                &saved_with_key,
                "https://a.example/v2",
                "m",
                "bad\nkey",
                RolePromptUpdate::explicit(too_long.as_str())
            ),
            Err(SettingsError::Invalid)
        );
        assert_eq!(
            validate_settings(
                &SettingsState::Missing,
                "https://a.example",
                "m",
                "",
                RolePromptUpdate::explicit(too_long.as_str())
            ),
            Err(SettingsError::KeyRequired)
        );
        assert_eq!(
            validate_settings(
                &SettingsState::Missing,
                "https://a.example",
                "m",
                "",
                RolePromptUpdate::explicit(invalid.as_str())
            ),
            Err(SettingsError::KeyRequired)
        );
        assert_eq!(
            validate_settings(
                &saved_with_key,
                "https://b.example/v1",
                "m",
                "",
                RolePromptUpdate::explicit(invalid.as_str())
            ),
            Err(SettingsError::KeyRequired)
        );

        // 密钥通过后校验角色；合法角色裁剪首尾空白并保留内部换行/缩进。
        assert_eq!(
            validate_settings(
                &saved_with_key,
                "https://a.example/v2",
                "m",
                "",
                RolePromptUpdate::explicit(too_long.as_str())
            ),
            Err(SettingsError::RoleTooLong)
        );
        assert_eq!(
            validate_settings(
                &saved_with_key,
                "https://a.example/v2",
                "m",
                "k",
                RolePromptUpdate::explicit(invalid.as_str())
            ),
            Err(SettingsError::RoleInvalid)
        );
        let normalized = validate_settings(
            &SettingsState::Missing,
            "https://a.example",
            "m",
            "k",
            RolePromptUpdate::explicit("  第一行\n  第二行  "),
        )
        .unwrap();
        assert_eq!(
            normalized.role_prompt,
            RolePromptUpdate::Value("第一行\n  第二行".to_string())
        );
        assert_eq!(normalized.api_key.as_deref(), Some("k"));

        let whitespace = validate_settings(
            &saved_with_key,
            "https://a.example/v2",
            "m",
            "",
            RolePromptUpdate::explicit(" \n\t "),
        )
        .unwrap();
        assert_eq!(whitespace.role_prompt, RolePromptUpdate::Clear);
        assert_eq!(
            validate_settings(
                &saved_with_key,
                "https://a.example/v2",
                "m",
                "",
                RolePromptUpdate::Omitted
            )
            .unwrap()
            .role_prompt,
            RolePromptUpdate::Omitted
        );
        assert_eq!(
            validate_settings(
                &saved_with_key,
                "https://a.example/v2",
                "m",
                "",
                RolePromptUpdate::Clear
            )
            .unwrap()
            .role_prompt,
            RolePromptUpdate::Clear
        );

        // 2000 字边界允许；2001 字拒绝且不静默截断。
        let exact = "你".repeat(MAX_ROLE_CHARS);
        let max_valid = validate_settings(
            &SettingsState::Missing,
            "https://a.example",
            "m",
            "k",
            RolePromptUpdate::explicit(exact.as_str()),
        )
        .unwrap();
        assert_eq!(
            max_valid.role_prompt,
            RolePromptUpdate::Value(exact.clone())
        );
        assert_eq!(
            validate_settings(
                &SettingsState::Missing,
                "https://a.example",
                "m",
                "k",
                RolePromptUpdate::explicit(&"你".repeat(MAX_ROLE_CHARS + 1))
            ),
            Err(SettingsError::RoleTooLong)
        );
    }

    #[test]
    fn settings_request_json_omits_or_includes_key() {
        let without_key = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: None,
            role_prompt: RolePromptUpdate::Omitted,
        };
        assert_eq!(
            save_settings_request_json(&without_key),
            r#"{"baseUrl":"https://a.example/v1","model":"m"}"#
        );
        let with_key = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: Some("sk-1".to_string()),
            role_prompt: RolePromptUpdate::Omitted,
        };
        assert_eq!(
            save_settings_request_json(&with_key),
            r#"{"baseUrl":"https://a.example/v1","model":"m","apiKey":"sk-1"}"#
        );
    }

    #[test]
    fn settings_request_json_carries_role_when_explicit() {
        let cleared = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: None,
            role_prompt: RolePromptUpdate::Clear,
        };
        assert_eq!(
            save_settings_request_json(&cleared),
            r#"{"baseUrl":"https://a.example/v1","model":"m","rolePrompt":""}"#
        );
        let with_role = ValidatedSettings {
            base_url: "https://a.example/v1".to_string(),
            model: "m".to_string(),
            api_key: Some("sk-1".to_string()),
            role_prompt: RolePromptUpdate::Value("温和\n简洁 \"助手\"".to_string()),
        };
        let value: serde_json::Value =
            serde_json::from_str(&save_settings_request_json(&with_role)).unwrap();
        assert_eq!(value["baseUrl"], "https://a.example/v1");
        assert_eq!(value["model"], "m");
        assert_eq!(value["apiKey"], "sk-1");
        assert_eq!(value["rolePrompt"], "温和\n简洁 \"助手\"");
        assert_eq!(value.as_object().unwrap().len(), 4);
        assert!(value.get("reasoningEffort").is_none());
        assert!(value.get("streamEnabled").is_none());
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
                role_prompt: String::new(),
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
    fn summary_role_prompt_is_optional_normalized_and_tolerates_invalid_values() {
        let target = |role_json: &str| {
            parse_settings_summary(&format!(
                r#"{{"state":"ok","baseUrl":"https://api.example.com/v1","model":"deepseek-v4-flash","hasKey":true,"rolePrompt":{role_json}}}"#
            ))
        };
        let expected = |role_prompt: String| SettingsState::Ok {
            base_url: "https://api.example.com/v1".to_string(),
            model: "deepseek-v4-flash".to_string(),
            has_key: true,
            role_prompt,
        };
        let valid_json = serde_json::to_string("  第一行\n  第二行  ").unwrap();
        assert_eq!(
            target(&valid_json),
            expected("第一行\n  第二行".to_string())
        );
        assert_eq!(target(r#""""#), expected(String::new()));
        assert_eq!(target(r#"" \n\t ""#), expected(String::new()));
        assert_eq!(target(r#"null"#), expected(String::new()));
        assert_eq!(target("1"), expected(String::new()));
        assert_eq!(target("true"), expected(String::new()));
        assert_eq!(target("[]"), expected(String::new()));
        assert_eq!(target("{}"), expected(String::new()));
        let too_long = serde_json::to_string(&"a".repeat(MAX_ROLE_CHARS + 1)).unwrap();
        assert_eq!(target(&too_long), expected(String::new()));
        for invalid in ["bad\0role", "bad\u{0001}role", "bad\u{7f}role"] {
            let json = serde_json::to_string(invalid).unwrap();
            assert_eq!(target(&json), expected(String::new()), "{invalid:?}");
        }
        // 缺失 rolePrompt 按空；角色不依赖服务/模型目标，也不受 hasKey 影响。
        let missing = parse_settings_summary(
            r#"{"state":"ok","baseUrl":"https://api.example.com/v1","model":"deepseek-v4-flash","hasKey":false}"#,
        );
        assert_eq!(
            missing,
            SettingsState::Ok {
                base_url: "https://api.example.com/v1".to_string(),
                model: "deepseek-v4-flash".to_string(),
                has_key: false,
                role_prompt: String::new(),
            }
        );
        let role_kept = parse_settings_summary(
            r#"{"state":"ok","baseUrl":"https://api.example.com/v1","model":"deepseek-v4-flash","hasKey":false,"rolePrompt":"保留角色"}"#,
        );
        assert_eq!(
            role_kept,
            SettingsState::Ok {
                base_url: "https://api.example.com/v1".to_string(),
                model: "deepseek-v4-flash".to_string(),
                has_key: false,
                role_prompt: "保留角色".to_string(),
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
                role_prompt: String::new(),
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
            parse_save_settings_response(r#"{"ok":false,"error":"role_too_long"}"#),
            Err(SaveSettingsError::RoleTooLong)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"role_invalid"}"#),
            Err(SaveSettingsError::RoleInvalid)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"storage"}"#),
            Err(SaveSettingsError::Storage)
        );
        assert_eq!(
            parse_save_settings_response(
                r#"{"ok":true,"summary":{"state":"ok","baseUrl":"https://a.example","model":"m","hasKey":true,"rolePrompt":"温和"}}"#
            )
            .unwrap(),
            SettingsState::Ok {
                base_url: "https://a.example".to_string(),
                model: "m".to_string(),
                has_key: true,
                role_prompt: "温和".to_string(),
            }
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
    fn request_body_has_only_model_messages_and_stream_false() {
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
        let body = build_request_body("m", &context, "").unwrap();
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
    }

    #[test]
    fn request_body_puts_optional_system_first_and_omits_empty_role() {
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
        for role in ["", " \t\n\r ", "\u{3000}"] {
            let body = build_request_body("m", &context, role).unwrap();
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            let messages = value["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 3, "{role:?}");
            assert!(messages.iter().all(|message| message["role"] != "system"));
            assert_eq!(messages[0]["role"], "user");
            assert_eq!(messages[0]["content"], "hi");
            assert_eq!(value.as_object().unwrap().len(), 3);
        }

        let body = build_request_body("m", &context, "  温和\n简洁\t助手  ").unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(
            messages[0],
            serde_json::json!({"role": "system", "content": "温和\n简洁\t助手"})
        );
        assert_eq!(
            messages[1],
            serde_json::json!({"role": "user", "content": "hi"})
        );
        assert_eq!(
            messages[2],
            serde_json::json!({"role": "assistant", "content": "yo"})
        );
        assert_eq!(
            messages[3],
            serde_json::json!({"role": "user", "content": "again"})
        );
        assert_eq!(messages.iter().filter(|m| m["role"] == "system").count(), 1);
        assert!(messages.iter().all(|m| m["role"] != "developer"));
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 3);
        assert!(!object.contains_key("system"));
        assert!(!object.contains_key("reasoning_effort"));
        assert!(!object.contains_key("stream_options"));
        assert_eq!(value["stream"], false);
        for message in messages {
            assert_eq!(message.as_object().unwrap().len(), 2);
        }
    }

    #[test]
    fn request_body_role_max_and_context_budget_fit_request_limit() {
        let role = "你".repeat(MAX_ROLE_CHARS);
        let context = vec![
            ContextMessage {
                role: Role::User,
                content: "你".repeat(2000),
            },
            ContextMessage {
                role: Role::Assistant,
                content: "你".repeat(2000),
            },
            ContextMessage {
                role: Role::User,
                content: "你".repeat(2000),
            },
        ];
        let body = build_request_body("m", &context, &role).unwrap();
        assert!(body.len() < MAX_REQUEST_BODY_BYTES);
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(
            messages[0]["content"].as_str().unwrap().chars().count(),
            MAX_ROLE_CHARS
        );
        let context_chars: usize = messages[1..]
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count())
            .sum();
        assert_eq!(context_chars, 6000);

        // 高转义上下文 + 最大角色仍在 64 KiB 内。
        let control_context = vec![
            ContextMessage {
                role: Role::User,
                content: "\0".repeat(2000),
            },
            ContextMessage {
                role: Role::Assistant,
                content: "\0".repeat(2000),
            },
            ContextMessage {
                role: Role::User,
                content: "\0".repeat(2000),
            },
        ];
        let body = build_request_body("m", &control_context, &role).unwrap();
        assert!(body.len() < MAX_REQUEST_BODY_BYTES);

        // 角色计入 64 KiB 总限：同一内容无角色可发，加最大角色后超限。
        let large_context = vec![ContextMessage {
            role: Role::User,
            content: "x".repeat(65_000),
        }];
        assert!(build_request_body("m", &large_context, "").is_ok());
        assert_eq!(
            build_request_body("m", &large_context, &"r".repeat(MAX_ROLE_CHARS)),
            Err(ErrorCode::TooLarge)
        );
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
            "",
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
            ""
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
                ""
            ),
            Err(ErrorCode::TooLarge)
        );
    }

    #[test]
    fn response_parsing_extracts_first_choice_content_only() {
        let body = r#"{"id":"x","choices":[{"message":{"role":"assistant","content":"  hello  "},"finish_reason":"stop"},{"message":{"content":"second"}}],"usage":{}}"#;
        assert_eq!(parse_chat_response(body), Ok("  hello  ".to_string()));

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
