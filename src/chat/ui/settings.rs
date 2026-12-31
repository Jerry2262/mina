//! 多角色设置页（#29）：编辑当前角色或新建角色。
//! 纯校验与状态决定在 `chat::settings_ui`（主机可测），这里只渲染表单、发保存意图，
//! 并处理焦点/确认框；权威校验与原子持久化仍在协议、控制器与原生层。
//! 样式在 settings.css，复用暖纸 token 与对话页 settings-* 基类。

use std::rc::Rc;

use dioxus::prelude::*;

use super::{back_icon, focus_element};
use crate::chat::protocol::ReasoningEffort;
use crate::chat::settings_ui::{
    self, back_action, can_start_save, displayed_effort, field_invalid, form_locked, initial_form,
    save_effect, BackAction, DialogFocus, ErrorField, RoleSettingsError, ServiceMode,
};
use crate::chat::{request_save_role, Avatar, ChatSnapshot};

const STYLE_CSS: &str = include_str!("settings.css");
/// 返回前/放弃时收起软键盘；只让当前输入控件失焦，不影响其他焦点。
const BLUR_INPUT_JS: &str = r#"var el = document.activeElement;
if (el && (el.tagName === 'TEXTAREA' || el.tagName === 'INPUT' || el.tagName === 'SELECT')) { el.blur(); }"#;
/// 角色设定文本域从 112px 高度随内容增长，达到 200px 上限后内部滚动。
const AUTO_GROW_ROLE_JS: &str = r#"requestAnimationFrame(function () {
  var input = document.querySelector('#settings-role');
  if (!input || !input.offsetParent) { return; }
  input.style.height = 'auto';
  input.style.height = Math.min(Math.max(input.scrollHeight + 2, 112), 200) + 'px';
});"#;

fn invalid_attr(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn refocus(target: Signal<Option<Rc<MountedData>>>) {
    let data = {
        let guard = target.peek();
        (*guard).clone()
    };
    if let Some(data) = data {
        focus_element(data);
    }
}

fn open_confirm(mut confirm_open: Signal<bool>, mut dialog_focus: Signal<DialogFocus>) {
    dialog_focus.set(DialogFocus::Cancel);
    confirm_open.set(true);
}

fn close_confirm(mut confirm_open: Signal<bool>, back_ref: Signal<Option<Rc<MountedData>>>) {
    confirm_open.set(false);
    refocus(back_ref);
}

fn apply_back_action<F: FnOnce()>(
    action: BackAction,
    confirm_open: Signal<bool>,
    dialog_focus: Signal<DialogFocus>,
    back_ref: Signal<Option<Rc<MountedData>>>,
    on_close: EventHandler<()>,
    blur: F,
) {
    match action {
        BackAction::Ignore => {}
        BackAction::CloseDialog => close_confirm(confirm_open, back_ref),
        BackAction::OpenDialog => open_confirm(confirm_open, dialog_focus),
        BackAction::Close => {
            blur();
            on_close.call(());
        }
    }
}

fn avatar_choice(value: &str) -> Avatar {
    Avatar::parse(value).unwrap_or(Avatar::Sun)
}

fn avatar_label(value: &str) -> &'static str {
    match value {
        "moon" => "月",
        "leaf" => "叶",
        "star" => "星",
        _ => "日",
    }
}

fn avatar_option_class(selected: bool, disabled: bool) -> &'static str {
    match (selected, disabled) {
        (true, true) => {
            "role-settings-avatar-option role-settings-avatar-option-selected role-settings-avatar-option-disabled"
        }
        (true, false) => {
            "role-settings-avatar-option role-settings-avatar-option-selected"
        }
        (false, true) => "role-settings-avatar-option role-settings-avatar-option-disabled",
        (false, false) => "role-settings-avatar-option",
    }
}

fn effort_option_class(selected: bool, disabled: bool) -> &'static str {
    match (selected, disabled) {
        (true, true) => {
            "settings-radio-option settings-radio-option-selected settings-radio-option-disabled"
        }
        (true, false) => "settings-radio-option settings-radio-option-selected",
        (false, true) => "settings-radio-option settings-radio-option-disabled",
        (false, false) => "settings-radio-option",
    }
}

/// 思考强度四档选项：DOM id、提交 value、显示标签、对应档位（None 为默认省略）。
const EFFORT_OPTIONS: [(&str, &str, &str, Option<ReasoningEffort>); 4] = [
    ("role-settings-effort-default", "default", "默认", None),
    (
        "role-settings-effort-low",
        "low",
        "低",
        Some(ReasoningEffort::Low),
    ),
    (
        "role-settings-effort-high",
        "high",
        "高",
        Some(ReasoningEffort::High),
    ),
    (
        "role-settings-effort-max",
        "max",
        "最高",
        Some(ReasoningEffort::Max),
    ),
];

const AVATAR_VALUES: [&str; 4] = ["sun", "moon", "leaf", "star"];

fn sun_icon() -> Element {
    rsx! {
        svg {
            class: "role-settings-avatar-icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            circle { cx: "12", cy: "12", r: "4" }
            path { d: "M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41" }
        }
    }
}

fn moon_icon() -> Element {
    rsx! {
        svg {
            class: "role-settings-avatar-icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5Z" }
        }
    }
}

fn leaf_icon() -> Element {
    rsx! {
        svg {
            class: "role-settings-avatar-icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M5 19c0-8 5-13 14-14 1 9-4 14-12 14H5Z" }
            path { d: "M5 19c3-5 6-8 10-10" }
        }
    }
}

fn star_icon() -> Element {
    rsx! {
        svg {
            class: "role-settings-avatar-icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M12 3l2.7 5.6 6.1.9-4.4 4.3 1 6.1L12 17l-5.4 2.9 1-6.1L3.2 9.5l6.1-.9L12 3Z" }
        }
    }
}

fn avatar_icon(value: &str) -> Element {
    match value {
        "moon" => moon_icon(),
        "leaf" => leaf_icon(),
        "star" => star_icon(),
        _ => sun_icon(),
    }
}

fn check_icon() -> Element {
    rsx! {
        svg {
            class: "role-settings-avatar-check",
            view_box: "0 0 24 24",
            width: "16",
            height: "16",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2.5",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M5 12l5 5 9-10" }
        }
    }
}

fn chevron_icon() -> Element {
    rsx! {
        svg {
            class: "role-settings-select-arrow",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M6 9l6 6 6-6" }
        }
    }
}

/// 设置页：编辑当前角色（creating=false）或新建角色（creating=true）。
/// 顶栏返回、系统返回（back_request 递增）与放弃确认共用 `settings_ui::back_action`；
/// 保存中锁定表单与返回，保存结果由 `settings_ui::save_effect` 决定清 Key/回对话/错误，
/// 不发送任何模型请求。
#[component]
pub fn SettingsPage(
    snapshot: Signal<ChatSnapshot>,
    creating: bool,
    back_request: Signal<u64>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
    on_saving_change: EventHandler<bool>,
) -> Element {
    let initial = use_hook(|| {
        let snap = snapshot.peek();
        Rc::new(initial_form(snap.settings.summary(), creating))
    });
    let mut form = use_signal(|| initial.form.clone());
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| Option::<RoleSettingsError>::None);
    let mut confirm_open = use_signal(|| false);
    let mut dialog_focus = use_signal(|| DialogFocus::Cancel);
    let mut last_back = use_signal(|| *back_request.peek());
    let mut back_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut cancel_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut discard_ref = use_signal(|| Option::<Rc<MountedData>>::None);

    let window = dioxus::mobile::use_window();
    let grow_window = window.clone();
    use_effect(move || {
        let _ = form().role_prompt;
        let _ = grow_window.webview.evaluate_script(AUTO_GROW_ROLE_JS);
    });

    // 系统返回：仅处理 back_request 递增；保存中忽略，确认框打开先关，有改动先确认。
    let initial_back = initial.clone();
    let back_window = window.clone();
    use_effect(move || {
        let request = back_request();
        if request == last_back() {
            return;
        }
        last_back.set(request);
        let current = form();
        let action = back_action(saving(), confirm_open(), current.is_dirty(&initial_back));
        apply_back_action(
            action,
            confirm_open,
            dialog_focus,
            back_ref,
            on_close,
            || {
                let _ = back_window.webview.evaluate_script(BLUR_INPUT_JS);
            },
        );
    });

    let editing_id = initial.role_id;
    let expected_version = initial.settings_version;
    let snap = snapshot();
    let summary_opt = snap.settings.summary();
    let form_value = form();
    let name_value = form_value.name.clone();
    let avatar_value = form_value.avatar;
    let mode_value = form_value.service_mode;
    let new_base_url_value = form_value.new_base_url.clone();
    let api_key_value = form_value.api_key.clone();
    let reuse_value = form_value.reuse;
    let model_value = form_value.model.clone();
    let prompt_value = form_value.role_prompt.clone();
    let stream_on = form_value.stream_enabled;
    let saving_value = saving();
    let confirm_value = confirm_open();
    let locked = form_locked(saving_value, confirm_value);
    let title = initial.title.clone();

    let allow_none = settings_ui::none_service_option_allowed(&initial, creating);
    let services = summary_opt
        .map(|summary| summary.services.as_slice())
        .unwrap_or(&[]);
    let service_value = match mode_value {
        ServiceMode::None => "none".to_string(),
        ServiceMode::Existing(id) => format!("existing:{id}"),
        ServiceMode::New => "new".to_string(),
    };
    let reuse_candidate = settings_ui::reuse_candidate(summary_opt, &new_base_url_value);
    let reuse_label = reuse_candidate
        .map(|service| format!("沿用 {} 的已保存凭据（独立保存）", service.base_url));
    let reuse_effective = reuse_value && reuse_candidate.is_some();
    let duplicate_service = settings_ui::duplicate_service_exists(summary_opt, &new_base_url_value);
    let selected_service = settings_ui::selected_service(summary_opt, mode_value);
    let key_saved = selected_service
        .map(|service| service.has_key)
        .unwrap_or(false);
    let key_warning_count = settings_ui::update_key_affected_roles(summary_opt, &form_value);
    let key_placeholder = if key_saved {
        "已保存，留空保持不变"
    } else {
        "请输入 API Key"
    };
    let key_required_hint = match mode_value {
        ServiceMode::Existing(_) if !key_saved => Some("此服务尚未保存 API Key，请填写。"),
        ServiceMode::New if !reuse_effective => Some("新服务必须填写 API Key。"),
        _ => None,
    };
    let prompt_subject = if !name_value.trim().is_empty() {
        name_value.trim()
    } else if creating {
        "这个角色"
    } else {
        initial.form.name.as_str()
    };
    let prompt_hint =
        format!("描述你希望 {prompt_subject} 保持的身份、语气或回答方式；留空则使用默认设置。");
    let effort_target = settings_ui::effort_target(summary_opt, &form_value);
    let effort_shown = displayed_effort(effort_target, form_value.reasoning_effort);
    let effort_disabled = locked || !effort_target;
    let effort_group_disabled = if effort_disabled { "true" } else { "false" };
    let effort_describedby = if effort_target {
        "role-settings-effort-helper"
    } else {
        "role-settings-effort-unavailable"
    };
    let stream_state = if stream_on {
        "开 · 全部角色"
    } else {
        "关 · 全部角色"
    };
    let stream_checked = if stream_on { "true" } else { "false" };
    let stream_switch_class = if stream_on {
        "settings-switch settings-switch-on"
    } else {
        "settings-switch"
    };
    let save_label = if saving_value {
        "正在保存…"
    } else {
        "保存"
    };
    let error_value = error();
    let name_invalid = field_invalid(error_value.as_ref(), ErrorField::Name);
    let service_invalid = field_invalid(error_value.as_ref(), ErrorField::Service);
    let key_invalid = field_invalid(error_value.as_ref(), ErrorField::Key);
    let model_invalid = field_invalid(error_value.as_ref(), ErrorField::Model);
    let effort_invalid = field_invalid(error_value.as_ref(), ErrorField::Effort);
    let role_invalid = field_invalid(error_value.as_ref(), ErrorField::RolePrompt);
    let name_invalid_attr = invalid_attr(name_invalid);
    let service_invalid_attr = invalid_attr(service_invalid);
    let key_invalid_attr = invalid_attr(key_invalid);
    let model_invalid_attr = invalid_attr(model_invalid);
    let effort_invalid_attr = invalid_attr(effort_invalid);
    let role_invalid_attr = invalid_attr(role_invalid);
    let error_node = error_value.map(|error| {
        let text = error.text;
        rsx! {
            div {
                id: "role-settings-error",
                class: "settings-error role-settings-error",
                role: "alert",
                aria_live: "assertive",
                "{text}"
            }
        }
    });
    let dialog_body = if creating {
        "返回后，不会创建新角色。"
    } else {
        "返回后，本次修改不会保存。"
    };

    let avatar_options = AVATAR_VALUES.into_iter().map(|value| {
        let selected = avatar_value.as_str() == value;
        let class = avatar_option_class(selected, locked);
        let label = avatar_label(value);
        let icon = avatar_icon(value);
        rsx! {
            label {
                key: "{value}",
                class: "{class}",
                input {
                    class: "sr-only settings-radio-input",
                    r#type: "radio",
                    name: "role-settings-avatar",
                    value: "{value}",
                    checked: selected,
                    disabled: locked,
                    onchange: move |_| {
                        if !locked {
                            let mut next = form();
                            next.select_avatar(avatar_choice(value));
                            form.set(next);
                            error.set(None);
                        }
                    },
                    onclick: move |_| {
                        if !locked {
                            let mut next = form();
                            next.select_avatar(avatar_choice(value));
                            form.set(next);
                            error.set(None);
                        }
                    },
                }
                {icon}
                span { class: "settings-radio-text", "{label}" }
                if selected {
                    {check_icon()}
                }
            }
        }
    });

    let service_options = services.iter().map(|service| {
        let id = service.id;
        let value = format!("existing:{id}");
        let selected = mode_value == ServiceMode::Existing(id);
        let label = service.base_url.clone();
        rsx! {
            option {
                key: "{id}",
                value: "{value}",
                selected: selected,
                "{label}"
            }
        }
    });

    let effort_options = EFFORT_OPTIONS
        .into_iter()
        .map(|(id, value, label, option)| {
            let selected = effort_shown == option;
            let disabled = effort_disabled;
            let class = effort_option_class(selected, disabled);
            rsx! {
                label {
                    key: "{id}",
                    class: "{class}",
                    input {
                        id: "{id}",
                        class: "sr-only settings-radio-input",
                        r#type: "radio",
                        name: "role-settings-effort",
                        value: "{value}",
                        checked: selected,
                        disabled: disabled,
                        onchange: move |_| {
                            if !disabled {
                                let mut next = form();
                                next.select_effort(option);
                                form.set(next);
                                error.set(None);
                            }
                        },
                        onclick: move |_| {
                            if !disabled {
                                let mut next = form();
                                next.select_effort(option);
                                form.set(next);
                                error.set(None);
                            }
                        },
                    }
                    span { class: "settings-radio-mark", aria_hidden: "true" }
                    span { class: "settings-radio-text", "{label}" }
                }
            }
        });

    let initial_click = initial.clone();
    let click_window = window.clone();
    let discard_window = window.clone();
    let save_window = window.clone();

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "settings-root role-settings-root",
            div {
                class: "settings-top-bar",
                button {
                    class: "icon-button settings-back",
                    r#type: "button",
                    aria_label: "返回对话",
                    disabled: locked,
                    onmounted: move |event| back_ref.set(Some(event.data())),
                    onclick: move |_| {
                        let values = form();
                        let action = back_action(
                            saving(),
                            confirm_open(),
                            values.is_dirty(&initial_click),
                        );
                        apply_back_action(
                            action,
                            confirm_open,
                            dialog_focus,
                            back_ref,
                            on_close,
                            || {
                                let _ = click_window.webview.evaluate_script(BLUR_INPUT_JS);
                            },
                        );
                    },
                    {back_icon()}
                }
                h1 {
                    class: "page-title",
                    "tabindex": "-1",
                    onmounted: move |event| focus_element(event.data()),
                    "{title}"
                }
            }
            div {
                class: "settings-form",
                div {
                    class: "settings-field",
                    label {
                        class: "settings-label",
                        r#for: "role-settings-name",
                        "名称"
                    }
                    input {
                        id: "role-settings-name",
                        class: "settings-input",
                        r#type: "text",
                        autocomplete: "off",
                        aria_invalid: "{name_invalid_attr}",
                        aria_describedby: "role-settings-name-hint",
                        value: "{name_value}",
                        disabled: locked,
                        oninput: move |event| {
                            let mut next = form();
                            next.set_name(event.value());
                            form.set(next);
                            error.set(None);
                        },
                    }
                    div {
                        id: "role-settings-name-hint",
                        class: "settings-hint",
                        "1–20 个字，不能与其他角色同名"
                    }
                }
                div {
                    class: "settings-field",
                    div {
                        id: "role-settings-avatar-label",
                        class: "settings-label",
                        "头像"
                    }
                    div {
                        class: "role-settings-avatar-options",
                        role: "radiogroup",
                        aria_labelledby: "role-settings-avatar-label",
                        {avatar_options}
                    }
                }
                div {
                    class: "settings-field",
                    label {
                        class: "settings-label",
                        r#for: "role-settings-service",
                        "模型服务"
                    }
                    div {
                        class: "role-settings-select-wrap",
                        select {
                            id: "role-settings-service",
                            class: "settings-input role-settings-select",
                            value: "{service_value}",
                            disabled: locked,
                            aria_invalid: "{service_invalid_attr}",
                            aria_describedby: "role-settings-service-hint",
                            onchange: move |event| {
                                let value = event.value();
                                let next_mode = if value == "new" {
                                    Some(ServiceMode::New)
                                } else if value == "none" {
                                    Some(ServiceMode::None)
                                } else if let Some(rest) = value.strip_prefix("existing:") {
                                    rest.parse::<u64>().ok().map(ServiceMode::Existing)
                                } else {
                                    None
                                };
                                let Some(next_mode) = next_mode else {
                                    return;
                                };
                                let mut next = form();
                                if !next.select_service(next_mode) {
                                    return;
                                }
                                form.set(next);
                                error.set(None);
                            },
                            if allow_none {
                                option {
                                    value: "none",
                                    selected: mode_value == ServiceMode::None,
                                    "不使用模型服务"
                                }
                            }
                            {service_options}
                            option {
                                value: "new",
                                selected: mode_value == ServiceMode::New,
                                "新建服务…"
                            }
                        }
                        {chevron_icon()}
                    }
                    if mode_value == ServiceMode::New {
                        label {
                            class: "settings-label role-settings-sub-label",
                            r#for: "role-settings-base-url",
                            "新服务地址"
                        }
                        input {
                            id: "role-settings-base-url",
                            class: "settings-input",
                            r#type: "url",
                            autocomplete: "off",
                            aria_invalid: "{service_invalid_attr}",
                            aria_describedby: "role-settings-base-url-hint",
                            value: "{new_base_url_value}",
                            disabled: locked,
                            oninput: move |event| {
                                let mut next = form();
                                next.edit_base_url(event.value());
                                form.set(next);
                                error.set(None);
                            },
                        }
                        div {
                            id: "role-settings-base-url-hint",
                            class: "settings-hint",
                            "应用会追加 /chat/completions，只支持 HTTPS"
                        }
                        if duplicate_service {
                            div {
                                class: "role-settings-warning",
                                role: "status",
                                aria_live: "polite",
                                "已有相同地址的服务，可直接选用已有服务。"
                            }
                        }
                    } else if mode_value == ServiceMode::None {
                        div {
                            id: "role-settings-service-hint",
                            class: "settings-hint",
                            "不配置服务时无法发送消息；只有未配置的默认角色可保存此状态。"
                        }
                    }
                    if mode_value != ServiceMode::None {
                        div {
                            class: "settings-hint",
                            "下次发送或重试会把此角色的设定和选中历史交给所选服务"
                        }
                    }
                }
                if mode_value != ServiceMode::None {
                    div {
                        class: "settings-field",
                        div {
                            class: "settings-label-row",
                            label {
                                class: "settings-label",
                                r#for: "role-settings-api-key",
                                "API Key"
                            }
                            if key_saved {
                                span { class: "settings-key-saved", "已保存" }
                            }
                        }
                        if mode_value == ServiceMode::New {
                            if let Some(label) = reuse_label {
                                label {
                                    class: "role-settings-reuse",
                                    input {
                                        r#type: "checkbox",
                                        checked: reuse_value,
                                        disabled: locked,
                                        aria_describedby: "role-settings-reuse-hint",
                                        onchange: move |event| {
                                            if locked {
                                                return;
                                            }
                                            let mut next = form();
                                            next.set_reuse(event.checked());
                                            form.set(next);
                                            error.set(None);
                                        },
                                    }
                                    span { "{label}" }
                                }
                                div {
                                    id: "role-settings-reuse-hint",
                                    class: "settings-hint",
                                    "原服务的凭据会复制为新服务的独立凭据，之后可分别更换。"
                                }
                            }
                        }
                        if reuse_effective {
                            div {
                                id: "role-settings-api-key-reuse",
                                class: "settings-hint",
                                "使用已保存的凭据，无需重新输入。"
                            }
                        } else {
                            input {
                                id: "role-settings-api-key",
                                class: "settings-input",
                                r#type: "text",
                                autocomplete: "off",
                                autocorrect: "off",
                                autocapitalize: "off",
                                spellcheck: "false",
                                inputmode: "text",
                                aria_invalid: "{key_invalid_attr}",
                                aria_describedby: "role-settings-api-key-hint",
                                placeholder: "{key_placeholder}",
                                value: "{api_key_value}",
                                disabled: locked,
                                oninput: move |event| {
                                    let mut next = form();
                                    next.set_api_key(event.value());
                                    form.set(next);
                                    error.set(None);
                                },
                            }
                        }
                        if let Some(hint) = key_required_hint {
                            div {
                                id: "role-settings-api-key-hint",
                                class: "settings-hint",
                                "{hint}"
                            }
                        }
                        if let Some(count) = key_warning_count {
                            div {
                                class: "role-settings-warning",
                                role: "status",
                                aria_live: "polite",
                                "会影响使用此服务的 {count} 个角色"
                            }
                        }
                    }
                }
                div {
                    class: "settings-field",
                    label {
                        class: "settings-label",
                        r#for: "role-settings-model",
                        "模型名"
                    }
                    input {
                        id: "role-settings-model",
                        class: "settings-input",
                        r#type: "text",
                        autocomplete: "off",
                        aria_invalid: "{model_invalid_attr}",
                        value: "{model_value}",
                        disabled: locked,
                        oninput: move |event| {
                            let mut next = form();
                            next.edit_model(event.value());
                            form.set(next);
                            error.set(None);
                        },
                    }
                }
                div {
                    class: "settings-field role-settings-effort-field",
                    div {
                        id: "role-settings-effort-label",
                        class: "settings-label",
                        "思考强度"
                    }
                    div {
                        class: "settings-radio-options",
                        role: "radiogroup",
                        aria_labelledby: "role-settings-effort-label",
                        aria_describedby: "{effort_describedby}",
                        aria_disabled: "{effort_group_disabled}",
                        aria_invalid: "{effort_invalid_attr}",
                        {effort_options}
                    }
                    if effort_target {
                        div {
                            id: "role-settings-effort-helper",
                            class: "settings-hint",
                            "模型默认档位为高。"
                        }
                    } else {
                        div {
                            id: "role-settings-effort-unavailable",
                            class: "settings-effort-notice",
                            role: "status",
                            aria_live: "polite",
                            "仅 DeepSeek 官方 Flash 支持此设置。"
                        }
                    }
                }
                div {
                    class: "settings-field",
                    div {
                        class: "settings-label-row",
                        label {
                            class: "settings-label",
                            r#for: "settings-streaming",
                            "流式输出"
                        }
                        div {
                            class: "settings-toggle-group",
                            span { class: "settings-toggle-state", "{stream_state}" }
                            button {
                                id: "settings-streaming",
                                class: "{stream_switch_class}",
                                r#type: "button",
                                role: "switch",
                                aria_checked: "{stream_checked}",
                                aria_label: "流式输出",
                                aria_describedby: "role-settings-stream-hint",
                                disabled: locked,
                                onclick: move |_| {
                                    if !locked {
                                        let mut next = form();
                                        next.toggle_stream();
                                        form.set(next);
                                        error.set(None);
                                    }
                                },
                                span {
                                    class: "settings-switch-track",
                                    span { class: "settings-switch-knob" }
                                }
                            }
                        }
                    }
                    div {
                        id: "role-settings-stream-hint",
                        class: "settings-hint",
                        "影响全部角色：开启后逐步显示回复，关闭后一次显示完整回复。"
                    }
                }
                div {
                    class: "settings-field",
                    label {
                        class: "settings-label",
                        r#for: "settings-role",
                        "角色设定"
                    }
                    textarea {
                        id: "settings-role",
                        class: "settings-textarea",
                        placeholder: "例如：说话温和、简洁的陪伴者。",
                        aria_invalid: "{role_invalid_attr}",
                        aria_describedby: "role-settings-prompt-hint role-settings-prompt-limit",
                        value: "{prompt_value}",
                        disabled: locked,
                        oninput: move |event| {
                            let mut next = form();
                            next.set_role_prompt(event.value());
                            form.set(next);
                            error.set(None);
                        },
                    }
                    div {
                        id: "role-settings-prompt-hint",
                        class: "settings-hint",
                        "{prompt_hint}"
                    }
                    div {
                        id: "role-settings-prompt-limit",
                        class: "settings-hint",
                        "最多 2000 字"
                    }
                }
                {error_node}
                button {
                    class: "settings-save primary-button",
                    r#type: "button",
                    disabled: locked,
                    onclick: move |_| {
                        if !can_start_save(saving(), confirm_open()) {
                            return;
                        }
                        let current = form();
                        let validation = {
                            let snap = snapshot.peek();
                            settings_ui::validate_form(
                                &current,
                                snap.settings.summary(),
                                editing_id,
                                expected_version,
                            )
                        };
                        let draft = match validation {
                            Ok(draft) => draft,
                            Err(error_value) => {
                                error.set(Some(error_value));
                                return;
                            }
                        };
                        error.set(None);
                        saving.set(true);
                        on_saving_change.call(true);
                        let rx = request_save_role(draft);
                        let save_window = save_window.clone();
                        spawn(async move {
                            let effect = save_effect(rx.await.map_err(|_| ()));
                            saving.set(false);
                            on_saving_change.call(false);
                            if effect.blur_input {
                                let _ = save_window.webview.evaluate_script(BLUR_INPUT_JS);
                            }
                            if effect.clear_api_key {
                                let mut next = form();
                                next.set_api_key(String::new());
                                form.set(next);
                            }
                            if let Some(error_value) = effect.error {
                                error.set(Some(error_value));
                            }
                            if effect.close_settings {
                                on_saved.call(());
                            }
                        });
                    },
                    "{save_label}"
                }
            }
            if confirm_value {
                div {
                    class: "role-settings-dialog-backdrop",
                    onclick: move |_| close_confirm(confirm_open, back_ref),
                    div {
                        class: "role-settings-dialog",
                        role: "dialog",
                        aria_modal: "true",
                        aria_labelledby: "role-settings-confirm-title",
                        aria_describedby: "role-settings-confirm-body",
                        onclick: move |event| event.stop_propagation(),
                        onkeydown: move |event| match event.key() {
                            Key::Escape => {
                                event.prevent_default();
                                close_confirm(confirm_open, back_ref);
                            }
                            Key::Tab => {
                                event.prevent_default();
                                let next = settings_ui::next_dialog_focus(dialog_focus());
                                dialog_focus.set(next);
                                let target = match next {
                                    DialogFocus::Cancel => {
                                        let guard = cancel_ref.peek();
                                        (*guard).clone()
                                    }
                                    DialogFocus::Discard => {
                                        let guard = discard_ref.peek();
                                        (*guard).clone()
                                    }
                                };
                                if let Some(target) = target {
                                    focus_element(target);
                                }
                            }
                            _ => {}
                        },
                        h2 {
                            id: "role-settings-confirm-title",
                            class: "role-settings-dialog-title",
                            "放弃未保存的更改？"
                        }
                        p {
                            id: "role-settings-confirm-body",
                            class: "role-settings-dialog-body",
                            "{dialog_body}"
                        }
                        div {
                            class: "role-settings-dialog-actions",
                            button {
                                class: "secondary-button",
                                r#type: "button",
                                onmounted: move |event| {
                                    cancel_ref.set(Some(event.data()));
                                    focus_element(event.data());
                                },
                                onfocus: move |_| dialog_focus.set(DialogFocus::Cancel),
                                onclick: move |_| close_confirm(confirm_open, back_ref),
                                "继续编辑"
                            }
                            button {
                                class: "primary-button role-settings-discard",
                                r#type: "button",
                                onmounted: move |event| discard_ref.set(Some(event.data())),
                                onfocus: move |_| dialog_focus.set(DialogFocus::Discard),
                                onclick: move |_| {
                                    confirm_open.set(false);
                                    let _ = discard_window.webview.evaluate_script(BLUR_INPUT_JS);
                                    on_close.call(());
                                },
                                "放弃更改"
                            }
                        }
                    }
                }
            }
        }
    }
}
