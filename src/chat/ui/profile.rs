//! 个人档案页（#30）：查看、编辑并保存所有角色共用的手填档案。
//! 纯校验与状态决定在 `chat::profile_ui`（主机可测），这里只渲染页面并调用
//! 读取/保存意图；档案读取、保存与权威校验在控制器、协议与原生层。
//! 样式在 profile.css，复用暖纸 token 与对话页 settings-* 基类。

use dioxus::prelude::*;

use super::{back_icon, focus_element};
use crate::chat::profile_ui::{
    self, back_action, can_save, form_locked, is_dirty, next_page_epoch, read_effect, save_effect,
    BackAction, LoadState, ReadEffect,
};
use crate::chat::{request_profile, request_save_profile, ProfileReadOutcome, ProfileSaveOutcome};

const STYLE_CSS: &str = include_str!("profile.css");
/// 返回/保存成功前收起软键盘；只让当前输入控件失焦，不影响其他焦点。
const BLUR_INPUT_JS: &str = r#"var el = document.activeElement;
if (el && (el.tagName === 'TEXTAREA' || el.tagName === 'INPUT' || el.tagName === 'SELECT')) { el.blur(); }"#;
/// 档案文本域从 112px 高度随内容增长，达到 200px 上限后内部滚动。
const AUTO_GROW_PROFILE_JS: &str = r#"requestAnimationFrame(function () {
  var input = document.querySelector('#profile-text');
  if (!input || !input.offsetParent) { return; }
  input.style.height = 'auto';
  input.style.height = Math.min(Math.max(input.scrollHeight + 2, 112), 200) + 'px';
});"#;

/// 读取档案并应用结果；旧页面 epoch 的迟到读取由 `read_effect` 丢弃。
async fn load_profile(
    page_epoch: Signal<u64>,
    mut load_state: Signal<LoadState>,
    mut text: Signal<String>,
    mut saved_text: Signal<String>,
    mut error: Signal<Option<&'static str>>,
) {
    let response_epoch = page_epoch();
    load_state.set(LoadState::Loading);
    error.set(None);
    // 读取中/读取失败不显示旧档案。
    text.set(String::new());
    saved_text.set(String::new());
    let outcome = match request_profile().await {
        Ok(outcome) => outcome,
        Err(_) => ProfileReadOutcome::Unavailable,
    };
    match read_effect(response_epoch, page_epoch(), outcome) {
        ReadEffect::Ignore => {}
        ReadEffect::Fill(value) => {
            text.set(value.clone());
            saved_text.set(value);
            load_state.set(LoadState::Loaded);
            error.set(None);
        }
        ReadEffect::Fail(message) => {
            load_state.set(LoadState::Failed(message));
        }
        ReadEffect::Takeover => {
            load_state.set(LoadState::Takeover);
        }
    }
}

/// 返回对话：递增页面 epoch 丢弃迟到结果、收键盘后通知 app 关闭页面。
fn leave_profile<F: FnOnce()>(mut page_epoch: Signal<u64>, on_close: EventHandler<()>, blur: F) {
    page_epoch.set(next_page_epoch(page_epoch()));
    blur();
    on_close.call(());
}

/// 个人档案页：独立次级页，无未保存确认；保存中锁定字段、保存与返回。
#[component]
pub fn ProfilePage(
    back_request: Signal<u64>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
    on_saving_change: EventHandler<bool>,
) -> Element {
    let mut page_epoch = use_signal(|| 1u64);
    let mut load_state = use_signal(|| LoadState::Loading);
    let mut text = use_signal(String::new);
    let mut saved_text = use_signal(String::new);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| Option::<&'static str>::None);
    let mut last_back = use_signal(|| *back_request.peek());

    let window = dioxus::mobile::use_window();
    let grow_window = window.clone();
    use_effect(move || {
        let _ = text();
        let _ = grow_window.webview.evaluate_script(AUTO_GROW_PROFILE_JS);
    });

    // 打开页面即读取已保存档案；离开/重试由页面 epoch 丢弃旧响应。
    use_future(move || load_profile(page_epoch, load_state, text, saved_text, error));

    // 系统返回：保存中忽略；其余直接收键盘并返回，未保存编辑舍弃、不弹确认。
    let back_window = window.clone();
    use_effect(move || {
        let request = back_request();
        if request == last_back() {
            return;
        }
        last_back.set(request);
        let action = back_action(saving(), is_dirty(&saved_text(), &text()));
        if action == BackAction::Leave {
            leave_profile(page_epoch, on_close, || {
                let _ = back_window.webview.evaluate_script(BLUR_INPUT_JS);
            });
        }
    });

    let state_value = load_state();
    let text_value = text();
    let saving_value = saving();
    let error_value = error();
    let locked = form_locked(&state_value, saving_value);
    let save_enabled = can_save(&state_value, saving_value);
    let loading = matches!(&state_value, LoadState::Loading | LoadState::Takeover);
    let failed_text = match &state_value {
        LoadState::Failed(message) => Some(*message),
        _ => None,
    };
    let save_label = if saving_value {
        "正在保存…"
    } else {
        "保存"
    };
    let invalid_attr = if error_value.is_some() {
        "true"
    } else {
        "false"
    };
    let describedby = if error_value.is_some() {
        "profile-limit profile-hint profile-error"
    } else {
        "profile-limit profile-hint"
    };
    let error_node = error_value.map(|message| {
        rsx! {
            div {
                id: "profile-error",
                class: "settings-error profile-error",
                role: "alert",
                aria_live: "assertive",
                "{message}"
            }
        }
    });

    let click_window = window.clone();
    let save_window = window.clone();

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "settings-root profile-root",
            div {
                class: "settings-top-bar",
                button {
                    class: "icon-button settings-back",
                    r#type: "button",
                    aria_label: "返回对话",
                    disabled: saving_value,
                    onclick: move |_| {
                        let action = back_action(saving(), is_dirty(&saved_text(), &text()));
                        if action == BackAction::Leave {
                            leave_profile(page_epoch, on_close, || {
                                let _ = click_window.webview.evaluate_script(BLUR_INPUT_JS);
                            });
                        }
                    },
                    {back_icon()}
                }
                h1 {
                    class: "page-title profile-title",
                    "tabindex": "-1",
                    onmounted: move |event| focus_element(event.data()),
                    "个人档案"
                }
            }
            div {
                class: "settings-form profile-form",
                div {
                    class: "profile-notes",
                    p {
                        class: "settings-hint profile-note",
                        "所有角色共用这份档案。下次发送或重试时，内容会随请求发送给该角色使用的模型服务；上下文较长时可能因预算不足未带入，可在「最近请求」查看。"
                    }
                    p {
                        class: "settings-hint profile-note",
                        "只有你能修改；角色不会从聊天中自动提取或写入。已发往服务的内容无法撤回。"
                    }
                }
                if loading {
                    div {
                        class: "profile-state",
                        role: "status",
                        aria_live: "polite",
                        "正在读取个人档案…"
                    }
                }
                if let Some(message) = failed_text {
                    div {
                        class: "settings-error profile-read-error",
                        role: "alert",
                        aria_live: "assertive",
                        "{message}"
                    }
                    button {
                        class: "secondary-button profile-retry",
                        r#type: "button",
                        disabled: saving_value,
                        onclick: move |_| {
                            let next = next_page_epoch(page_epoch());
                            page_epoch.set(next);
                            spawn(load_profile(
                                page_epoch,
                                load_state,
                                text,
                                saved_text,
                                error,
                            ));
                        },
                        "重新读取"
                    }
                }
                div {
                    class: "settings-field",
                    label {
                        class: "settings-label",
                        r#for: "profile-text",
                        "档案内容"
                    }
                    textarea {
                        id: "profile-text",
                        class: "settings-textarea",
                        placeholder: "例如：可以叫我小林；我不吃辣；回答尽量简洁。",
                        aria_invalid: "{invalid_attr}",
                        aria_describedby: "{describedby}",
                        value: "{text_value}",
                        disabled: locked,
                        oninput: move |event| {
                            if form_locked(&load_state(), saving()) {
                                return;
                            }
                            text.set(event.value());
                            error.set(None);
                        },
                    }
                    div {
                        id: "profile-limit",
                        class: "settings-hint",
                        "最多 1000 字"
                    }
                    div {
                        id: "profile-hint",
                        class: "settings-hint",
                        "留空保存即清空档案；不会删除聊天记录、角色设定或模型配置。"
                    }
                }
                {error_node}
                button {
                    class: "settings-save primary-button profile-save",
                    r#type: "button",
                    disabled: !save_enabled,
                    onclick: move |_| {
                        if !can_save(&load_state(), saving()) {
                            return;
                        }
                        let normalized = match profile_ui::validate_profile(&text()) {
                            Ok(normalized) => normalized,
                            Err(message) => {
                                error.set(Some(message));
                                return;
                            }
                        };
                        error.set(None);
                        saving.set(true);
                        on_saving_change.call(true);
                        let response_epoch = page_epoch();
                        let rx = request_save_profile(normalized);
                        let save_window = save_window.clone();
                        spawn(async move {
                            let outcome = match rx.await {
                                Ok(outcome) => outcome,
                                Err(_) => ProfileSaveOutcome::Busy,
                            };
                            let effect = save_effect(response_epoch, page_epoch(), outcome);
                            saving.set(false);
                            on_saving_change.call(false);
                            if effect.blur_input {
                                let _ = save_window.webview.evaluate_script(BLUR_INPUT_JS);
                            }
                            if effect.clear_input {
                                text.set(String::new());
                                saved_text.set(String::new());
                            }
                            if let Some(message) = effect.error {
                                error.set(Some(message));
                            }
                            if effect.takeover {
                                load_state.set(LoadState::Takeover);
                            }
                            if effect.close {
                                on_saved.call(());
                            }
                        });
                    },
                    "{save_label}"
                }
            }
        }
    }
}
