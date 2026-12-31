//! 多角色设置页的纯校验与状态决定（#29）：不依赖界面、平台或异步运行时。
//! 真实组件 `ui::settings::SettingsPage` 与主机单测共用同一套判定；
//! 权威校验与原子持久化仍在协议、控制器与原生层。

use super::protocol::{
    is_reasoning_effort_target, normalize_api_key, normalize_base_url, normalize_model,
    normalize_role_prompt, origin_of, ReasoningEffort, SettingsError, DEFAULT_BASE_URL,
    DEFAULT_MODEL,
};
use super::{
    Avatar, RoleSaveDraft, RoleSaveOutcome, RoleSaveRejection, RoleSummary, ServiceChoice,
    ServiceSummary, SettingsSummary,
};

const MAX_ROLE_NAME_CHARS: usize = 20;
/// 角色名禁用控制符、换行与双向控制符；与原生层名称校验一致。
const NAME_FORBIDDEN: [char; 12] = [
    '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}',
    '\u{2069}', '\u{200E}', '\u{200F}', '\u{061C}',
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorField {
    None,
    All,
    Name,
    Service,
    Key,
    Model,
    Effort,
    RolePrompt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleSettingsError {
    pub text: String,
    pub field: ErrorField,
}

impl RoleSettingsError {
    pub fn new(text: impl Into<String>, field: ErrorField) -> Self {
        Self {
            text: text.into(),
            field,
        }
    }
}

pub fn field_invalid(error: Option<&RoleSettingsError>, field: ErrorField) -> bool {
    match error {
        Some(error) => error.field == ErrorField::All || error.field == field,
        None => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceMode {
    None,
    Existing(u64),
    New,
}

/// 设置页表单的全部可编辑字段；只由界面事件或本模块的状态转换更新。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleForm {
    pub name: String,
    pub avatar: Avatar,
    pub service_mode: ServiceMode,
    pub new_base_url: String,
    pub api_key: String,
    pub reuse: bool,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub stream_enabled: bool,
    pub role_prompt: String,
}

impl RoleForm {
    pub fn set_name(&mut self, name: String) {
        self.name = name;
    }

    pub fn select_avatar(&mut self, avatar: Avatar) {
        self.avatar = avatar;
    }

    pub fn set_api_key(&mut self, api_key: String) {
        self.api_key = api_key;
    }

    pub fn set_role_prompt(&mut self, role_prompt: String) {
        self.role_prompt = role_prompt;
    }

    /// 切换服务：清空暂填 Key 与沿用选择，思考强度回默认；
    /// 切到新建服务时地址预填官方地址。同值重复选择不改动。
    pub fn select_service(&mut self, next: ServiceMode) -> bool {
        if self.service_mode == next {
            return false;
        }
        self.service_mode = next;
        if next == ServiceMode::New {
            self.new_base_url = DEFAULT_BASE_URL.to_string();
        }
        self.api_key.clear();
        self.reuse = false;
        self.reasoning_effort = None;
        true
    }

    /// 修改新服务地址：思考强度回默认；同源改路径保留暂填 Key 与沿用选择，
    /// 换源或地址无效时清空暂填 Key 与沿用选择（换源必须重新输入）。
    pub fn edit_base_url(&mut self, next: String) {
        let clear_credentials = base_url_edit_clears_credentials(&self.new_base_url, &next);
        self.new_base_url = next;
        if clear_credentials {
            self.api_key.clear();
            self.reuse = false;
        }
        self.reasoning_effort = None;
    }

    /// 修改模型名：思考强度回默认。
    pub fn edit_model(&mut self, next: String) {
        self.model = next;
        self.reasoning_effort = None;
    }

    /// 明确选择沿用同源原服务凭据时清空暂填 Key。
    pub fn set_reuse(&mut self, checked: bool) {
        self.reuse = checked;
        if checked {
            self.api_key.clear();
        }
    }

    pub fn toggle_stream(&mut self) {
        self.stream_enabled = !self.stream_enabled;
    }

    pub fn select_effort(&mut self, option: Option<ReasoningEffort>) {
        self.reasoning_effort = option;
    }

    pub fn is_dirty(&self, initial: &InitialForm) -> bool {
        self != &initial.form
    }
}

/// 打开表单时的已保存值与基线；未提交改动按此判断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialForm {
    pub role_id: Option<u64>,
    pub title: String,
    pub settings_version: u64,
    pub form: RoleForm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveEffect {
    pub clear_api_key: bool,
    pub close_settings: bool,
    /// 需要收起软键盘：保存成功回对话、结果不明或新版本由异常页接管时。
    pub blur_input: bool,
    pub error: Option<RoleSettingsError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackAction {
    Ignore,
    CloseDialog,
    OpenDialog,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogFocus {
    Cancel,
    Discard,
}

/// 确认框内 Tab 在两个按钮间循环（背景控件在确认框打开时已禁用）。
pub fn next_dialog_focus(current: DialogFocus) -> DialogFocus {
    match current {
        DialogFocus::Cancel => DialogFocus::Discard,
        DialogFocus::Discard => DialogFocus::Cancel,
    }
}

/// 保存中优先忽略返回；确认框打开先关闭；有未提交改动先确认，否则直接返回。
pub fn back_action(saving: bool, confirm_open: bool, dirty: bool) -> BackAction {
    if saving {
        BackAction::Ignore
    } else if confirm_open {
        BackAction::CloseDialog
    } else if dirty {
        BackAction::OpenDialog
    } else {
        BackAction::Close
    }
}

pub fn form_locked(saving: bool, confirm_open: bool) -> bool {
    saving || confirm_open
}

pub fn can_start_save(saving: bool, confirm_open: bool) -> bool {
    !saving && !confirm_open
}

pub fn role_in_summary(summary: &SettingsSummary, id: u64) -> Option<&RoleSummary> {
    summary.roles.iter().find(|role| role.id == id)
}

pub fn service_in_summary(summary: &SettingsSummary, id: u64) -> Option<&ServiceSummary> {
    summary.services.iter().find(|service| service.id == id)
}

pub fn selected_role_in_summary(summary: &SettingsSummary) -> Option<&RoleSummary> {
    role_in_summary(summary, summary.selected_role_id)
}

pub fn selected_service(
    summary: Option<&SettingsSummary>,
    mode: ServiceMode,
) -> Option<&ServiceSummary> {
    match mode {
        ServiceMode::Existing(id) => summary.and_then(|summary| service_in_summary(summary, id)),
        _ => None,
    }
}

/// 新服务地址是否与现有服务（规范化后完整地址）重复。
pub fn duplicate_service_exists(summary: Option<&SettingsSummary>, base_url: &str) -> bool {
    let Ok(normalized) = normalize_base_url(base_url) else {
        return false;
    };
    summary
        .map(|summary| {
            summary
                .services
                .iter()
                .any(|service| service.base_url == normalized)
        })
        .unwrap_or(false)
}

/// 同源且已有 Key 的原服务可作为新服务的凭据沿用来源。
pub fn reuse_candidate<'a>(
    summary: Option<&'a SettingsSummary>,
    base_url: &str,
) -> Option<&'a ServiceSummary> {
    let normalized = normalize_base_url(base_url).ok()?;
    let origin = origin_of(&normalized).ok()?;
    summary?
        .services
        .iter()
        .find(|service| service.has_key && service.source == origin)
}

/// 仅未配置的默认角色可显式无服务；其它角色与创建页必须选择服务。
pub fn none_service_option_allowed(initial: &InitialForm, creating: bool) -> bool {
    !creating && initial.role_id == Some(0) && initial.form.service_mode == ServiceMode::None
}

/// 仅目标配置（官方地址 + deepseek-flash）可使用思考强度。
pub fn effort_target(summary: Option<&SettingsSummary>, form: &RoleForm) -> bool {
    let base_url = match form.service_mode {
        ServiceMode::Existing(id) => summary
            .and_then(|summary| service_in_summary(summary, id))
            .map(|service| service.base_url.as_str()),
        ServiceMode::New => Some(form.new_base_url.as_str()),
        ServiceMode::None => None,
    };
    base_url
        .map(|base_url| is_reasoning_effort_target(base_url, &form.model))
        .unwrap_or(false)
}

/// 非目标配置显示默认档位（不展示也不提交已选档位）。
pub fn displayed_effort(
    effort_target: bool,
    effort: Option<ReasoningEffort>,
) -> Option<ReasoningEffort> {
    if effort_target {
        effort
    } else {
        None
    }
}

/// 修改已存服务 Key 时提示受影响的角色数；空白 Key、新建或不存在的服务不提示。
pub fn update_key_affected_roles(
    summary: Option<&SettingsSummary>,
    form: &RoleForm,
) -> Option<u32> {
    if form.api_key.trim().is_empty() {
        return None;
    }
    let ServiceMode::Existing(id) = form.service_mode else {
        return None;
    };
    let service = summary.and_then(|summary| service_in_summary(summary, id))?;
    (service.role_count > 0).then_some(service.role_count)
}

pub fn initial_form(summary: Option<&SettingsSummary>, creating: bool) -> InitialForm {
    if creating {
        let stream_enabled = summary
            .map(|summary| summary.stream_enabled)
            .unwrap_or(true);
        return InitialForm {
            role_id: None,
            title: "新建角色".to_string(),
            settings_version: summary.map(|summary| summary.settings_version).unwrap_or(0),
            form: RoleForm {
                name: String::new(),
                avatar: Avatar::Sun,
                service_mode: ServiceMode::New,
                new_base_url: DEFAULT_BASE_URL.to_string(),
                api_key: String::new(),
                reuse: false,
                model: DEFAULT_MODEL.to_string(),
                reasoning_effort: None,
                stream_enabled,
                role_prompt: String::new(),
            },
        };
    }
    let role = summary.and_then(selected_role_in_summary);
    let role_id = role.map(|role| role.id).unwrap_or(0);
    let name = role
        .map(|role| role.name.clone())
        .unwrap_or_else(|| "mina".to_string());
    let service_mode = match role.and_then(|role| role.service_id) {
        Some(id) => ServiceMode::Existing(id),
        None if role_id == 0 => ServiceMode::None,
        None => ServiceMode::New,
    };
    InitialForm {
        role_id: Some(role_id),
        title: format!("设置 · {name}"),
        settings_version: summary.map(|summary| summary.settings_version).unwrap_or(0),
        form: RoleForm {
            name,
            avatar: role.map(|role| role.avatar).unwrap_or(Avatar::Sun),
            service_mode,
            new_base_url: DEFAULT_BASE_URL.to_string(),
            api_key: String::new(),
            reuse: false,
            model: role
                .map(|role| role.model.clone())
                .unwrap_or_else(|| DEFAULT_MODEL.to_string()),
            reasoning_effort: role.and_then(|role| role.reasoning_effort),
            stream_enabled: summary
                .map(|summary| summary.stream_enabled)
                .unwrap_or(true),
            role_prompt: summary
                .map(|summary| summary.selected_role_prompt.clone())
                .unwrap_or_default(),
        },
    }
}

fn base_url_edit_clears_credentials(previous: &str, next: &str) -> bool {
    match (origin_of(previous), origin_of(next)) {
        (Ok(previous), Ok(next)) => previous != next,
        _ => true,
    }
}

fn name_forbidden(character: char) -> bool {
    character.is_control() || NAME_FORBIDDEN.contains(&character)
}

/// 按契约 §3.2 的视觉顺序校验并生成一次保存草稿：
/// 状态/版本 → 目标角色 → 名称 → 头像 → 服务/Key → 模型 → 思考强度 → 流式 → 角色设定。
/// 首个错误返回给界面；校验通过的草稿直接交给控制器。
pub fn validate_form(
    form: &RoleForm,
    summary: Option<&SettingsSummary>,
    editing_id: Option<u64>,
    expected_settings_version: u64,
) -> Result<RoleSaveDraft, RoleSettingsError> {
    let Some(summary) = summary else {
        return Err(RoleSettingsError::new(
            "无法确认角色与设置，请重新检查",
            ErrorField::None,
        ));
    };
    if summary.settings_version != expected_settings_version {
        return Err(RoleSettingsError::new(
            "设置已变化，请重新读取",
            ErrorField::None,
        ));
    }
    if let Some(id) = editing_id {
        if summary.selected_role_id != id || role_in_summary(summary, id).is_none() {
            return Err(RoleSettingsError::new(
                "设置已变化，请重新读取",
                ErrorField::None,
            ));
        }
    }

    let name = form.name.trim();
    let name_chars = name.chars().count();
    if name_chars == 0 || name_chars > MAX_ROLE_NAME_CHARS {
        return Err(RoleSettingsError::new(
            "名称需为 1–20 个字",
            ErrorField::Name,
        ));
    }
    if name.chars().any(name_forbidden) {
        return Err(RoleSettingsError::new(
            "名称包含不支持的字符",
            ErrorField::Name,
        ));
    }
    if summary
        .roles
        .iter()
        .any(|role| Some(role.id) != editing_id && role.name == name)
    {
        return Err(RoleSettingsError::new(
            "已有同名角色，请换一个名称",
            ErrorField::Name,
        ));
    }

    let (service, update_service_key) = match form.service_mode {
        ServiceMode::None => {
            if editing_id != Some(0) {
                return Err(RoleSettingsError::new(
                    "请选择模型服务",
                    ErrorField::Service,
                ));
            }
            if role_in_summary(summary, 0)
                .and_then(|role| role.service_id)
                .is_some()
            {
                return Err(RoleSettingsError::new(
                    "已配置的角色不能改为不使用模型服务",
                    ErrorField::Service,
                ));
            }
            (ServiceChoice::None, None)
        }
        ServiceMode::Existing(id) => {
            let Some(service) = service_in_summary(summary, id) else {
                return Err(RoleSettingsError::new(
                    "所选服务不存在，请重新选择",
                    ErrorField::Service,
                ));
            };
            let key = form.api_key.trim();
            let update = if key.is_empty() {
                if service.has_key {
                    None
                } else {
                    return Err(RoleSettingsError::new("请填写 API Key", ErrorField::Key));
                }
            } else {
                let normalized = normalize_api_key(key).map_err(|_| {
                    RoleSettingsError::new("API Key 无效，请检查后重试", ErrorField::Key)
                })?;
                Some((id, normalized))
            };
            (ServiceChoice::Existing(id), update)
        }
        ServiceMode::New => {
            let normalized = normalize_base_url(&form.new_base_url).map_err(|_| {
                RoleSettingsError::new("请填写有效的 HTTPS 基础地址", ErrorField::Service)
            })?;
            if summary
                .services
                .iter()
                .any(|service| service.base_url == normalized)
            {
                return Err(RoleSettingsError::new(
                    "已有相同地址的服务，请直接选用",
                    ErrorField::Service,
                ));
            }
            if form.reuse {
                let origin = origin_of(&normalized).map_err(|_| {
                    RoleSettingsError::new("请填写有效的 HTTPS 基础地址", ErrorField::Service)
                })?;
                let Some(candidate) = summary
                    .services
                    .iter()
                    .find(|service| service.has_key && service.source == origin)
                else {
                    return Err(RoleSettingsError::new(
                        "没有可沿用的原服务凭据，请重新输入 API Key",
                        ErrorField::Key,
                    ));
                };
                (
                    ServiceChoice::New {
                        base_url: normalized,
                        api_key: None,
                        reuse_from_service_id: Some(candidate.id),
                    },
                    None,
                )
            } else {
                let key = form.api_key.trim();
                if key.is_empty() {
                    return Err(RoleSettingsError::new("请填写 API Key", ErrorField::Key));
                }
                let normalized_key = normalize_api_key(key).map_err(|_| {
                    RoleSettingsError::new("API Key 无效，请检查后重试", ErrorField::Key)
                })?;
                (
                    ServiceChoice::New {
                        base_url: normalized,
                        api_key: Some(normalized_key),
                        reuse_from_service_id: None,
                    },
                    None,
                )
            }
        }
    };

    let model = normalize_model(&form.model).map_err(|_| {
        if form.model.trim().is_empty() {
            RoleSettingsError::new("请填写模型名", ErrorField::Model)
        } else {
            RoleSettingsError::new("模型名无效", ErrorField::Model)
        }
    })?;

    let base_url = match &service {
        ServiceChoice::Existing(id) => {
            service_in_summary(summary, *id).map(|service| service.base_url.as_str())
        }
        ServiceChoice::New { base_url, .. } => Some(base_url.as_str()),
        ServiceChoice::None => None,
    };
    let target = base_url
        .map(|base_url| is_reasoning_effort_target(base_url, &model))
        .unwrap_or(false);
    if form.reasoning_effort.is_some() && !target {
        return Err(RoleSettingsError::new(
            "当前服务与模型不支持思考强度",
            ErrorField::Effort,
        ));
    }
    let reasoning_effort = if target { form.reasoning_effort } else { None };

    let role_prompt = normalize_role_prompt(&form.role_prompt).map_err(|error| match error {
        SettingsError::RoleTooLong => {
            RoleSettingsError::new("角色设定最多 2000 字", ErrorField::RolePrompt)
        }
        SettingsError::RoleInvalid => {
            RoleSettingsError::new("角色设定包含不支持的字符", ErrorField::RolePrompt)
        }
        _ => RoleSettingsError::new("角色设定无效", ErrorField::RolePrompt),
    })?;

    Ok(RoleSaveDraft {
        role_id: editing_id,
        name: name.to_string(),
        avatar: form.avatar,
        role_prompt,
        model,
        reasoning_effort,
        service,
        update_service_key,
        stream_enabled: Some(form.stream_enabled),
        expected_settings_version,
    })
}

fn rejection_error(reason: RoleSaveRejection) -> RoleSettingsError {
    let (text, field) = match reason {
        RoleSaveRejection::Invalid => (
            "配置无效，请检查名称、服务、模型和角色设定",
            ErrorField::All,
        ),
        RoleSaveRejection::Stale => ("设置已变化，请重新读取", ErrorField::None),
        RoleSaveRejection::RoleNotFound => ("当前角色不存在，请重新读取", ErrorField::None),
        RoleSaveRejection::NameInvalid => ("名称包含不支持的字符", ErrorField::Name),
        RoleSaveRejection::NameDuplicate => ("已有同名角色，请换一个名称", ErrorField::Name),
        RoleSaveRejection::ServiceRequired => ("请选择模型服务", ErrorField::Service),
        RoleSaveRejection::ServiceNotFound => ("所选服务不存在，请重新选择", ErrorField::Service),
        RoleSaveRejection::ServiceDuplicate => {
            ("已有相同地址的服务，请直接选用", ErrorField::Service)
        }
        RoleSaveRejection::KeyRequired => ("请填写 API Key", ErrorField::Key),
        RoleSaveRejection::RoleTooLong => ("角色设定最多 2000 字", ErrorField::RolePrompt),
        RoleSaveRejection::RoleInvalid => ("角色设定包含不支持的字符", ErrorField::RolePrompt),
        RoleSaveRejection::Storage => ("保存失败，请稍后重试", ErrorField::None),
        RoleSaveRejection::Busy => ("上一条消息仍在等待回复", ErrorField::None),
        RoleSaveRejection::ClearInProgress => ("正在清除本机历史…", ErrorField::None),
        RoleSaveRejection::RolesUnavailable => ("无法确认角色与设置，请重新检查", ErrorField::None),
    };
    RoleSettingsError::new(text, field)
}

/// 保存结果到界面动作：只有已保存才清 Key 并回对话；结果不明/新版本不当作已保存；
/// 所有结果都结束保存中状态（由组件在调用前/后设置 saving=false）。
pub fn save_effect(outcome: Result<RoleSaveOutcome, ()>) -> SaveEffect {
    match outcome {
        Ok(RoleSaveOutcome::Saved) => SaveEffect {
            clear_api_key: true,
            close_settings: true,
            blur_input: true,
            error: None,
        },
        Ok(RoleSaveOutcome::Rejected(reason)) => SaveEffect {
            clear_api_key: false,
            close_settings: false,
            blur_input: false,
            error: Some(rejection_error(reason)),
        },
        Ok(RoleSaveOutcome::Unverifiable) => SaveEffect {
            clear_api_key: false,
            close_settings: false,
            blur_input: true,
            error: Some(RoleSettingsError::new(
                "保存结果无法确认，请重新检查",
                ErrorField::None,
            )),
        },
        Ok(RoleSaveOutcome::Newer) => SaveEffect {
            clear_api_key: false,
            close_settings: false,
            blur_input: true,
            error: Some(RoleSettingsError::new(
                "设置来自更新版本，请更新应用",
                ErrorField::None,
            )),
        },
        Err(()) => SaveEffect {
            clear_api_key: false,
            close_settings: false,
            blur_input: false,
            error: Some(RoleSettingsError::new(
                "保存失败，请稍后重试",
                ErrorField::None,
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::protocol::ReasoningEffort;

    fn role(id: u64, name: &str, service_id: Option<u64>) -> RoleSummary {
        RoleSummary {
            id,
            name: name.to_string(),
            avatar: Avatar::Sun,
            model: DEFAULT_MODEL.to_string(),
            reasoning_effort: None,
            service_id,
            configured: service_id.is_some(),
        }
    }

    fn service(id: u64, base_url: &str, has_key: bool, role_count: u32) -> ServiceSummary {
        ServiceSummary {
            id,
            base_url: base_url.to_string(),
            source: origin_of(base_url).unwrap_or_default(),
            has_key,
            credential_version: 1,
            role_count,
        }
    }

    fn make_summary(
        selected_role_id: u64,
        roles: Vec<RoleSummary>,
        services: Vec<ServiceSummary>,
    ) -> SettingsSummary {
        SettingsSummary {
            settings_version: 3,
            selected_role_id,
            roles,
            services,
            stream_enabled: true,
            selected_role_prompt: String::new(),
        }
    }

    fn creating_form() -> RoleForm {
        RoleForm {
            name: "小满".to_string(),
            avatar: Avatar::Moon,
            service_mode: ServiceMode::New,
            new_base_url: "https://api.example.com/v1".to_string(),
            api_key: "sk-test".to_string(),
            reuse: false,
            model: DEFAULT_MODEL.to_string(),
            reasoning_effort: None,
            stream_enabled: true,
            role_prompt: String::new(),
        }
    }

    fn base_summary() -> SettingsSummary {
        make_summary(
            0,
            vec![role(0, "mina", None), role(1, "阿禾", Some(1))],
            vec![
                service(1, "https://api.deepseek.com", true, 1),
                service(2, "https://example.com/v1", true, 0),
            ],
        )
    }

    #[test]
    fn initial_form_prefills_create_edit_and_none_service_permission() {
        let summary = base_summary();
        let creating = initial_form(Some(&summary), true);
        assert_eq!(creating.role_id, None);
        assert_eq!(creating.title, "新建角色");
        assert_eq!(creating.settings_version, 3);
        assert_eq!(creating.form.name, "");
        assert_eq!(creating.form.avatar.as_str(), "sun");
        assert_eq!(creating.form.service_mode, ServiceMode::New);
        assert_eq!(creating.form.new_base_url, DEFAULT_BASE_URL);
        assert_eq!(creating.form.model, DEFAULT_MODEL);
        assert_eq!(creating.form.reasoning_effort, None);
        assert!(creating.form.stream_enabled);
        assert_eq!(creating.form.role_prompt, "");
        assert!(!creating.form.is_dirty(&creating));
        assert!(!none_service_option_allowed(&creating, true));

        let unconfigured = make_summary(0, vec![role(0, "mina", None)], vec![]);
        let editing_default = initial_form(Some(&unconfigured), false);
        assert_eq!(editing_default.role_id, Some(0));
        assert_eq!(editing_default.title, "设置 · mina");
        assert_eq!(editing_default.form.service_mode, ServiceMode::None);
        assert_eq!(editing_default.form.model, DEFAULT_MODEL);
        assert!(editing_default.form.stream_enabled);
        assert!(none_service_option_allowed(&editing_default, false));

        let configured_default = make_summary(
            0,
            vec![role(0, "mina", Some(1))],
            vec![service(1, "https://api.deepseek.com", true, 1)],
        );
        let editing_configured = initial_form(Some(&configured_default), false);
        assert_eq!(
            editing_configured.form.service_mode,
            ServiceMode::Existing(1)
        );
        assert!(!none_service_option_allowed(&editing_configured, false));

        let selected = RoleSummary {
            id: 1,
            name: "阿禾".to_string(),
            avatar: Avatar::Moon,
            model: "custom-model".to_string(),
            reasoning_effort: Some(ReasoningEffort::High),
            service_id: Some(1),
            configured: true,
        };
        let editing = SettingsSummary {
            settings_version: 7,
            selected_role_id: 1,
            roles: vec![role(0, "mina", None), selected],
            services: vec![service(1, "https://api.deepseek.com", true, 1)],
            stream_enabled: false,
            selected_role_prompt: "说话温和".to_string(),
        };
        let initial = initial_form(Some(&editing), false);
        assert_eq!(initial.role_id, Some(1));
        assert_eq!(initial.title, "设置 · 阿禾");
        assert_eq!(initial.settings_version, 7);
        assert_eq!(initial.form.name, "阿禾");
        assert_eq!(initial.form.avatar.as_str(), "moon");
        assert_eq!(initial.form.service_mode, ServiceMode::Existing(1));
        assert_eq!(initial.form.model, "custom-model");
        assert_eq!(initial.form.reasoning_effort, Some(ReasoningEffort::High));
        assert!(!initial.form.stream_enabled);
        assert_eq!(initial.form.role_prompt, "说话温和");
        assert!(!none_service_option_allowed(&initial, false));
    }

    #[test]
    fn name_rules_trim_length_control_bidi_and_duplicate() {
        let summary = base_summary();
        let mut form = creating_form();
        form.service_mode = ServiceMode::Existing(1);
        form.api_key = String::new();
        form.name = "  小满  ".to_string();
        let draft = validate_form(&form, Some(&summary), None, 3).unwrap();
        assert_eq!(draft.name, "小满");

        form.name = "   ".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .field,
            ErrorField::Name
        );
        form.name = "字".repeat(21);
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .text,
            "名称需为 1–20 个字"
        );
        form.name = "阿\n禾".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .text,
            "名称包含不支持的字符"
        );
        form.name = "阿\u{202E}禾".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .field,
            ErrorField::Name
        );
        form.name = "mina".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .text,
            "已有同名角色，请换一个名称"
        );
        form.name = "阿禾".to_string();
        // 编辑同名角色自身不算重复。
        let selected_one = make_summary(1, summary.roles.clone(), summary.services.clone());
        form.service_mode = ServiceMode::Existing(1);
        form.api_key = String::new();
        let draft = validate_form(&form, Some(&selected_one), Some(1), 3).unwrap();
        assert_eq!(draft.name, "阿禾");
    }

    #[test]
    fn validate_builds_draft_with_expected_identity_and_flags() {
        let summary = base_summary();
        let mut form = creating_form();
        form.name = "  小满  ".to_string();
        form.avatar = Avatar::Star;
        form.service_mode = ServiceMode::Existing(1);
        form.api_key = String::new();
        form.model = "  custom-model  ".to_string();
        form.stream_enabled = false;
        form.role_prompt = "  设定  ".to_string();
        let draft = validate_form(&form, Some(&summary), None, 3).unwrap();
        assert_eq!(draft.role_id, None);
        assert_eq!(draft.name, "小满");
        assert_eq!(draft.avatar.as_str(), "star");
        assert_eq!(draft.service, ServiceChoice::Existing(1));
        assert_eq!(draft.update_service_key, None);
        assert_eq!(draft.model, "custom-model");
        assert_eq!(draft.reasoning_effort, None);
        assert_eq!(draft.role_prompt, "设定");
        assert_eq!(draft.stream_enabled, Some(false));
        assert_eq!(draft.expected_settings_version, 3);

        let selected_one = make_summary(1, summary.roles.clone(), summary.services.clone());
        form.name = "阿禾".to_string();
        form.model = DEFAULT_MODEL.to_string();
        form.reasoning_effort = Some(ReasoningEffort::Max);
        form.stream_enabled = true;
        let draft = validate_form(&form, Some(&selected_one), Some(1), 3).unwrap();
        assert_eq!(draft.role_id, Some(1));
        assert_eq!(draft.reasoning_effort, Some(ReasoningEffort::Max));
        assert_eq!(draft.expected_settings_version, 3);
    }

    #[test]
    fn existing_service_key_rules_and_update_warning_counts() {
        let summary = base_summary();
        let mut form = creating_form();
        form.service_mode = ServiceMode::Existing(1);
        form.api_key = "   ".to_string();
        let draft = validate_form(&form, Some(&summary), None, 3).unwrap();
        assert!(draft.update_service_key.is_none());
        assert_eq!(draft.service, ServiceChoice::Existing(1));

        form.api_key = "  sk-new  ".to_string();
        let draft = validate_form(&form, Some(&summary), None, 3).unwrap();
        assert_eq!(draft.update_service_key, Some((1, "sk-new".to_string())));

        form.service_mode = ServiceMode::Existing(9);
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .text,
            "所选服务不存在，请重新选择"
        );

        let keyless = make_summary(
            0,
            vec![role(0, "mina", Some(3))],
            vec![service(3, "https://api.example.com", false, 1)],
        );
        form.service_mode = ServiceMode::Existing(3);
        form.api_key = String::new();
        assert_eq!(
            validate_form(&form, Some(&keyless), None, 3)
                .err()
                .unwrap()
                .field,
            ErrorField::Key
        );
    }

    #[test]
    fn new_service_requires_key_or_same_source_reuse() {
        let summary = base_summary();
        let mut form = creating_form();
        form.new_base_url = "https://example.com/v2".to_string();
        // 同源不同路径：显式选择沿用已保存凭据。
        form.api_key = String::new();
        form.reuse = true;
        let draft = validate_form(&form, Some(&summary), None, 3).unwrap();
        assert_eq!(
            draft.service,
            ServiceChoice::New {
                base_url: "https://example.com/v2".to_string(),
                api_key: None,
                reuse_from_service_id: Some(2),
            }
        );

        // 未选沿用且键为空 -> key_required。
        form.reuse = false;
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .text,
            "请填写 API Key"
        );
        form.api_key = "sk-second".to_string();
        let draft = validate_form(&form, Some(&summary), None, 3).unwrap();
        assert_eq!(
            draft.service,
            ServiceChoice::New {
                base_url: "https://example.com/v2".to_string(),
                api_key: Some("sk-second".to_string()),
                reuse_from_service_id: None,
            }
        );

        // 换源不能沿用。
        form.new_base_url = "https://other.example.com/v1".to_string();
        form.reuse = true;
        form.api_key = String::new();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .field,
            ErrorField::Key
        );

        // 与现有服务完整地址重复。
        form.new_base_url = "https://api.deepseek.com".to_string();
        form.reuse = false;
        form.api_key = "sk-test".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .text,
            "已有相同地址的服务，请直接选用"
        );

        form.new_base_url = "http://insecure".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .field,
            ErrorField::Service
        );
    }

    #[test]
    fn none_service_only_for_unconfigured_default_role() {
        let summary = base_summary();
        let mut form = creating_form();
        form.service_mode = ServiceMode::None;
        form.api_key = String::new();
        form.name = "mina".to_string();
        let configured_default = make_summary(
            0,
            vec![role(0, "mina", Some(1)), role(1, "阿禾", Some(1))],
            summary.services.clone(),
        );
        // 默认角色当前有服务引用：不可退回无服务。
        assert_eq!(
            validate_form(&form, Some(&configured_default), Some(0), 3)
                .err()
                .unwrap()
                .field,
            ErrorField::Service
        );
        // 非默认角色不可无服务。
        form.name = "阿禾".to_string();
        let selected_one = make_summary(1, summary.roles.clone(), summary.services.clone());
        assert_eq!(
            validate_form(&form, Some(&selected_one), Some(1), 3)
                .err()
                .unwrap()
                .text,
            "请选择模型服务"
        );
        // 创建不可无服务。
        form.name = "小满".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .field,
            ErrorField::Service
        );
        form.name = "mina".to_string();
        let unconfigured = make_summary(0, vec![role(0, "mina", None)], vec![]);
        let draft = validate_form(&form, Some(&unconfigured), Some(0), 3).unwrap();
        assert_eq!(draft.service, ServiceChoice::None);
    }

    #[test]
    fn effort_target_display_and_role_prompt_errors_follow_visual_order() {
        let summary = base_summary();
        let mut form = creating_form();
        form.name = "小满".to_string();
        form.service_mode = ServiceMode::New;
        form.new_base_url = "https://other.example.com/v1".to_string();
        form.api_key = "sk-test".to_string();
        form.model = DEFAULT_MODEL.to_string();
        form.reasoning_effort = Some(ReasoningEffort::High);
        // 非目标配置提交档位 -> invalid。
        assert!(!effort_target(Some(&summary), &form));
        assert_eq!(displayed_effort(false, Some(ReasoningEffort::High)), None);
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .field,
            ErrorField::Effort
        );
        form.service_mode = ServiceMode::Existing(1);
        form.api_key = String::new();
        assert!(effort_target(Some(&summary), &form));
        assert_eq!(
            displayed_effort(true, Some(ReasoningEffort::High)),
            Some(ReasoningEffort::High)
        );
        let draft = validate_form(&form, Some(&summary), None, 3).unwrap();
        assert_eq!(draft.reasoning_effort, Some(ReasoningEffort::High));

        form.reasoning_effort = None;
        form.model = "custom".to_string();
        assert!(!effort_target(Some(&summary), &form));
        form.model = DEFAULT_MODEL.to_string();
        form.service_mode = ServiceMode::New;
        form.new_base_url = "https://example.com/v1".to_string();
        assert!(!effort_target(Some(&summary), &form));
        form.service_mode = ServiceMode::None;
        assert!(!effort_target(Some(&summary), &form));
        form.service_mode = ServiceMode::Existing(1);

        form.role_prompt = "字".repeat(2001);
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .text,
            "角色设定最多 2000 字"
        );
        form.role_prompt = "a\u{0000}b".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 3)
                .err()
                .unwrap()
                .text,
            "角色设定包含不支持的字符"
        );
        form.role_prompt = "  保留换行\n与缩进  ".to_string();
        let draft = validate_form(&form, Some(&summary), None, 3).unwrap();
        assert_eq!(draft.role_prompt, "保留换行\n与缩进");
    }

    #[test]
    fn stale_version_and_unknown_target_role_rejected_before_fields() {
        let summary = base_summary();
        let mut form = creating_form();
        form.name = String::new();
        assert_eq!(
            validate_form(&form, Some(&summary), None, 2)
                .err()
                .unwrap()
                .text,
            "设置已变化，请重新读取"
        );
        form.name = "阿禾".to_string();
        assert_eq!(
            validate_form(&form, Some(&summary), Some(2), 3)
                .err()
                .unwrap()
                .text,
            "设置已变化，请重新读取"
        );
        assert_eq!(
            validate_form(&form, None, None, 3).err().unwrap().text,
            "无法确认角色与设置，请重新检查"
        );
    }

    #[test]
    fn service_switches_and_url_edits_clear_credentials_and_reset_effort() {
        let mut form = creating_form();
        form.service_mode = ServiceMode::Existing(1);
        form.new_base_url = "https://example.com/v1".to_string();
        form.api_key = "sk-old".to_string();
        form.reuse = true;
        form.reasoning_effort = Some(ReasoningEffort::High);
        // 切换服务：预填官方地址、清空 Key 与沿用、思考回默认。
        assert!(form.select_service(ServiceMode::New));
        assert_eq!(form.new_base_url, DEFAULT_BASE_URL);
        assert!(form.api_key.is_empty());
        assert!(!form.reuse);
        assert_eq!(form.reasoning_effort, None);
        assert!(!form.select_service(ServiceMode::New));

        // 同源改路径：保留暂填 Key 与沿用选择，思考回默认。
        form.api_key = "sk-new".to_string();
        form.reuse = true;
        form.api_key = "sk-new".to_string();
        form.select_effort(Some(ReasoningEffort::High));
        form.edit_base_url("https://api.deepseek.com/v2".to_string());
        assert_eq!(form.api_key, "sk-new");
        assert!(form.reuse);
        assert_eq!(form.reasoning_effort, None);

        // 换源：清空暂填 Key 与沿用选择，思考回默认。
        form.api_key = "sk-new".to_string();
        form.select_effort(Some(ReasoningEffort::High));
        form.edit_base_url("https://other.example.com/v1".to_string());
        assert!(form.api_key.is_empty());
        assert!(!form.reuse);
        assert_eq!(form.reasoning_effort, None);

        // 地址无效（无法确认同源）：清空暂填 Key 与沿用选择。
        form.api_key = "sk-new".to_string();
        form.set_reuse(true);
        form.api_key = "sk-new".to_string();
        form.edit_base_url("not-a-url".to_string());
        assert!(form.api_key.is_empty());
        assert!(!form.reuse);

        // 改模型：思考回默认，保留 Key。
        form.api_key = "sk-keep".to_string();
        form.select_effort(Some(ReasoningEffort::High));
        form.edit_model("custom-model".to_string());
        assert_eq!(form.model, "custom-model");
        assert_eq!(form.api_key, "sk-keep");
        assert_eq!(form.reasoning_effort, None);

        // 头像 / 流式 / 名称 / Key / 设定。
        form.select_avatar(Avatar::Star);
        assert_eq!(form.avatar.as_str(), "star");
        let stream_before = form.stream_enabled;
        form.toggle_stream();
        assert_eq!(form.stream_enabled, !stream_before);
        form.set_name("名字".to_string());
        assert_eq!(form.name, "名字");
        form.set_api_key("k".to_string());
        assert_eq!(form.api_key, "k");
        form.set_role_prompt("p".to_string());
        assert_eq!(form.role_prompt, "p");
        // 勾选沿用会清空暂填 Key。
        form.set_api_key("k2".to_string());
        form.set_reuse(true);
        assert!(form.api_key.is_empty());
    }

    #[test]
    fn ui_hints_for_reuse_duplicate_and_key_impact() {
        let summary = base_summary();
        assert_eq!(
            reuse_candidate(Some(&summary), "https://example.com/v2").map(|service| service.id),
            Some(2)
        );
        assert_eq!(
            reuse_candidate(Some(&summary), "https://api.deepseek.com/other")
                .map(|service| service.id),
            Some(1)
        );
        assert!(reuse_candidate(Some(&summary), "https://other.example.com/v1").is_none());
        assert!(reuse_candidate(Some(&summary), "not-a-url").is_none());
        assert!(reuse_candidate(None, "https://example.com/v2").is_none());

        assert!(duplicate_service_exists(
            Some(&summary),
            "https://api.deepseek.com"
        ));
        assert!(duplicate_service_exists(
            Some(&summary),
            "https://api.deepseek.com/"
        ));
        assert!(!duplicate_service_exists(
            Some(&summary),
            "https://api.deepseek.com/v2"
        ));
        assert!(!duplicate_service_exists(None, "https://api.deepseek.com"));

        let mut form = creating_form();
        form.service_mode = ServiceMode::Existing(1);
        form.api_key.clear();
        assert_eq!(update_key_affected_roles(Some(&summary), &form), None);
        form.set_api_key("  sk-new  ".to_string());
        assert_eq!(update_key_affected_roles(Some(&summary), &form), Some(1));
        form.service_mode = ServiceMode::New;
        assert_eq!(update_key_affected_roles(Some(&summary), &form), None);
        form.service_mode = ServiceMode::Existing(2);
        assert_eq!(update_key_affected_roles(Some(&summary), &form), None);

        assert_eq!(
            selected_service(Some(&summary), ServiceMode::Existing(1)).map(|service| service.id),
            Some(1)
        );
        assert!(selected_service(Some(&summary), ServiceMode::New).is_none());
        assert!(selected_service(None, ServiceMode::Existing(1)).is_none());
    }

    #[test]
    fn dirty_detects_every_editable_field_and_clean_return() {
        let summary = base_summary();
        let initial = initial_form(Some(&summary), true);
        assert!(!initial.form.is_dirty(&initial));
        fn dirty_after(initial: &InitialForm, mutate: impl FnOnce(&mut RoleForm)) -> bool {
            let mut form = initial.form.clone();
            mutate(&mut form);
            form.is_dirty(initial)
        }
        assert!(!dirty_after(&initial, |_| {}));
        assert!(dirty_after(&initial, |form| form.set_name("改了".into())));
        assert!(dirty_after(&initial, |form| form.select_avatar(Avatar::Star)));
        assert!(dirty_after(&initial, |form| {
            form.select_service(ServiceMode::Existing(1));
        }));
        assert!(dirty_after(&initial, |form| form
            .edit_base_url("https://example.com/v2".into())));
        assert!(dirty_after(&initial, |form| form.set_api_key("sk-temp".into())));
        assert!(dirty_after(&initial, |form| form.set_reuse(true)));
        assert!(dirty_after(&initial, |form| form.edit_model("other".into())));
        assert!(dirty_after(&initial, |form| form
            .select_effort(Some(ReasoningEffort::Low))));
        assert!(dirty_after(&initial, |form| form.toggle_stream()));
        assert!(dirty_after(&initial, |form| form.set_role_prompt("p".into())));
        let mut restored = initial.form.clone();
        restored.set_name("改名".into());
        restored.set_name(initial.form.name.clone());
        assert!(!restored.is_dirty(&initial));
    }

    #[test]
    fn save_effect_covers_saved_rejections_unknown_newer_and_internal() {
        let saved = save_effect(Ok(RoleSaveOutcome::Saved));
        assert!(saved.clear_api_key);
        assert!(saved.close_settings);
        assert!(saved.blur_input);
        assert!(saved.error.is_none());

        let cases = [
            (
                RoleSaveRejection::Invalid,
                ErrorField::All,
                "配置无效，请检查名称、服务、模型和角色设定",
            ),
            (
                RoleSaveRejection::Stale,
                ErrorField::None,
                "设置已变化，请重新读取",
            ),
            (
                RoleSaveRejection::RoleNotFound,
                ErrorField::None,
                "当前角色不存在，请重新读取",
            ),
            (
                RoleSaveRejection::NameInvalid,
                ErrorField::Name,
                "名称包含不支持的字符",
            ),
            (
                RoleSaveRejection::NameDuplicate,
                ErrorField::Name,
                "已有同名角色，请换一个名称",
            ),
            (
                RoleSaveRejection::ServiceRequired,
                ErrorField::Service,
                "请选择模型服务",
            ),
            (
                RoleSaveRejection::ServiceNotFound,
                ErrorField::Service,
                "所选服务不存在，请重新选择",
            ),
            (
                RoleSaveRejection::ServiceDuplicate,
                ErrorField::Service,
                "已有相同地址的服务，请直接选用",
            ),
            (
                RoleSaveRejection::KeyRequired,
                ErrorField::Key,
                "请填写 API Key",
            ),
            (
                RoleSaveRejection::RoleTooLong,
                ErrorField::RolePrompt,
                "角色设定最多 2000 字",
            ),
            (
                RoleSaveRejection::RoleInvalid,
                ErrorField::RolePrompt,
                "角色设定包含不支持的字符",
            ),
            (
                RoleSaveRejection::Storage,
                ErrorField::None,
                "保存失败，请稍后重试",
            ),
            (
                RoleSaveRejection::Busy,
                ErrorField::None,
                "上一条消息仍在等待回复",
            ),
            (
                RoleSaveRejection::ClearInProgress,
                ErrorField::None,
                "正在清除本机历史…",
            ),
            (
                RoleSaveRejection::RolesUnavailable,
                ErrorField::None,
                "无法确认角色与设置，请重新检查",
            ),
        ];
        for (reason, field, text) in cases {
            let effect = save_effect(Ok(RoleSaveOutcome::Rejected(reason)));
            assert!(!effect.clear_api_key, "{reason:?}");
            assert!(!effect.close_settings, "{reason:?}");
            assert!(!effect.blur_input, "{reason:?}");
            let error = effect.error.expect("rejection must show an error");
            assert_eq!(error.field, field, "{reason:?}");
            assert_eq!(error.text, text, "{reason:?}");
        }

        for outcome in [RoleSaveOutcome::Unverifiable, RoleSaveOutcome::Newer] {
            let effect = save_effect(Ok(outcome));
            assert!(!effect.clear_api_key);
            assert!(!effect.close_settings);
            assert!(effect.blur_input);
            assert_eq!(effect.error.unwrap().field, ErrorField::None);
        }
        let internal = save_effect(Err(()));
        assert!(!internal.clear_api_key);
        assert!(!internal.close_settings);
        assert!(!internal.blur_input);
        assert_eq!(internal.error.unwrap().text, "保存失败，请稍后重试");
    }

    #[test]
    fn save_and_back_state_decisions() {
        assert!(!can_start_save(true, false));
        assert!(!can_start_save(false, true));
        assert!(can_start_save(false, false));
        assert!(form_locked(true, false));
        assert!(form_locked(false, true));
        assert!(!form_locked(false, false));

        assert_eq!(back_action(true, true, true), BackAction::Ignore);
        assert_eq!(back_action(false, true, true), BackAction::CloseDialog);
        assert_eq!(back_action(false, false, true), BackAction::OpenDialog);
        assert_eq!(back_action(false, false, false), BackAction::Close);
        assert_eq!(next_dialog_focus(DialogFocus::Cancel), DialogFocus::Discard);
        assert_eq!(next_dialog_focus(DialogFocus::Discard), DialogFocus::Cancel);
    }
}
