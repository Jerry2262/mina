//! 配置校验、URL/源规范化、端点与请求构造、完整响应与 SSE 事件解析、完成分类和错误码。
//! 只做纯数据转换；不联网、不接触已保存密钥、不记录请求或响应正文。

use serde::{Deserialize, Serialize};
use url::Url;

use super::conversation::{ContextMessage, ErrorCode, PlannedMessage, Role};

pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
pub const DEFAULT_MODEL: &str = "deepseek-flash";
pub const MAX_BASE_URL_CHARS: usize = 2048;
pub const MAX_MODEL_CHARS: usize = 200;
pub const MAX_API_KEY_CHARS: usize = 4096;
pub const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024;
pub const MAX_RESPONSE_BODY_BYTES: usize = 256 * 1024;
/// 流式最终助手内容上限（UTF-8 字节）；与完整响应体上限一致。
pub const MAX_STREAM_CONTENT_BYTES: usize = 256 * 1024;
/// 角色设定上限（Unicode 标量值）。
pub const MAX_ROLE_CHARS: usize = 2000;
/// 个人档案上限（Unicode 标量值）。
pub const MAX_PROFILE_CHARS: usize = 1000;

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

/// 头像：本机内置四选一。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Avatar {
    Sun,
    Moon,
    Leaf,
    Star,
}

impl Avatar {
    pub fn as_str(self) -> &'static str {
        match self {
            Avatar::Sun => "sun",
            Avatar::Moon => "moon",
            Avatar::Leaf => "leaf",
            Avatar::Star => "star",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "sun" => Some(Avatar::Sun),
            "moon" => Some(Avatar::Moon),
            "leaf" => Some(Avatar::Leaf),
            "star" => Some(Avatar::Star),
            _ => None,
        }
    }
}

/// 摘要中的角色视图；不含角色设定全文（仅当前选中角色的设定单独给出）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleSummary {
    pub id: u64,
    pub name: String,
    pub avatar: Avatar,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub service_id: Option<u64>,
    pub configured: bool,
}

/// 摘要中的服务视图；绝不含密钥。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSummary {
    pub id: u64,
    pub base_url: String,
    pub source: String,
    pub has_key: bool,
    pub credential_version: u64,
    pub role_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSummary {
    pub settings_version: u64,
    pub selected_role_id: u64,
    pub roles: Vec<RoleSummary>,
    pub services: Vec<ServiceSummary>,
    pub stream_enabled: bool,
    pub selected_role_prompt: String,
}

impl SettingsSummary {
    /// 文件缺失时的合成默认视图：默认角色 0 未配置，无服务。
    pub fn missing_default() -> Self {
        Self {
            settings_version: 0,
            selected_role_id: 0,
            roles: vec![RoleSummary {
                id: 0,
                name: "mina".to_string(),
                avatar: Avatar::Sun,
                model: DEFAULT_MODEL.to_string(),
                reasoning_effort: None,
                service_id: None,
                configured: false,
            }],
            services: Vec::new(),
            stream_enabled: true,
            selected_role_prompt: String::new(),
        }
    }
}

/// 来自 Kotlin 桥的设置摘要；Ok/Missing 带摘要，Missing 为合成默认摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsState {
    Ok(SettingsSummary),
    Missing(SettingsSummary),
    Unreadable,
    Newer,
}

impl SettingsState {
    pub fn summary(&self) -> Option<&SettingsSummary> {
        match self {
            SettingsState::Ok(summary) | SettingsState::Missing(summary) => Some(summary),
            SettingsState::Unreadable | SettingsState::Newer => None,
        }
    }

    pub fn selected_role(&self) -> Option<&RoleSummary> {
        let summary = self.summary()?;
        summary
            .roles
            .iter()
            .find(|role| role.id == summary.selected_role_id)
    }

    pub fn role(&self, id: u64) -> Option<&RoleSummary> {
        self.summary()?.roles.iter().find(|role| role.id == id)
    }

    pub fn service(&self, id: u64) -> Option<&ServiceSummary> {
        self.summary()?
            .services
            .iter()
            .find(|service| service.id == id)
    }

    pub fn selected_role_id(&self) -> u64 {
        self.summary()
            .map(|summary| summary.selected_role_id)
            .unwrap_or(0)
    }

    pub fn selected_service(&self) -> Option<&ServiceSummary> {
        let role = self.selected_role()?;
        self.service(role.service_id?)
    }

    pub fn is_configured(&self) -> bool {
        self.selected_role().is_some_and(|role| role.configured)
    }

    pub fn stream_enabled(&self) -> bool {
        self.summary()
            .map(|summary| summary.stream_enabled)
            .unwrap_or(true)
    }

    pub fn selected_role_prompt(&self) -> &str {
        self.summary()
            .map(|summary| summary.selected_role_prompt.as_str())
            .unwrap_or("")
    }

    /// 仅当选中角色引用的服务地址+模型为官方目标且档位有效时返回档位。
    pub fn selected_effort(&self) -> Option<ReasoningEffort> {
        let role = self.selected_role()?;
        let service = self.service(role.service_id?)?;
        if is_reasoning_effort_target(&service.base_url, &role.model) {
            role.reasoning_effort
        } else {
            None
        }
    }

    pub fn requires_recheck(&self) -> bool {
        matches!(self, SettingsState::Unreadable)
    }

    pub fn is_newer(&self) -> bool {
        matches!(self, SettingsState::Newer)
    }
}

/// Rust 侧规范化/低级校验错误；Kotlin 的校验为权威。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsError {
    Invalid,
    KeyRequired,
    /// 角色设定超过 2000 字（role_too_long）。
    RoleTooLong,
    /// 角色设定包含不支持的字符（role_invalid）。
    RoleInvalid,
}

/// `saveSettings`/`selectRole` 的错误码（含需要重新核实的 unknown 与状态错误）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveSettingsError {
    Invalid,
    Stale,
    RoleNotFound,
    NameInvalid,
    NameDuplicate,
    ServiceRequired,
    ServiceNotFound,
    ServiceDuplicate,
    KeyRequired,
    RoleTooLong,
    RoleInvalid,
    Storage,
    Unknown,
    Unreadable,
    Newer,
}

/// 保存表单中的服务选择。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceChoice {
    None,
    Existing(u64),
    New {
        base_url: String,
        api_key: Option<String>,
        reuse_from_service_id: Option<u64>,
    },
}

/// UI→controller→Kotlin 的角色保存草稿（设置 v2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleSaveDraft {
    pub role_id: Option<u64>,
    pub name: String,
    pub avatar: Avatar,
    pub role_prompt: String,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub service: ServiceChoice,
    pub update_service_key: Option<(u64, String)>,
    pub stream_enabled: Option<bool>,
    pub expected_settings_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestConfig {
    pub role_id: u64,
    pub service_id: u64,
    pub credential_version: u64,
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

/// 个人档案校验与规范化：裁剪首尾空白 → 全空白清空 → 长度（Unicode 标量）→ 控制字符。
/// 仅允许 LF/CR/制表符作为控制字符；长度错误优先于控制字符错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileError {
    TooLong,
    Invalid,
}

pub fn normalize_profile(input: &str) -> Result<String, ProfileError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > MAX_PROFILE_CHARS {
        return Err(ProfileError::TooLong);
    }
    if trimmed
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ProfileError::Invalid);
    }
    Ok(trimmed.to_string())
}

/// 个人档案读取结果；`ok`/`missing` 映射为空串文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileRead {
    Text(String),
    Unreadable,
    Newer,
}

pub fn parse_profile_read(json: &str) -> ProfileRead {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return ProfileRead::Unreadable;
    };
    let Some(object) = value.as_object() else {
        return ProfileRead::Unreadable;
    };
    let Some(state) = object.get("state").and_then(serde_json::Value::as_str) else {
        return ProfileRead::Unreadable;
    };
    match state {
        "ok" => match object.get("profile") {
            Some(serde_json::Value::String(text)) => ProfileRead::Text(text.clone()),
            None | Some(_) => ProfileRead::Unreadable,
        },
        "missing" => ProfileRead::Text(String::new()),
        "unreadable" => ProfileRead::Unreadable,
        "newer" => ProfileRead::Newer,
        _ => ProfileRead::Unreadable,
    }
}

/// 个人档案保存错误码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveProfileError {
    TooLong,
    Invalid,
    Storage,
    Unknown,
    Unreadable,
    Newer,
}

/// 生成个人档案保存请求 JSON；只含 profile 字段。
pub fn profile_save_request_json(profile: &str) -> String {
    serde_json::json!({"profile": profile}).to_string()
}

/// 解析 `saveProfile` 响应；成功复用设置摘要解析，畸形按存储失败处理。
pub fn parse_profile_save_response(json: &str) -> Result<SettingsState, SaveProfileError> {
    #[derive(Deserialize)]
    struct Raw {
        ok: bool,
        summary: Option<serde_json::Value>,
        error: Option<String>,
    }
    let raw: Raw = serde_json::from_str(json).map_err(|_| SaveProfileError::Storage)?;
    if raw.ok {
        let summary = raw.summary.ok_or(SaveProfileError::Storage)?;
        match summary_from_value(summary) {
            SettingsState::Ok(summary) => Ok(SettingsState::Ok(summary)),
            SettingsState::Missing(summary) => Ok(SettingsState::Missing(summary)),
            SettingsState::Unreadable => Err(SaveProfileError::Unreadable),
            SettingsState::Newer => Err(SaveProfileError::Newer),
        }
    } else {
        Err(match raw.error.as_deref() {
            Some("profile_too_long") => SaveProfileError::TooLong,
            Some("profile_invalid") | Some("invalid") => SaveProfileError::Invalid,
            Some("unknown") => SaveProfileError::Unknown,
            Some("unreadable") => SaveProfileError::Unreadable,
            Some("newer") => SaveProfileError::Newer,
            _ => SaveProfileError::Storage,
        })
    }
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

/// 角色名规范化：裁剪首尾空白，1–20 个 Unicode 标量；拒绝控制符（含换行）与双向控制符。
pub fn normalize_role_name(input: &str) -> Result<String, SaveSettingsError> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 20 {
        return Err(SaveSettingsError::NameInvalid);
    }
    if trimmed.chars().any(|ch| {
        ch.is_control()
            || matches!(
                ch,
                '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{061C}'
                    | '\u{2028}'
                    | '\u{2029}'
            )
    }) {
        return Err(SaveSettingsError::NameInvalid);
    }
    Ok(trimmed.to_string())
}

fn normalize_optional_key(input: Option<&str>) -> Result<Option<String>, SaveSettingsError> {
    let Some(raw) = input else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    normalize_api_key(trimmed)
        .map(Some)
        .map_err(|_| SaveSettingsError::Invalid)
}

/// Rust 保存前预校验并生成设置 v2 保存请求 JSON（§3.2）。
/// 校验顺序：状态/版本 → 目标角色 → 名称 → 头像 → 服务/Key → 模型 → 思考强度 → 流式 → 角色设定。
pub fn save_role_request_json(
    current: &SettingsState,
    draft: &RoleSaveDraft,
) -> Result<String, SaveSettingsError> {
    let summary = match current {
        SettingsState::Ok(summary) | SettingsState::Missing(summary) => summary,
        SettingsState::Unreadable => return Err(SaveSettingsError::Unreadable),
        SettingsState::Newer => return Err(SaveSettingsError::Newer),
    };
    if draft.expected_settings_version != summary.settings_version {
        return Err(SaveSettingsError::Stale);
    }
    let target_role = match draft.role_id {
        Some(id) => {
            let role = summary
                .roles
                .iter()
                .find(|role| role.id == id)
                .ok_or(SaveSettingsError::RoleNotFound)?;
            if summary.selected_role_id != id {
                return Err(SaveSettingsError::RoleNotFound);
            }
            Some(role)
        }
        None => None,
    };
    let name = normalize_role_name(&draft.name)?;
    if summary
        .roles
        .iter()
        .any(|role| Some(role.id) != draft.role_id && role.name == name)
    {
        return Err(SaveSettingsError::NameDuplicate);
    }

    let current_service_id = target_role.and_then(|role| role.service_id);
    let (service_request, chosen_base_url) = match &draft.service {
        ServiceChoice::None => {
            if draft.role_id != Some(0) || current_service_id.is_some() {
                return Err(SaveSettingsError::ServiceRequired);
            }
            (ServiceRequest::None, None)
        }
        ServiceChoice::Existing(service_id) => {
            let service = summary
                .services
                .iter()
                .find(|service| service.id == *service_id)
                .ok_or(SaveSettingsError::ServiceNotFound)?;
            (
                ServiceRequest::Existing {
                    service_id: *service_id,
                },
                Some(service.base_url.clone()),
            )
        }
        ServiceChoice::New {
            base_url,
            api_key,
            reuse_from_service_id,
        } => {
            let base_url = normalize_base_url(base_url).map_err(|_| SaveSettingsError::Invalid)?;
            if summary
                .services
                .iter()
                .any(|service| service.base_url == base_url)
            {
                return Err(SaveSettingsError::ServiceDuplicate);
            }
            let api_key = normalize_optional_key(api_key.as_deref())?;
            let reuse = if api_key.is_none() {
                match reuse_from_service_id {
                    Some(service_id) => {
                        let service = summary
                            .services
                            .iter()
                            .find(|service| service.id == *service_id)
                            .ok_or(SaveSettingsError::KeyRequired)?;
                        let source =
                            origin_of(&base_url).map_err(|_| SaveSettingsError::Invalid)?;
                        if service.source != source {
                            return Err(SaveSettingsError::KeyRequired);
                        }
                        Some(*service_id)
                    }
                    None => None,
                }
            } else {
                None
            };
            if api_key.is_none() && reuse.is_none() {
                return Err(SaveSettingsError::KeyRequired);
            }
            (
                ServiceRequest::New {
                    base_url: base_url.clone(),
                    api_key: api_key.clone(),
                    reuse_from_service_id: reuse,
                },
                Some(base_url),
            )
        }
    };

    let update_service_key = match &draft.update_service_key {
        Some((service_id, raw_key)) => {
            if !summary
                .services
                .iter()
                .any(|service| service.id == *service_id)
            {
                return Err(SaveSettingsError::ServiceNotFound);
            }
            let trimmed = raw_key.trim();
            if trimmed.is_empty() {
                return Err(SaveSettingsError::KeyRequired);
            }
            let api_key = normalize_api_key(trimmed).map_err(|_| SaveSettingsError::Invalid)?;
            Some(UpdateServiceKeyRequest {
                service_id: *service_id,
                api_key,
            })
        }
        None => None,
    };

    let model = normalize_model(&draft.model).map_err(|_| SaveSettingsError::Invalid)?;
    let target = chosen_base_url
        .as_deref()
        .is_some_and(|base_url| is_reasoning_effort_target(base_url, &model));
    if draft.reasoning_effort.is_some() && !target {
        return Err(SaveSettingsError::Invalid);
    }
    let role_prompt = normalize_role_prompt(&draft.role_prompt).map_err(|error| match error {
        SettingsError::RoleTooLong => SaveSettingsError::RoleTooLong,
        SettingsError::RoleInvalid => SaveSettingsError::RoleInvalid,
        _ => SaveSettingsError::Invalid,
    })?;
    #[derive(Serialize)]
    struct SaveRequest<'a> {
        #[serde(rename = "settingsVersion")]
        settings_version: u64,
        role: RoleRequest<'a>,
        #[serde(rename = "updateServiceKey", skip_serializing_if = "Option::is_none")]
        update_service_key: Option<UpdateServiceKeyRequest>,
        #[serde(rename = "streamEnabled", skip_serializing_if = "Option::is_none")]
        stream_enabled: Option<bool>,
    }
    #[derive(Serialize)]
    struct RoleRequest<'a> {
        id: Option<u64>,
        name: &'a str,
        avatar: &'a str,
        #[serde(rename = "rolePrompt")]
        role_prompt: &'a str,
        model: &'a str,
        #[serde(rename = "reasoningEffort")]
        reasoning_effort: Option<&'a str>,
        service: ServiceRequest,
    }
    #[derive(Serialize)]
    #[serde(tag = "mode", rename_all = "lowercase")]
    enum ServiceRequest {
        None,
        Existing {
            #[serde(rename = "serviceId")]
            service_id: u64,
        },
        New {
            #[serde(rename = "baseUrl")]
            base_url: String,
            #[serde(rename = "apiKey")]
            api_key: Option<String>,
            #[serde(rename = "reuseFromServiceId")]
            reuse_from_service_id: Option<u64>,
        },
    }
    #[derive(Serialize)]
    struct UpdateServiceKeyRequest {
        #[serde(rename = "serviceId")]
        service_id: u64,
        #[serde(rename = "apiKey")]
        api_key: String,
    }
    let request = SaveRequest {
        settings_version: draft.expected_settings_version,
        role: RoleRequest {
            id: draft.role_id,
            name: &name,
            avatar: draft.avatar.as_str(),
            role_prompt: &role_prompt,
            model: &model,
            reasoning_effort: draft.reasoning_effort.map(ReasoningEffort::as_str),
            service: service_request,
        },
        update_service_key,
        stream_enabled: draft.stream_enabled,
    };
    serde_json::to_string(&request).map_err(|_| SaveSettingsError::Invalid)
}

/// 解析 `settingsSummary`/`recheckSettings` 的摘要 JSON；畸形或缺字段按不可读处理。
pub fn parse_settings_summary(json: &str) -> SettingsState {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(value) => summary_from_value(value),
        Err(_) => SettingsState::Unreadable,
    }
}

/// 解析 `saveSettings`/`selectRole` 的 JSON 响应；畸形响应按存储失败处理。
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
            SettingsState::Ok(summary) => Ok(SettingsState::Ok(summary)),
            SettingsState::Missing(summary) => Ok(SettingsState::Missing(summary)),
            SettingsState::Unreadable => Err(SaveSettingsError::Unreadable),
            SettingsState::Newer => Err(SaveSettingsError::Newer),
        }
    } else {
        Err(save_settings_error_from_wire(raw.error.as_deref()))
    }
}

fn save_settings_error_from_wire(code: Option<&str>) -> SaveSettingsError {
    match code {
        Some("invalid") => SaveSettingsError::Invalid,
        Some("stale") => SaveSettingsError::Stale,
        Some("role_not_found") => SaveSettingsError::RoleNotFound,
        Some("name_invalid") => SaveSettingsError::NameInvalid,
        Some("name_duplicate") => SaveSettingsError::NameDuplicate,
        Some("service_required") => SaveSettingsError::ServiceRequired,
        Some("service_not_found") => SaveSettingsError::ServiceNotFound,
        Some("service_duplicate") => SaveSettingsError::ServiceDuplicate,
        Some("key_required") => SaveSettingsError::KeyRequired,
        Some("role_too_long") => SaveSettingsError::RoleTooLong,
        Some("role_invalid") => SaveSettingsError::RoleInvalid,
        Some("unknown") => SaveSettingsError::Unknown,
        Some("unreadable") => SaveSettingsError::Unreadable,
        Some("newer") => SaveSettingsError::Newer,
        _ => SaveSettingsError::Storage,
    }
}

fn summary_from_value(value: serde_json::Value) -> SettingsState {
    #[derive(Deserialize)]
    struct RawSummary {
        state: String,
        #[serde(rename = "settingsVersion")]
        settings_version: Option<u64>,
        #[serde(rename = "selectedRoleId")]
        selected_role_id: Option<u64>,
        #[serde(rename = "streamEnabled")]
        stream_enabled: Option<bool>,
        #[serde(rename = "selectedRolePrompt")]
        selected_role_prompt: Option<String>,
        roles: Option<Vec<RawRole>>,
        services: Option<Vec<RawService>>,
    }
    #[derive(Deserialize)]
    struct RawRole {
        id: u64,
        name: String,
        avatar: String,
        model: String,
        #[serde(rename = "reasoningEffort")]
        reasoning_effort: Option<String>,
        #[serde(rename = "serviceId")]
        service_id: Option<u64>,
    }
    #[derive(Deserialize)]
    struct RawService {
        id: u64,
        #[serde(rename = "baseUrl")]
        base_url: String,
        source: Option<String>,
        #[serde(rename = "hasKey")]
        has_key: bool,
        #[serde(rename = "credentialVersion")]
        credential_version: Option<u64>,
    }

    let Ok(raw) = serde_json::from_value::<RawSummary>(value) else {
        return SettingsState::Unreadable;
    };
    match raw.state.as_str() {
        "missing" => SettingsState::Missing(SettingsSummary::missing_default()),
        "unreadable" => SettingsState::Unreadable,
        "newer" => SettingsState::Newer,
        "ok" => {
            let (Some(selected_role_id), Some(raw_roles), Some(raw_services)) =
                (raw.selected_role_id, raw.roles, raw.services)
            else {
                return SettingsState::Unreadable;
            };
            let settings_version = raw.settings_version.unwrap_or(0);
            let mut services: Vec<ServiceSummary> = Vec::with_capacity(raw_services.len());
            for raw_service in raw_services {
                if services.iter().any(|service| service.id == raw_service.id) {
                    return SettingsState::Unreadable;
                }
                let Ok(base_url) = normalize_base_url(&raw_service.base_url) else {
                    return SettingsState::Unreadable;
                };
                let Ok(source) = origin_of(&base_url) else {
                    return SettingsState::Unreadable;
                };
                if let Some(raw_source) = raw_service.source.as_deref() {
                    if raw_source != source {
                        return SettingsState::Unreadable;
                    }
                }
                let credential_version = raw_service.credential_version.unwrap_or(1);
                if credential_version < 1 {
                    return SettingsState::Unreadable;
                }
                if services.iter().any(|service| service.base_url == base_url) {
                    return SettingsState::Unreadable;
                }
                services.push(ServiceSummary {
                    id: raw_service.id,
                    base_url,
                    source,
                    has_key: raw_service.has_key,
                    credential_version,
                    role_count: 0,
                });
            }
            let mut roles: Vec<RoleSummary> = Vec::with_capacity(raw_roles.len());
            for raw_role in raw_roles {
                if roles.iter().any(|role| role.id == raw_role.id) {
                    return SettingsState::Unreadable;
                }
                let Ok(name) = normalize_role_name(&raw_role.name) else {
                    return SettingsState::Unreadable;
                };
                if roles.iter().any(|role| role.name == name) {
                    return SettingsState::Unreadable;
                }
                let Some(avatar) = Avatar::parse(&raw_role.avatar) else {
                    return SettingsState::Unreadable;
                };
                let Ok(model) = normalize_model(&raw_role.model) else {
                    return SettingsState::Unreadable;
                };
                let service = match raw_role.service_id {
                    Some(id) => match services.iter().find(|service| service.id == id) {
                        Some(service) => Some(service),
                        None => return SettingsState::Unreadable,
                    },
                    None if raw_role.id == 0 => None,
                    None => return SettingsState::Unreadable,
                };
                let Some(service) = service else {
                    if raw_role.reasoning_effort.is_some() {
                        return SettingsState::Unreadable;
                    }
                    roles.push(RoleSummary {
                        id: raw_role.id,
                        name,
                        avatar,
                        model,
                        reasoning_effort: None,
                        service_id: None,
                        configured: false,
                    });
                    continue;
                };
                let service_id = Some(service.id);
                let service_base = service.base_url.clone();
                let service_has_key = service.has_key;
                let reasoning_effort = match raw_role.reasoning_effort.as_deref() {
                    None => None,
                    Some(value) => {
                        if !is_reasoning_effort_target(&service_base, &model) {
                            return SettingsState::Unreadable;
                        }
                        let Some(effort) = ReasoningEffort::parse(value) else {
                            return SettingsState::Unreadable;
                        };
                        Some(effort)
                    }
                };
                roles.push(RoleSummary {
                    id: raw_role.id,
                    name,
                    avatar,
                    model,
                    reasoning_effort,
                    service_id,
                    configured: service_has_key,
                });
            }
            if roles.is_empty()
                || !roles.iter().any(|role| role.id == 0)
                || !roles.iter().any(|role| role.id == selected_role_id)
            {
                return SettingsState::Unreadable;
            }
            for service in &mut services {
                service.role_count = roles
                    .iter()
                    .filter(|role| role.service_id == Some(service.id))
                    .count() as u32;
            }
            let selected_role_prompt = match raw.selected_role_prompt.as_deref() {
                None => String::new(),
                Some(text) => match normalize_role_prompt(text) {
                    Ok(text) => text,
                    Err(_) => return SettingsState::Unreadable,
                },
            };
            SettingsState::Ok(SettingsSummary {
                settings_version,
                selected_role_id,
                roles,
                services,
                stream_enabled: raw.stream_enabled.unwrap_or(true),
                selected_role_prompt,
            })
        }
        _ => SettingsState::Unreadable,
    }
}

/// 构造锁定角色/服务/凭据版本对应的端点与请求配置。
pub fn prepare_request_config(
    role_id: u64,
    service_id: u64,
    credential_version: u64,
    base_url: &str,
    model: &str,
) -> Result<RequestConfig, SettingsError> {
    let base_url = normalize_base_url(base_url)?;
    let model = normalize_model(model)?;
    let endpoint_url = format!("{base_url}/chat/completions");
    Ok(RequestConfig {
        role_id,
        service_id,
        credential_version,
        base_url,
        model,
        endpoint_url,
    })
}

/// 只带档案的既有入口。档案按保存规则裁剪，空档案不产生消息。
pub fn build_request_body(
    base_url: &str,
    model: &str,
    context: &[ContextMessage],
    stream: bool,
    reasoning_effort: Option<ReasoningEffort>,
    role_prompt: &str,
    profile: Option<&str>,
) -> Result<String, ErrorCode> {
    encode_request(
        base_url,
        model,
        context.iter().map(|m| (m.role, m.content.as_str())),
        stream,
        reasoning_effort,
        role_prompt,
        profile.into_iter().map(str::trim),
    )
}

/// #32 直接接收同一次选取的 selected 和 references()。参考块依次为档案、
/// 记忆、相关历史；保留块内原文（包括结尾空白），不序列化轮次号或选取元数据。
pub fn build_request_body_with_references(
    base_url: &str,
    model: &str,
    selected: &[PlannedMessage],
    stream: bool,
    reasoning_effort: Option<ReasoningEffort>,
    role_prompt: &str,
    references: impl IntoIterator<Item = String>,
) -> Result<String, ErrorCode> {
    let blocks: Vec<_> = references.into_iter().collect();
    encode_request(
        base_url,
        model,
        selected.iter().map(|m| (m.role, m.content.as_str())),
        stream,
        reasoning_effort,
        role_prompt,
        blocks.iter().map(String::as_str),
    )
}

fn encode_request<'a>(
    base_url: &str,
    model: &str,
    context: impl Iterator<Item = (Role, &'a str)>,
    stream: bool,
    reasoning_effort: Option<ReasoningEffort>,
    role_prompt: &'a str,
    references: impl Iterator<Item = &'a str>,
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
    let messages = std::iter::once(role_prompt.trim())
        .chain(references)
        .filter(|text| !text.trim().is_empty())
        .map(|content| BodyMessage {
            role: "system",
            content,
        })
        .chain(context.map(|(role, content)| BodyMessage {
            role: role.as_str(),
            content,
        }))
        .collect();
    let body = Body {
        model,
        messages,
        stream,
        reasoning_effort,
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

    fn planned(role: Role, content: &str, turn_number: u64) -> PlannedMessage {
        PlannedMessage {
            role,
            content: content.to_owned(),
            turn_number,
        }
    }

    #[test]
    fn references_preserve_wire_order_text_and_only_standard_fields() {
        let profile = "共享档案\n第二行";
        let memory = "标题：茶\n迁移归属：甲 → 乙 更正并转交\n正文：\"茶\"\\🍵\t ";
        let history = "【相关历史】\n第 2 轮\n你（user）：旧问题\n助手（assistant）：旧回答\r\n";
        let recent = [
            planned(Role::User, "近期", 123456),
            planned(Role::Assistant, "回复\u{0}", 123456),
            planned(Role::User, "  本次输入\n", 123457),
        ];
        for stream in [true, false] {
            let body = build_request_body_with_references(
                DEFAULT_BASE_URL,
                DEFAULT_MODEL,
                &recent,
                stream,
                Some(ReasoningEffort::High),
                "  角色设定  ",
                [profile, memory, history].map(str::to_owned),
            )
            .unwrap();
            let actual: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                actual,
                serde_json::json!({
                    "model": DEFAULT_MODEL, "stream": stream, "reasoning_effort": "high",
                    "messages": [
                        {"role": "system", "content": "角色设定"},
                        {"role": "system", "content": profile},
                        {"role": "system", "content": memory},
                        {"role": "system", "content": history},
                        {"role": "user", "content": "近期"},
                        {"role": "assistant", "content": "回复\u{0}"},
                        {"role": "user", "content": "  本次输入\n"}
                    ]
                })
            );
        }
    }

    #[test]
    fn references_are_independent_of_role_and_empty_sources() {
        let current = [planned(Role::User, "问", 1)];
        for blocks in [vec![], vec!["".into(), "\n \t".into()], vec!["记忆".into()]] {
            let has_memory = blocks.len() == 1;
            let body = build_request_body_with_references(
                "https://custom.example",
                DEFAULT_MODEL,
                &current,
                true,
                Some(ReasoningEffort::Max),
                " \n",
                blocks,
            )
            .unwrap();
            let actual: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert!(actual.get("reasoning_effort").is_none());
            let mut expected = vec![];
            if has_memory {
                expected.push(serde_json::json!({"role":"system","content":"记忆"}));
            }
            expected.push(serde_json::json!({"role":"user","content":"问"}));
            assert_eq!(actual["messages"].as_array().unwrap(), &expected);
        }
    }

    #[test]
    fn many_short_turns_can_hit_byte_limit_even_with_scalar_budget_left() {
        // 短轮次的 JSON 结构开销与控制字符转义也必须计入最终字节数。
        let mut messages = Vec::new();
        for n in 1..=900 {
            messages.push(planned(Role::User, "a", n));
            messages.push(planned(Role::Assistant, "b", n));
        }
        messages.push(planned(Role::User, "c", 901));
        let build = |selected: &[PlannedMessage]| {
            build_request_body_with_references(
                DEFAULT_BASE_URL,
                DEFAULT_MODEL,
                selected,
                false,
                None,
                "角色",
                ["档案".into(), "记忆🍵".into(), "【相关历史】".into()],
            )
        };
        let gap = MAX_REQUEST_BODY_BYTES - build(&messages).unwrap().len();
        let current = &mut messages.last_mut().unwrap().content;
        current.push_str(&"\0".repeat(gap / 6));
        current.push_str(&"x".repeat(gap % 6));
        assert!(current.chars().count() < super::super::conversation::MAX_USER_TEXT_CHARS);
        let exact = build(&messages).unwrap();
        assert_eq!(exact.len(), MAX_REQUEST_BODY_BYTES);
        messages.last_mut().unwrap().content.push('x');
        assert_eq!(build(&messages), Err(ErrorCode::TooLarge));
    }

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
        let config =
            prepare_request_config(0, 1, 1, "https://example.com/v1/", "deepseek-flash").unwrap();
        assert_eq!(config.base_url, "https://example.com/v1");
        assert_eq!(
            config.endpoint_url,
            "https://example.com/v1/chat/completions"
        );
        assert_eq!(config.model, "deepseek-flash");
        assert_eq!(config.role_id, 0);
        assert_eq!(config.service_id, 1);
        assert_eq!(config.credential_version, 1);

        let config = prepare_request_config(2, 3, 4, "https://example.com", "m").unwrap();
        assert_eq!(config.endpoint_url, "https://example.com/chat/completions");
        assert_eq!(config.role_id, 2);
        assert_eq!(config.service_id, 3);
        assert_eq!(config.credential_version, 4);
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
        let body = build_request_body("https://a.example/v1", "m", &context, false, None, "", None)
            .unwrap();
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
        // 流式请求保留 stream:true；非目标默认配置不带档位。
        let streaming =
            build_request_body("https://a.example/v1", "m", &context, true, None, "", None)
                .unwrap();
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

        // 目标配置 + 非默认档位：流式/非流式均追加顶层 reasoning_effort，字段集合保持最小。
        for (effort, wire) in [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ] {
            for stream in [false, true] {
                let body = build_request_body(
                    "https://API.DeepSeek.COM:443/",
                    "deepseek-flash",
                    &context,
                    stream,
                    Some(effort),
                    "",
                    None,
                )
                .unwrap();
                let value: serde_json::Value = serde_json::from_str(&body).unwrap();
                let object = value.as_object().unwrap();
                assert_eq!(object.len(), 4);
                assert_eq!(value["model"], "deepseek-flash");
                assert_eq!(value["stream"], stream);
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
        }

        // 目标配置默认档位：流式/非流式均省略 reasoning_effort。
        for stream in [false, true] {
            let default_target = build_request_body(
                "https://api.deepseek.com",
                "deepseek-flash",
                &context,
                stream,
                None,
                "",
                None,
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_str(&default_target).unwrap();
            assert!(!value.as_object().unwrap().contains_key("reasoning_effort"));
            assert_eq!(value["stream"], stream);
        }

        // 非目标配置即使调用方传入档位也不发送 reasoning_effort。
        for (base, model) in [
            ("https://api.deepseek.com/v1", "deepseek-flash"),
            ("https://api.deepseek.com", "deepseek-v4-flash"),
            ("https://api.deepseek.com", "deepseek-v4-pro"),
            ("https://proxy.example/v1", "deepseek-flash"),
            ("http://api.deepseek.com", "deepseek-flash"),
        ] {
            for stream in [false, true] {
                let body = build_request_body(
                    base,
                    model,
                    &context,
                    stream,
                    Some(ReasoningEffort::Max),
                    "",
                    None,
                )
                .unwrap();
                let value: serde_json::Value = serde_json::from_str(&body).unwrap();
                let object = value.as_object().unwrap();
                assert_eq!(object.len(), 3, "{base} / {model}");
                assert!(!object.contains_key("reasoning_effort"), "{base} / {model}");
                assert!(!object.contains_key("system"));
                assert_eq!(value["stream"], stream);
            }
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
            false,
            None,
            "",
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
            true,
            None,
            "",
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
                true,
                None,
                "",
                None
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
            let body = build_request_body(
                "https://a.example/v1",
                "m",
                &context,
                false,
                None,
                role,
                None,
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            let messages = value["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 3, "{role:?}");
            assert!(messages.iter().all(|message| message["role"] != "system"));
            assert_eq!(messages[0]["role"], "user");
            assert_eq!(messages[0]["content"], "hi");
            assert_eq!(value.as_object().unwrap().len(), 3);
        }

        let body = build_request_body(
            "https://a.example/v1",
            "m",
            &context,
            false,
            None,
            "  温和\n简洁\t助手  ",
            None,
        )
        .unwrap();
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
    fn request_body_combines_system_stream_and_reasoning_effort_matrix() {
        let context = vec![ContextMessage {
            role: Role::User,
            content: "hi".to_string(),
        }];
        let role = "  温和\n简洁  ";
        for stream in [false, true] {
            // 目标默认档位：system 首位，stream 保持，reasoning_effort 省略。
            let body = build_request_body(
                "https://api.deepseek.com",
                "deepseek-flash",
                &context,
                stream,
                None,
                role,
                None,
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            let messages = value["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 2);
            assert_eq!(
                messages[0],
                serde_json::json!({"role": "system", "content": "温和\n简洁"})
            );
            assert_eq!(
                messages[1],
                serde_json::json!({"role": "user", "content": "hi"})
            );
            let object = value.as_object().unwrap();
            assert_eq!(object.len(), 3);
            assert_eq!(value["stream"], stream);
            assert!(!object.contains_key("reasoning_effort"));
            assert!(!object.contains_key("system"));
            assert!(!object.contains_key("developer"));
            assert!(!object.contains_key("stream_options"));

            for (effort, wire) in [
                (ReasoningEffort::Low, "low"),
                (ReasoningEffort::High, "high"),
                (ReasoningEffort::Max, "max"),
            ] {
                let body = build_request_body(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    &context,
                    stream,
                    Some(effort),
                    role,
                    None,
                )
                .unwrap();
                let value: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert_eq!(value["messages"][0]["role"], "system");
                assert_eq!(value["messages"][0]["content"], "温和\n简洁");
                assert_eq!(value["messages"][1]["role"], "user");
                assert_eq!(value["stream"], stream);
                assert_eq!(value["reasoning_effort"], wire);
                assert_eq!(value.as_object().unwrap().len(), 4);
            }

            // 非目标配置：system 保留，reasoning_effort 省略，stream 保持。
            for (base, model) in [
                ("https://api.deepseek.com/v1", "deepseek-flash"),
                ("https://api.deepseek.com", "deepseek-v4-flash"),
                ("https://proxy.example/v1", "deepseek-flash"),
            ] {
                let body = build_request_body(
                    base,
                    model,
                    &context,
                    stream,
                    Some(ReasoningEffort::Max),
                    role,
                    None,
                )
                .unwrap();
                let value: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert_eq!(value["messages"][0]["role"], "system");
                let object = value.as_object().unwrap();
                assert_eq!(object.len(), 3, "{base} / {model}");
                assert_eq!(value["stream"], stream);
                assert!(!object.contains_key("reasoning_effort"));
            }
        }

        // 空/全空白角色省略 system，即使 stream/档位启用也不出现空 system。
        for role in ["", " \t\n", "\u{3000}"] {
            for stream in [false, true] {
                let body = build_request_body(
                    "https://api.deepseek.com",
                    "deepseek-flash",
                    &context,
                    stream,
                    Some(ReasoningEffort::High),
                    role,
                    None,
                )
                .unwrap();
                let value: serde_json::Value = serde_json::from_str(&body).unwrap();
                let messages = value["messages"].as_array().unwrap();
                assert_eq!(messages.len(), 1, "{role:?}");
                assert!(messages.iter().all(|m| m["role"] != "system"));
                assert_eq!(value["stream"], stream);
                assert_eq!(value["reasoning_effort"], "high");
                assert_eq!(value.as_object().unwrap().len(), 4);
            }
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
        let body = build_request_body(
            "https://api.deepseek.com",
            "deepseek-flash",
            &context,
            true,
            Some(ReasoningEffort::High),
            &role,
            None,
        )
        .unwrap();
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
        assert_eq!(value["stream"], true);
        assert_eq!(value["reasoning_effort"], "high");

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
        let body = build_request_body(
            "https://api.deepseek.com",
            "deepseek-flash",
            &control_context,
            true,
            None,
            &role,
            None,
        )
        .unwrap();
        assert!(body.len() < MAX_REQUEST_BODY_BYTES);

        // 角色计入 64 KiB 总限：同一内容无角色可发，加最大角色后超限。
        let large_context = vec![ContextMessage {
            role: Role::User,
            content: "x".repeat(65_000),
        }];
        assert!(build_request_body(
            "https://a.example/v1",
            "m",
            &large_context,
            true,
            None,
            "",
            None
        )
        .is_ok());
        assert_eq!(
            build_request_body(
                "https://a.example/v1",
                "m",
                &large_context,
                true,
                None,
                &"r".repeat(MAX_ROLE_CHARS),
                None
            ),
            Err(ErrorCode::TooLarge)
        );
    }
}

#[cfg(test)]
mod role_settings_tests {
    use super::*;

    fn summary_selected_1() -> SettingsState {
        parse_settings_summary(
            r#"{"state":"ok","settingsVersion":3,"selectedRoleId":1,"streamEnabled":true,"selectedRolePrompt":"温和","roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","reasoningEffort":null,"serviceId":null},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","reasoningEffort":"high","serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":2,"roleCount":1}]}"#,
        )
    }

    fn summary_selected_0_unconfigured() -> SettingsState {
        parse_settings_summary(
            r#"{"state":"ok","settingsVersion":3,"selectedRoleId":0,"streamEnabled":false,"selectedRolePrompt":"","roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","reasoningEffort":null,"serviceId":null},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","reasoningEffort":"high","serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":2}]}"#,
        )
    }

    fn base_draft() -> RoleSaveDraft {
        RoleSaveDraft {
            role_id: Some(1),
            name: "阿禾".to_string(),
            avatar: Avatar::Moon,
            role_prompt: String::new(),
            model: "deepseek-flash".to_string(),
            reasoning_effort: Some(ReasoningEffort::High),
            service: ServiceChoice::Existing(1),
            update_service_key: None,
            stream_enabled: None,
            expected_settings_version: 3,
        }
    }

    #[test]
    fn role_name_vectors_match_kotlin_rules() {
        assert_eq!(normalize_role_name(" 阿禾 "), Ok("阿禾".to_string()));
        let max = "角".repeat(20);
        assert_eq!(normalize_role_name(&max), Ok(max.clone()));
        assert_eq!(
            normalize_role_name(&"角".repeat(21)),
            Err(SaveSettingsError::NameInvalid)
        );
        for invalid in [
            "",
            "  \t\n ",
            "a\nb",
            "a\rb",
            "a\tb",
            "a\u{0007}b",
            "a\u{0085}b",
            "a\u{2028}b",
            "a\u{2029}b",
            "a\u{202A}b",
            "a\u{202E}b",
            "a\u{2066}b",
            "a\u{2069}b",
            "a\u{200E}b",
            "a\u{200F}b",
            "a\u{061C}b",
        ] {
            assert_eq!(
                normalize_role_name(invalid),
                Err(SaveSettingsError::NameInvalid),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn summary_v2_parses_fields_helpers_and_defaults() {
        let state = summary_selected_1();
        assert!(!state.requires_recheck());
        assert!(!state.is_newer());
        assert_eq!(state.selected_role_id(), 1);
        assert_eq!(state.selected_role().unwrap().name, "阿禾");
        assert_eq!(state.role(0).unwrap().name, "mina");
        assert_eq!(state.service(1).unwrap().credential_version, 2);
        assert_eq!(state.service(1).unwrap().role_count, 1);
        assert!(state.role(1).unwrap().configured);
        assert!(!state.role(0).unwrap().configured);
        assert!(state.is_configured());
        assert!(state.stream_enabled());
        assert_eq!(state.selected_role_prompt(), "温和");
        assert_eq!(state.selected_effort(), Some(ReasoningEffort::High));

        let minimal = parse_settings_summary(
            r#"{"state":"ok","selectedRoleId":0,"roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com/","hasKey":true}]}"#,
        );
        let SettingsState::Ok(minimal) = minimal else {
            panic!("expected ok summary");
        };
        assert_eq!(minimal.settings_version, 0);
        assert!(minimal.stream_enabled);
        assert_eq!(minimal.selected_role_prompt, "");
        assert_eq!(minimal.roles[0].reasoning_effort, None);
        assert_eq!(minimal.services[0].source, "https://api.deepseek.com");
        assert_eq!(minimal.services[0].credential_version, 1);
        assert!(minimal.roles[0].configured);

        let missing = parse_settings_summary(r#"{"state":"missing"}"#);
        let SettingsState::Missing(summary) = missing else {
            panic!("expected synthetic missing summary");
        };
        assert_eq!(summary.settings_version, 0);
        assert_eq!(summary.selected_role_id, 0);
        assert_eq!(summary.roles.len(), 1);
        assert_eq!(summary.roles[0].id, 0);
        assert_eq!(summary.roles[0].name, "mina");
        assert_eq!(summary.roles[0].avatar, Avatar::Sun);
        assert_eq!(summary.roles[0].model, DEFAULT_MODEL);
        assert!(summary.services.is_empty());
        assert!(summary.stream_enabled);
        assert!(parse_settings_summary(r#"{"state":"unreadable"}"#).requires_recheck());
        assert!(parse_settings_summary(r#"{"state":"newer"}"#).is_newer());
    }

    #[test]
    fn summary_v2_strictness_rejects_bad_shapes() {
        let base = r#"{"state":"ok","settingsVersion":1,"selectedRoleId":0,"streamEnabled":true,"selectedRolePrompt":"","roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","reasoningEffort":null,"serviceId":null},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","reasoningEffort":null,"serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":1}]}"#;
        assert!(matches!(parse_settings_summary(base), SettingsState::Ok(_)));
        let long_prompt = format!(
            "\"selectedRolePrompt\":\"{}\"",
            "长".repeat(MAX_ROLE_CHARS + 1)
        );
        let replacements = [
            ("\"reasoningEffort\":null", "\"reasoningEffort\":\"high\""),
            ("\"reasoningEffort\":null", "\"reasoningEffort\":\"low\""),
            ("\"serviceId\":1}", "\"serviceId\":null}"),
            ("\"credentialVersion\":1", "\"credentialVersion\":0"),
            ("https://api.deepseek.com", "http://api.deepseek.com"),
            (
                "\"source\":\"https://api.deepseek.com\"",
                "\"source\":\"https://other.example\"",
            ),
            ("\"avatar\":\"moon\"", "\"avatar\":\"unknown\""),
            ("\"name\":\"阿禾\"", "\"name\":\"mina\""),
            ("\"name\":\"阿禾\"", "\"name\":\"阿\\u{2028}禾\""),
            ("\"selectedRoleId\":0", "\"selectedRoleId\":9"),
            ("\"selectedRolePrompt\":\"\"", long_prompt.as_str()),
        ];
        for (from, to) in replacements {
            let bad = base.replacen(from, to, 1);
            assert!(
                matches!(parse_settings_summary(&bad), SettingsState::Unreadable),
                "expected unreadable after replacing {from:?} with {to:?}"
            );
        }
        let no_default = base.replacen(
            r#"{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","reasoningEffort":null,"serviceId":null},"#,
            "",
            1,
        );
        assert!(matches!(
            parse_settings_summary(&no_default),
            SettingsState::Unreadable
        ));
        let duplicate_service = base.replacen(
            r#","services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":1}]"#,
            r#","services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":1},{"id":2,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":1}]"#,
            1,
        );
        assert!(matches!(
            parse_settings_summary(&duplicate_service),
            SettingsState::Unreadable
        ));
    }

    #[test]
    fn save_role_json_create_edit_and_service_variants() {
        let current = summary_selected_1();
        let mut created = base_draft();
        created.role_id = None;
        created.name = " 小满 ".to_string();
        created.avatar = Avatar::Star;
        created.role_prompt = "  新设定  ".to_string();
        created.stream_enabled = Some(true);
        let json = save_role_request_json(&current, &created).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["settingsVersion"], 3);
        assert!(value["role"]["id"].is_null());
        assert_eq!(value["role"]["name"], "小满");
        assert_eq!(value["role"]["avatar"], "star");
        assert_eq!(value["role"]["rolePrompt"], "新设定");
        assert_eq!(value["role"]["model"], "deepseek-flash");
        assert_eq!(value["role"]["reasoningEffort"], "high");
        assert_eq!(value["role"]["service"]["mode"], "existing");
        assert_eq!(value["role"]["service"]["serviceId"], 1);
        assert_eq!(value["streamEnabled"], true);
        assert!(value.get("updateServiceKey").is_none());

        let mut edited = base_draft();
        edited.name = "阿禾2".to_string();
        edited.reasoning_effort = None;
        edited.role_prompt = "新设定".to_string();
        edited.update_service_key = Some((1, "  sk-rotated  ".to_string()));
        let value: serde_json::Value =
            serde_json::from_str(&save_role_request_json(&current, &edited).unwrap()).unwrap();
        assert_eq!(value["role"]["id"], 1);
        assert_eq!(value["role"]["name"], "阿禾2");
        assert_eq!(value["role"]["reasoningEffort"], serde_json::Value::Null);
        assert_eq!(value["role"]["service"]["mode"], "existing");
        assert_eq!(value["updateServiceKey"]["serviceId"], 1);
        assert_eq!(value["updateServiceKey"]["apiKey"], "sk-rotated");
        assert!(value.get("streamEnabled").is_none());

        let mut new_service = base_draft();
        new_service.role_id = None;
        new_service.name = "新角色".to_string();
        new_service.reasoning_effort = None;
        new_service.service = ServiceChoice::New {
            base_url: " https://new.example/v1/ ".to_string(),
            api_key: Some("  sk-new  ".to_string()),
            reuse_from_service_id: None,
        };
        let value: serde_json::Value =
            serde_json::from_str(&save_role_request_json(&current, &new_service).unwrap()).unwrap();
        assert_eq!(value["role"]["service"]["mode"], "new");
        assert_eq!(
            value["role"]["service"]["baseUrl"],
            "https://new.example/v1"
        );
        assert_eq!(value["role"]["service"]["apiKey"], "sk-new");
        assert!(value["role"]["service"]["reuseFromServiceId"].is_null());

        let mut reuse = new_service.clone();
        reuse.service = ServiceChoice::New {
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: None,
            reuse_from_service_id: Some(1),
        };
        let value: serde_json::Value =
            serde_json::from_str(&save_role_request_json(&current, &reuse).unwrap()).unwrap();
        assert!(value["role"]["service"]["apiKey"].is_null());
        assert_eq!(value["role"]["service"]["reuseFromServiceId"], 1);
    }

    #[test]
    fn save_role_validation_order_and_error_codes() {
        let current = summary_selected_1();
        let mut draft = base_draft();
        draft.expected_settings_version = 2;
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::Stale)
        );
        draft.expected_settings_version = 3;
        draft.role_id = Some(99);
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::RoleNotFound)
        );
        draft.role_id = Some(0);
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::RoleNotFound)
        );
        draft.role_id = Some(1);
        draft.name = "mina".to_string();
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::NameDuplicate)
        );
        draft.name = "a\u{2028}b".to_string();
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::NameInvalid)
        );
        draft.name = "阿禾".to_string();
        draft.service = ServiceChoice::None;
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::ServiceRequired)
        );
        draft.service = ServiceChoice::Existing(9);
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::ServiceNotFound)
        );
        draft.service = ServiceChoice::New {
            base_url: "https://api.deepseek.com".to_string(),
            api_key: Some("sk".to_string()),
            reuse_from_service_id: None,
        };
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::ServiceDuplicate)
        );
        draft.service = ServiceChoice::New {
            base_url: "https://new.example".to_string(),
            api_key: None,
            reuse_from_service_id: None,
        };
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::KeyRequired)
        );
        draft.service = ServiceChoice::New {
            base_url: "https://new.example".to_string(),
            api_key: None,
            reuse_from_service_id: Some(1),
        };
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::KeyRequired)
        );
        draft.service = ServiceChoice::Existing(1);
        draft.update_service_key = Some((1, "  ".to_string()));
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::KeyRequired)
        );
        draft.update_service_key = Some((9, "sk".to_string()));
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::ServiceNotFound)
        );
        draft.update_service_key = None;
        draft.model = "bad\nmodel".to_string();
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::Invalid)
        );
        draft.model = "deepseek-chat".to_string();
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::Invalid)
        );
        draft.model = "deepseek-flash".to_string();
        draft.reasoning_effort = None;
        draft.role_prompt = "你".repeat(MAX_ROLE_CHARS + 1);
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::RoleTooLong)
        );
        draft.role_prompt = "a\u{0007}b".to_string();
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::RoleInvalid)
        );

        let unconfigured = summary_selected_0_unconfigured();
        let mut default_role = draft.clone();
        default_role.role_id = Some(0);
        default_role.name = "mina".to_string();
        default_role.reasoning_effort = None;
        default_role.role_prompt = String::new();
        default_role.service = ServiceChoice::None;
        let value: serde_json::Value =
            serde_json::from_str(&save_role_request_json(&unconfigured, &default_role).unwrap())
                .unwrap();
        assert_eq!(value["role"]["service"]["mode"], "none");
        default_role.reasoning_effort = Some(ReasoningEffort::Low);
        assert_eq!(
            save_role_request_json(&unconfigured, &default_role),
            Err(SaveSettingsError::Invalid)
        );

        assert_eq!(
            save_role_request_json(&SettingsState::Unreadable, &base_draft()),
            Err(SaveSettingsError::Unreadable)
        );
        assert_eq!(
            save_role_request_json(&SettingsState::Newer, &base_draft()),
            Err(SaveSettingsError::Newer)
        );
    }

    #[test]
    fn save_response_parsing_maps_all_codes() {
        let ok = parse_save_settings_response(&format!(
            r#"{{"ok":true,"summary":{}}}"#,
            summary_json_body()
        ))
        .unwrap();
        assert!(matches!(ok, SettingsState::Ok(_)));
        let missing =
            parse_save_settings_response(r#"{"ok":true,"summary":{"state":"missing"}}"#).unwrap();
        assert!(matches!(missing, SettingsState::Missing(_)));
        let codes = [
            ("invalid", SaveSettingsError::Invalid),
            ("stale", SaveSettingsError::Stale),
            ("role_not_found", SaveSettingsError::RoleNotFound),
            ("name_invalid", SaveSettingsError::NameInvalid),
            ("name_duplicate", SaveSettingsError::NameDuplicate),
            ("service_required", SaveSettingsError::ServiceRequired),
            ("service_not_found", SaveSettingsError::ServiceNotFound),
            ("service_duplicate", SaveSettingsError::ServiceDuplicate),
            ("key_required", SaveSettingsError::KeyRequired),
            ("role_too_long", SaveSettingsError::RoleTooLong),
            ("role_invalid", SaveSettingsError::RoleInvalid),
            ("storage", SaveSettingsError::Storage),
            ("unknown", SaveSettingsError::Unknown),
            ("unreadable", SaveSettingsError::Unreadable),
            ("newer", SaveSettingsError::Newer),
            ("future_error", SaveSettingsError::Storage),
        ];
        for (wire, expected) in codes {
            assert_eq!(
                parse_save_settings_response(&format!(r#"{{"ok":false,"error":"{wire}"}}"#)),
                Err(expected),
                "{wire}"
            );
        }
        assert_eq!(
            parse_save_settings_response("not json"),
            Err(SaveSettingsError::Storage)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":true}"#),
            Err(SaveSettingsError::Storage)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":true,"summary":{"state":"newer"}}"#),
            Err(SaveSettingsError::Newer)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":true,"summary":{"state":"unreadable"}}"#),
            Err(SaveSettingsError::Unreadable)
        );
    }

    fn summary_json_body() -> &'static str {
        r#"{"state":"ok","settingsVersion":3,"selectedRoleId":1,"streamEnabled":true,"selectedRolePrompt":"温和","roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","reasoningEffort":null,"serviceId":null},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","reasoningEffort":"high","serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":2}]}"#
    }

    #[test]
    fn role_name_boundary_trim_and_line_separator_vectors() {
        let exact = "角".repeat(20);
        assert_eq!(normalize_role_name(&format!("  {exact}  ")), Ok(exact));
        assert_eq!(
            normalize_role_name(&"角".repeat(21)),
            Err(SaveSettingsError::NameInvalid)
        );
        assert_eq!(normalize_role_name("\t阿禾\n"), Ok("阿禾".to_string()));
        for separator in ['\u{2028}', '\u{2029}'] {
            let name = format!("阿{separator}禾");
            assert_eq!(
                normalize_role_name(&name),
                Err(SaveSettingsError::NameInvalid),
                "U+{:04X}",
                separator as u32
            );
        }
    }

    #[test]
    fn summary_missing_and_optional_defaults() {
        let missing = parse_settings_summary(r#"{"state":"missing"}"#);
        assert!(matches!(missing, SettingsState::Missing(_)));
        assert_eq!(missing.selected_role_id(), 0);
        assert!(!missing.is_configured());
        assert_eq!(missing.selected_role_prompt(), "");
        assert!(missing.stream_enabled());
        assert_eq!(missing.selected_effort(), None);

        let state = parse_settings_summary(
            r#"{"state":"ok","selectedRoleId":0,"roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","serviceId":1}],"services":[{"id":1,"baseUrl":"https://new.example/v1/","hasKey":true}]}"#,
        );
        let SettingsState::Ok(summary) = state else {
            panic!("expected ok");
        };
        assert_eq!(summary.settings_version, 0);
        assert!(summary.stream_enabled);
        assert_eq!(summary.selected_role_prompt, "");
        assert_eq!(summary.services[0].base_url, "https://new.example/v1");
        assert_eq!(summary.services[0].source, "https://new.example");
        assert_eq!(summary.services[0].credential_version, 1);
        assert_eq!(summary.roles[0].reasoning_effort, None);
    }

    #[test]
    fn summary_rejects_invalid_effort_and_prompt() {
        let base = r#"{"state":"ok","settingsVersion":1,"selectedRoleId":0,"streamEnabled":true,"selectedRolePrompt":"","roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","reasoningEffort":null,"serviceId":1},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","reasoningEffort":null,"serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":1}]}"#;
        let invalid_effort = base.replacen(
            "\"name\":\"阿禾\",\"avatar\":\"moon\",\"model\":\"deepseek-flash\",\"reasoningEffort\":null",
            "\"name\":\"阿禾\",\"avatar\":\"moon\",\"model\":\"deepseek-flash\",\"reasoningEffort\":\"extreme\"",
            1,
        );
        assert!(matches!(
            parse_settings_summary(&invalid_effort),
            SettingsState::Unreadable
        ));
        let non_target = base
            .replacen(
                "\"baseUrl\":\"https://api.deepseek.com\",\"source\":\"https://api.deepseek.com\"",
                "\"baseUrl\":\"https://proxy.example\",\"source\":\"https://proxy.example\"",
                1,
            )
            .replacen(
                "\"reasoningEffort\":null,\"serviceId\":1}",
                "\"reasoningEffort\":\"high\",\"serviceId\":1}",
                1,
            );
        assert!(matches!(
            parse_settings_summary(&non_target),
            SettingsState::Unreadable
        ));
        let long_prompt = base.replacen(
            "\"selectedRolePrompt\":\"\"",
            &format!(
                "\"selectedRolePrompt\":\"{}\"",
                "长".repeat(MAX_ROLE_CHARS + 1)
            ),
            1,
        );
        assert!(matches!(
            parse_settings_summary(&long_prompt),
            SettingsState::Unreadable
        ));
    }

    #[test]
    fn summary_requires_default_role_and_selected_role() {
        let base = r#"{"state":"ok","settingsVersion":1,"selectedRoleId":0,"roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","serviceId":null},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com","hasKey":true}]}"#;
        let missing_selected = base.replacen("\"selectedRoleId\":0", "\"selectedRoleId\":7", 1);
        assert!(matches!(
            parse_settings_summary(&missing_selected),
            SettingsState::Unreadable
        ));
        let no_default = base.replacen(
            r#"{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","serviceId":null},"#,
            "",
            1,
        );
        assert!(matches!(
            parse_settings_summary(&no_default),
            SettingsState::Unreadable
        ));
        let empty_roles = base.replacen(
            r#"[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","serviceId":null},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","serviceId":1}]"#,
            "[]",
            1,
        );
        assert!(matches!(
            parse_settings_summary(&empty_roles),
            SettingsState::Unreadable
        ));
    }

    #[test]
    fn summary_rejects_duplicate_or_bad_service_refs() {
        let base = r#"{"state":"ok","settingsVersion":1,"selectedRoleId":0,"roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","serviceId":null},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":1}]}"#;
        let dangling = base.replacen("\"serviceId\":1", "\"serviceId\":9", 1);
        assert!(matches!(
            parse_settings_summary(&dangling),
            SettingsState::Unreadable
        ));
        let non_default_no_service = base.replacen("\"serviceId\":1", "\"serviceId\":null", 1);
        assert!(matches!(
            parse_settings_summary(&non_default_no_service),
            SettingsState::Unreadable
        ));
        let duplicate_service = base.replacen(
            "\"services\":[",
            "\"services\":[{\"id\":2,\"baseUrl\":\"https://api.deepseek.com\",\"hasKey\":true},",
            1,
        );
        assert!(matches!(
            parse_settings_summary(&duplicate_service),
            SettingsState::Unreadable
        ));
    }

    #[test]
    fn save_role_edit_of_unselected_role_is_role_not_found() {
        let current = summary_selected_1();
        let mut draft = base_draft();
        draft.role_id = Some(0);
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::RoleNotFound)
        );
    }

    #[test]
    fn save_role_new_service_reuse_requires_existing_same_source() {
        let current = summary_selected_1();
        let mut draft = base_draft();
        draft.role_id = None;
        draft.name = "新".to_string();
        draft.reasoning_effort = None;
        draft.service = ServiceChoice::New {
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: None,
            reuse_from_service_id: Some(9),
        };
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::KeyRequired)
        );
        draft.service = ServiceChoice::New {
            base_url: "https://new.example".to_string(),
            api_key: None,
            reuse_from_service_id: Some(1),
        };
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::KeyRequired)
        );
    }

    #[test]
    fn save_role_validation_order_and_service_required() {
        let current = summary_selected_1();
        let mut draft = base_draft();
        draft.name = "a\u{2028}b".to_string();
        draft.service = ServiceChoice::None;
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::NameInvalid)
        );
        draft.name = "阿禾".to_string();
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::ServiceRequired)
        );
        draft.role_id = Some(0);
        draft.name = "mina".to_string();
        draft.reasoning_effort = None;
        draft.service = ServiceChoice::None;
        assert_eq!(
            save_role_request_json(&current, &draft),
            Err(SaveSettingsError::RoleNotFound)
        );
    }

    #[test]
    fn save_role_response_error_states_and_unknown() {
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"unknown"}"#),
            Err(SaveSettingsError::Unknown)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"unreadable"}"#),
            Err(SaveSettingsError::Unreadable)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"newer"}"#),
            Err(SaveSettingsError::Newer)
        );
        assert_eq!(
            parse_save_settings_response(r#"{"ok":false,"error":"stale"}"#),
            Err(SaveSettingsError::Stale)
        );
    }

    #[test]
    fn save_role_json_reuse_key_update_and_new_key_variants() {
        let current = summary_selected_1();
        let mut draft = base_draft();
        draft.role_id = None;
        draft.name = "新".to_string();
        draft.reasoning_effort = None;
        draft.service = ServiceChoice::New {
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: None,
            reuse_from_service_id: Some(1),
        };
        let value: serde_json::Value =
            serde_json::from_str(&save_role_request_json(&current, &draft).unwrap()).unwrap();
        assert_eq!(value["role"]["id"], serde_json::Value::Null);
        assert_eq!(value["role"]["service"]["mode"], "new");
        assert_eq!(value["role"]["service"]["reuseFromServiceId"], 1);
        assert!(value["role"]["service"]["apiKey"].is_null());
        assert!(value.get("updateServiceKey").is_none());

        draft.role_id = Some(1);
        draft.name = "阿禾".to_string();
        draft.service = ServiceChoice::Existing(1);
        draft.update_service_key = Some((1, " sk-new ".to_string()));
        let value: serde_json::Value =
            serde_json::from_str(&save_role_request_json(&current, &draft).unwrap()).unwrap();
        assert_eq!(
            value["role"]["service"],
            serde_json::json!({"mode": "existing", "serviceId": 1})
        );
        assert!(value["role"]["reasoningEffort"].is_null());
        assert_eq!(value["updateServiceKey"]["serviceId"], 1);
        assert_eq!(value["updateServiceKey"]["apiKey"], "sk-new");

        draft.service = ServiceChoice::New {
            base_url: "https://new.example".to_string(),
            api_key: Some("sk-new".to_string()),
            reuse_from_service_id: Some(1),
        };
        draft.update_service_key = None;
        let value: serde_json::Value =
            serde_json::from_str(&save_role_request_json(&current, &draft).unwrap()).unwrap();
        assert_eq!(value["role"]["service"]["apiKey"], "sk-new");
        assert!(value["role"]["service"]["reuseFromServiceId"].is_null());
    }

    #[test]
    fn settings_state_reports_unreadable_newer_and_helpers() {
        assert!(SettingsState::Unreadable.requires_recheck());
        assert!(!SettingsState::Unreadable.is_newer());
        assert_eq!(SettingsState::Unreadable.summary(), None);
        assert_eq!(SettingsState::Unreadable.selected_role(), None);
        assert_eq!(SettingsState::Unreadable.role(0), None);
        assert_eq!(SettingsState::Unreadable.service(1), None);
        assert_eq!(SettingsState::Unreadable.selected_role_id(), 0);
        assert!(!SettingsState::Unreadable.is_configured());
        assert!(SettingsState::Unreadable.stream_enabled());
        assert_eq!(SettingsState::Unreadable.selected_role_prompt(), "");
        assert_eq!(SettingsState::Unreadable.selected_effort(), None);
        assert!(SettingsState::Newer.is_newer());
        assert!(!SettingsState::Newer.requires_recheck());
        let missing = SettingsState::Missing(SettingsSummary::missing_default());
        assert!(missing.summary().is_some());
        assert_eq!(missing.role(0).unwrap().name, "mina");
        assert_eq!(missing.service(1), None);
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;
    use crate::chat::conversation::Role;

    fn summary_json() -> &'static str {
        r#"{"state":"ok","settingsVersion":4,"selectedRoleId":1,"streamEnabled":true,"selectedRolePrompt":"温和","roles":[{"id":0,"name":"mina","avatar":"sun","model":"deepseek-flash","reasoningEffort":null,"serviceId":null},{"id":1,"name":"阿禾","avatar":"moon","model":"deepseek-flash","reasoningEffort":"high","serviceId":1}],"services":[{"id":1,"baseUrl":"https://api.deepseek.com","source":"https://api.deepseek.com","hasKey":true,"credentialVersion":2}]}"#
    }

    #[test]
    fn normalize_profile_matches_kotlin_vectors() {
        assert_eq!(normalize_profile(""), Ok(String::new()));
        assert_eq!(normalize_profile(" \t\r\n\u{3000}"), Ok(String::new()));
        assert_eq!(normalize_profile("\u{2028}\u{2029}"), Ok(String::new()));
        assert_eq!(
            normalize_profile(&" ".repeat(MAX_PROFILE_CHARS + 1)),
            Ok(String::new())
        );
        assert_eq!(
            normalize_profile("\u{0085}档案\u{0085}"),
            Ok("档案".to_string())
        );
        assert_eq!(
            normalize_profile("  阿禾\n简洁\t助手  "),
            Ok("阿禾\n简洁\t助手".to_string())
        );
        let max = "你".repeat(MAX_PROFILE_CHARS);
        assert_eq!(normalize_profile(&max), Ok(max));
        assert_eq!(
            normalize_profile(&"你".repeat(MAX_PROFILE_CHARS + 1)),
            Err(ProfileError::TooLong)
        );
        let max_emoji = "😀".repeat(MAX_PROFILE_CHARS);
        assert_eq!(normalize_profile(&max_emoji), Ok(max_emoji));
        assert_eq!(
            normalize_profile(&"😀".repeat(MAX_PROFILE_CHARS + 1)),
            Err(ProfileError::TooLong)
        );
        assert_eq!(
            normalize_profile("允许\u{2028}行分隔\u{2029}段分隔"),
            Ok("允许\u{2028}行分隔\u{2029}段分隔".to_string())
        );
        for invalid in ["a\u{0000}b", "a\u{0007}b", "a\u{007F}b", "a\u{0085}b"] {
            assert_eq!(
                normalize_profile(invalid),
                Err(ProfileError::Invalid),
                "{invalid:?}"
            );
        }
        // 长度错误优先于控制字符错误。
        let long_control = format!("a\u{0007}{}", "b".repeat(MAX_PROFILE_CHARS));
        assert_eq!(normalize_profile(&long_control), Err(ProfileError::TooLong));
    }

    #[test]
    fn parse_profile_read_maps_states_and_shapes() {
        assert_eq!(
            parse_profile_read(r#"{"state":"ok","profile":"档案\n内容"}"#),
            ProfileRead::Text("档案\n内容".to_string())
        );
        assert_eq!(
            parse_profile_read(r#"{"state":"ok","profile":""}"#),
            ProfileRead::Text(String::new())
        );
        assert_eq!(
            parse_profile_read(r#"{"state":"ok"}"#),
            ProfileRead::Unreadable
        );
        assert_eq!(
            parse_profile_read(r#"{"state":"missing"}"#),
            ProfileRead::Text(String::new())
        );
        assert_eq!(
            parse_profile_read(r#"{"state":"unreadable"}"#),
            ProfileRead::Unreadable
        );
        assert_eq!(
            parse_profile_read(r#"{"state":"newer"}"#),
            ProfileRead::Newer
        );
        assert_eq!(parse_profile_read("not json"), ProfileRead::Unreadable);
        assert_eq!(
            parse_profile_read(r#"{"state":"ok","profile":5}"#),
            ProfileRead::Unreadable
        );
        assert_eq!(
            parse_profile_read(r#"{"profile":"x"}"#),
            ProfileRead::Unreadable
        );
    }

    #[test]
    fn profile_save_request_json_escapes_and_parses() {
        let json = profile_save_request_json("行1\n\"引号\"\\");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value, serde_json::json!({"profile": "行1\n\"引号\"\\"}));
        let empty: serde_json::Value =
            serde_json::from_str(&profile_save_request_json("")).unwrap();
        assert_eq!(empty, serde_json::json!({"profile": ""}));
    }

    #[test]
    fn parse_profile_save_response_maps_codes_and_summaries() {
        let ok = format!(r#"{{"ok":true,"summary":{}}}"#, summary_json());
        assert!(matches!(
            parse_profile_save_response(&ok),
            Ok(SettingsState::Ok(_))
        ));
        assert!(matches!(
            parse_profile_save_response(r#"{"ok":true,"summary":{"state":"missing"}}"#),
            Ok(SettingsState::Missing(_))
        ));
        assert_eq!(
            parse_profile_save_response(r#"{"ok":true}"#),
            Err(SaveProfileError::Storage)
        );
        assert_eq!(
            parse_profile_save_response("not json"),
            Err(SaveProfileError::Storage)
        );
        for (wire, expected) in [
            ("profile_too_long", SaveProfileError::TooLong),
            ("profile_invalid", SaveProfileError::Invalid),
            ("invalid", SaveProfileError::Invalid),
            ("storage", SaveProfileError::Storage),
            ("unknown", SaveProfileError::Unknown),
            ("unreadable", SaveProfileError::Unreadable),
            ("newer", SaveProfileError::Newer),
            ("future_error", SaveProfileError::Storage),
        ] {
            assert_eq!(
                parse_profile_save_response(&format!(r#"{{"ok":false,"error":"{wire}"}}"#)),
                Err(expected),
                "{wire}"
            );
        }
        assert_eq!(
            parse_profile_save_response(r#"{"ok":true,"summary":{"state":"newer"}}"#),
            Err(SaveProfileError::Newer)
        );
        assert_eq!(
            parse_profile_save_response(r#"{"ok":true,"summary":{"state":"unreadable"}}"#),
            Err(SaveProfileError::Unreadable)
        );
    }

    #[test]
    fn request_body_places_profile_after_role_and_before_context() {
        let context = vec![ContextMessage {
            role: Role::User,
            content: "hi".to_string(),
        }];
        let body = build_request_body(
            "https://a.example/v1",
            "m",
            &context,
            false,
            None,
            "  角色设定  ",
            Some("  共享档案\n "),
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": "角色设定"},
                {"role": "system", "content": "共享档案"},
                {"role": "user", "content": "hi"}
            ])
        );
        assert_eq!(value.as_object().unwrap().len(), 3);

        let body = build_request_body(
            "https://a.example/v1",
            "m",
            &context,
            false,
            None,
            "  ",
            Some("档案"),
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {"role": "system", "content": "档案"},
                {"role": "user", "content": "hi"}
            ])
        );

        for profile in [None, Some(""), Some(" \t\n")] {
            let body = build_request_body(
                "https://a.example/v1",
                "m",
                &context,
                false,
                None,
                "角色",
                profile,
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                value["messages"],
                serde_json::json!([
                    {"role": "system", "content": "角色"},
                    {"role": "user", "content": "hi"}
                ])
            );
        }
        let body = build_request_body(
            "https://a.example/v1",
            "m",
            &context,
            false,
            None,
            " \t",
            Some(" \n"),
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([{"role": "user", "content": "hi"}])
        );
    }

    #[test]
    fn request_body_role_profile_and_worst_case_context_fit_64k() {
        let context = vec![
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
        let role = "\0".repeat(MAX_ROLE_CHARS);
        let profile = "\0".repeat(MAX_PROFILE_CHARS);
        let body = build_request_body(
            "https://api.deepseek.com",
            "deepseek-flash",
            &context,
            true,
            Some(ReasoningEffort::High),
            &role,
            Some(&profile),
        )
        .unwrap();
        assert!(body.len() < MAX_REQUEST_BODY_BYTES);
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(
            messages[0]["content"].as_str().unwrap().len(),
            MAX_ROLE_CHARS
        );
        assert_eq!(messages[1]["role"], "system");
        assert_eq!(
            messages[1]["content"].as_str().unwrap().len(),
            MAX_PROFILE_CHARS
        );
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[4]["role"], "user");
        assert_eq!(value["stream"], true);
        assert_eq!(value["reasoning_effort"], "high");

        let emoji_context = vec![
            ContextMessage {
                role: Role::User,
                content: "😀".repeat(2000),
            },
            ContextMessage {
                role: Role::Assistant,
                content: "😀".repeat(2000),
            },
            ContextMessage {
                role: Role::User,
                content: "😀".repeat(2000),
            },
        ];
        let body = build_request_body(
            "https://api.deepseek.com",
            "deepseek-flash",
            &emoji_context,
            true,
            Some(ReasoningEffort::Max),
            &"😀".repeat(MAX_ROLE_CHARS),
            Some(&"😀".repeat(MAX_PROFILE_CHARS)),
        )
        .unwrap();
        assert!(body.len() < MAX_REQUEST_BODY_BYTES);
    }
}
