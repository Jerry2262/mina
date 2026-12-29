//! 对话页与设置页：只渲染快照并发意图；规则、存档与控制器在各自模块。

use dioxus::prelude::*;

use super::controller::{
    ChatPhase, ChatSnapshot, ConversationView, RetryOutcome, RetryRejection, SaveSettingsOutcome,
    SendOutcome, SendRejection,
};
use super::conversation::Role;
use super::protocol::{SettingsState, DEFAULT_BASE_URL, DEFAULT_MODEL};
use super::store::UnavailableReason;

const STYLE_CSS: &str = include_str!("style.css");
/// 只在可见布局完成后滚动 `.chat-body`；不含任何对话内容。
const SCROLL_TO_LATEST_JS: &str = r#"requestAnimationFrame(function () {
  var body = document.querySelector('.chat-body');
  if (body) { body.scrollTop = body.scrollHeight; }
});"#;

fn send_rejection_text(reason: SendRejection) -> &'static str {
    match reason {
        SendRejection::Empty => "请输入消息",
        SendRejection::TooLong => "单条消息最多 2000 字",
        SendRejection::Busy => "上一条消息仍在等待回复",
        SendRejection::Unavailable => "本机对话不可用",
        SendRejection::NotConfigured => "尚未配置模型 API",
        SendRejection::Config => "模型配置已变化，请重新设置",
        SendRejection::NotSaved => "消息未保存，未发送",
    }
}

fn retry_rejection_text(reason: RetryRejection) -> &'static str {
    match reason {
        RetryRejection::Busy => "上一条消息仍在等待回复",
        RetryRejection::Unavailable => "本机对话不可用",
        RetryRejection::NotConfigured => "尚未配置模型 API",
        RetryRejection::Config => "模型配置已变化，请重新设置",
        RetryRejection::NotSaved => "无法保存到本机",
        RetryRejection::NothingToRetry => "没有可重试的消息",
    }
}

fn unavailable_text(reason: UnavailableReason) -> &'static str {
    match reason {
        UnavailableReason::UnsupportedVersion => "本机对话来自更新版本，当前版本无法打开",
        UnavailableReason::CorruptNotPreserved => "本机对话损坏且无法保留原文件，已停用对话",
        UnavailableReason::Storage => "无法读取本机对话",
    }
}

fn bubble_class(role: Role) -> &'static str {
    match role {
        Role::User => "chat-bubble chat-bubble-user",
        Role::Assistant => "chat-bubble chat-bubble-assistant",
    }
}

/// 对话页。首次进入后保持挂载，返回首页只隐藏；草稿与进行中的请求留在内存中。
#[component]
pub fn ChatPage(
    visible: bool,
    snapshot: Signal<ChatSnapshot>,
    on_open_settings: EventHandler<()>,
    on_back_home: EventHandler<()>,
) -> Element {
    let mut draft = use_signal(String::new);
    let mut notice = use_signal(|| Option::<String>::None);
    let mut sending = use_signal(|| false);

    // 使用当前 Dioxus 移动后端的 WebView 句柄执行静态滚动脚本；不依赖新 Cargo feature。
    let window = dioxus::mobile::use_window();
    let effect_window = window.clone();
    use_effect(move || {
        // 始终读取快照，保持对消息数量、phase 与 turn 变化的订阅；隐藏时不滚动。
        let _ = snapshot();
        if !visible {
            return;
        }
        let _ = effect_window.webview.evaluate_script(SCROLL_TO_LATEST_JS);
    });

    // 首次挂载时启动进程内工作线程并接收快照；页面隐藏期间仍持续更新。
    use_future(move || async move {
        let mut snapshot = snapshot;
        let Some(mut events) = super::start() else {
            return;
        };
        while let Some(next) = events.recv().await {
            snapshot.set(next);
        }
    });

    let snap = snapshot();
    let phase = snap.phase();
    let pending = snap.is_pending();
    let busy = sending() || pending;
    let settings_enabled = snap.settings_enabled() && !sending();
    let messages = snap.messages();
    let unavailable = match &snap.conversation {
        ConversationView::Unavailable(reason) => Some(unavailable_text(*reason)),
        _ => None,
    };
    let failure_text = snap.failure_message().unwrap_or("");
    let corrupted = snap.corrupted();
    let notice_text = notice().unwrap_or_default();
    let draft_value = draft();
    let input_visible = matches!(
        phase,
        ChatPhase::Empty | ChatPhase::Ready | ChatPhase::Failed | ChatPhase::Waiting
    );
    let root_class = if visible {
        "chat-root"
    } else {
        "chat-root chat-hidden"
    };
    let aria_hidden = if visible { "false" } else { "true" };
    let send_disabled = busy || draft_value.trim().is_empty();

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "{root_class}",
            aria_hidden: "{aria_hidden}",

            div {
                class: "chat-top-bar",
                button {
                    class: "chat-back",
                    onclick: move |_| on_back_home.call(()),
                    "‹ 返回"
                }
                div { class: "chat-title", "对话" }
                button {
                    class: "chat-settings-link",
                    disabled: !settings_enabled,
                    onclick: move |_| {
                        if settings_enabled {
                            on_open_settings.call(());
                        }
                    },
                    "设置"
                }
            }

            div {
                class: "chat-body",
                if corrupted {
                    div {
                        class: "chat-banner",
                        "本机对话已损坏，已保留原文件并开启新对话"
                    }
                }
                if !messages.is_empty() {
                    div {
                        class: "chat-messages",
                        for message in messages.iter() {
                            div {
                                key: "{message.id}",
                                class: bubble_class(message.role),
                                "{message.text}"
                            }
                        }
                    }
                }
                if phase == ChatPhase::Loading {
                    div { class: "chat-state", "正在读取本机对话与配置" }
                }
                if phase == ChatPhase::Unavailable {
                    div {
                        class: "chat-state chat-state-error",
                        "{unavailable.unwrap_or(\"\")}"
                    }
                    div {
                        class: "chat-state-actions",
                        button {
                            class: "chat-primary",
                            disabled: !settings_enabled,
                            onclick: move |_| {
                                if settings_enabled {
                                    on_open_settings.call(());
                                }
                            },
                            "打开设置"
                        }
                    }
                }
                if phase == ChatPhase::Unconfigured {
                    div { class: "chat-state", "尚未连接模型" }
                    div {
                        class: "chat-state-actions",
                        button {
                            class: "chat-primary",
                            disabled: !settings_enabled,
                            onclick: move |_| {
                                if settings_enabled {
                                    on_open_settings.call(());
                                }
                            },
                            "去设置"
                        }
                    }
                }
                if phase == ChatPhase::ConfigUnreadable {
                    div { class: "chat-state chat-state-error", "配置不可读，请重新设置" }
                    div {
                        class: "chat-state-actions",
                        button {
                            class: "chat-primary",
                            disabled: !settings_enabled,
                            onclick: move |_| {
                                if settings_enabled {
                                    on_open_settings.call(());
                                }
                            },
                            "去设置"
                        }
                    }
                }
                if phase == ChatPhase::Empty {
                    div { class: "chat-state", "还没有对话，和 mina 说点什么吧" }
                }
                if phase == ChatPhase::Waiting {
                    div { class: "chat-waiting", "正在等待回复…" }
                }
                if phase == ChatPhase::Failed {
                    div { class: "chat-failure", "{failure_text}" }
                    if !busy {
                        button {
                            class: "chat-retry",
                            disabled: sending(),
                            onclick: move |_| {
                                if sending() {
                                    return;
                                }
                                sending.set(true);
                                notice.set(None);
                                let rx = super::request_retry();
                                spawn(async move {
                                    match rx.await {
                                        Ok(RetryOutcome::Accepted { .. }) => {}
                                        Ok(RetryOutcome::Rejected(reason)) => {
                                            notice.set(Some(retry_rejection_text(reason).to_string()));
                                        }
                                        Err(_) => {
                                            notice.set(Some("应用内部错误，请重试".to_string()));
                                        }
                                    }
                                    sending.set(false);
                                });
                            },
                            "重试"
                        }
                    }
                }
            }

            if input_visible {
                div {
                    class: "chat-input-area",
                    if !notice_text.is_empty() {
                        div { class: "chat-notice", "{notice_text}" }
                    }
                    textarea {
                        class: "chat-input",
                        rows: 3,
                        placeholder: "输入消息…",
                        value: "{draft_value}",
                        disabled: busy,
                        oninput: move |event| draft.set(event.value()),
                    }
                    div {
                        class: "chat-input-actions",
                        span { class: "chat-limit-hint", "最多 2000 字" }
                        button {
                            class: "chat-send",
                            disabled: send_disabled,
                            onclick: move |_| {
                                if sending() || snapshot().is_pending() {
                                    return;
                                }
                                let text = draft();
                                if text.trim().is_empty() {
                                    return;
                                }
                                sending.set(true);
                                notice.set(None);
                                let rx = super::request_send(text);
                                spawn(async move {
                                    match rx.await {
                                        Ok(SendOutcome::Accepted { .. }) => {
                                            draft.set(String::new());
                                        }
                                        Ok(SendOutcome::Rejected(reason)) => {
                                            notice.set(Some(send_rejection_text(reason).to_string()));
                                        }
                                        Err(_) => {
                                            notice.set(Some("应用内部错误，请重试".to_string()));
                                        }
                                    }
                                    sending.set(false);
                                });
                            },
                            "发送"
                        }
                    }
                }
            }
            // 返回对话页时重新挂载，触发一次“滚到最新”；隐藏时移除。
            if visible {
                div {
                    class: "chat-scroll-sentinel",
                    aria_hidden: "true",
                    onmounted: move |_| {
                        let _ = window.webview.evaluate_script(SCROLL_TO_LATEST_JS);
                    },
                }
            }
        }
    }
}

/// 设置页：打开时读取当前摘要预填；API Key 只显示本次新输入（单行可见文本，
/// 关闭自动填充、拼写、自动纠正与自动大写，不自动读取剪贴板），已保存密钥不回显；
/// 保存期间禁用输入和返回。
#[component]
pub fn SettingsPage(
    snapshot: Signal<ChatSnapshot>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
    on_saving_change: EventHandler<bool>,
) -> Element {
    let initial = snapshot.peek().settings.clone();
    let (initial_base_url, initial_model) = match initial {
        SettingsState::Ok {
            base_url, model, ..
        } => (base_url, model),
        _ => (DEFAULT_BASE_URL.to_string(), DEFAULT_MODEL.to_string()),
    };
    let mut base_url = use_signal(|| initial_base_url);
    let mut model = use_signal(|| initial_model);
    let mut api_key = use_signal(String::new);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);

    let snap = snapshot();
    let has_saved_key = matches!(&snap.settings, SettingsState::Ok { has_key: true, .. });
    let base_value = base_url();
    let model_value = model();
    let key_value = api_key();
    let error_text = error().unwrap_or_default();
    let save_label = if saving() {
        "正在保存…"
    } else {
        "保存"
    };
    let key_placeholder = if has_saved_key {
        "已保存，留空则保持不变"
    } else {
        "请输入 API Key"
    };

    rsx! {
        div {
            class: "settings-root",
            div {
                class: "settings-top-bar",
                button {
                    class: "settings-back",
                    disabled: saving(),
                    onclick: move |_| {
                        if !saving() {
                            on_close.call(());
                        }
                    },
                    "‹ 返回"
                }
                div { class: "settings-title", "设置" }
                div { class: "settings-top-spacer" }
            }
            div {
                class: "settings-form",
                label {
                    class: "settings-field",
                    div { class: "settings-label", "基础地址" }
                    input {
                        class: "settings-input",
                        r#type: "url",
                        autocomplete: "off",
                        value: "{base_value}",
                        disabled: saving(),
                        oninput: move |event| base_url.set(event.value()),
                    }
                    div {
                        class: "settings-hint",
                        "应用会追加 /chat/completions，只支持 HTTPS"
                    }
                }
                label {
                    class: "settings-field",
                    div { class: "settings-label", "模型名" }
                    input {
                        class: "settings-input",
                        r#type: "text",
                        autocomplete: "off",
                        value: "{model_value}",
                        disabled: saving(),
                        oninput: move |event| model.set(event.value()),
                    }
                }
                label {
                    class: "settings-field",
                    div {
                        class: "settings-label-row",
                        div { class: "settings-label", "API Key" }
                        if has_saved_key {
                            span { class: "settings-key-saved", "已保存" }
                        }
                    }
                    input {
                        class: "settings-input",
                        r#type: "text",
                        autocomplete: "off",
                        autocorrect: "off",
                        autocapitalize: "off",
                        spellcheck: "false",
                        inputmode: "text",
                        placeholder: key_placeholder,
                        value: "{key_value}",
                        disabled: saving(),
                        oninput: move |event| api_key.set(event.value()),
                    }
                }
                if !error_text.is_empty() {
                    div { class: "settings-error", "{error_text}" }
                }
                button {
                    class: "settings-save",
                    disabled: saving(),
                    onclick: move |_| {
                        if saving() {
                            return;
                        }
                        saving.set(true);
                        error.set(None);
                        on_saving_change.call(true);
                        let rx = super::request_save_settings(base_url(), model(), api_key());
                        spawn(async move {
                            let outcome = rx.await;
                            saving.set(false);
                            on_saving_change.call(false);
                            match outcome {
                                Ok(SaveSettingsOutcome::Saved(_)) => {
                                    api_key.set(String::new());
                                    on_saved.call(());
                                }
                                Ok(SaveSettingsOutcome::Invalid) => {
                                    error.set(Some(
                                        "配置无效，请检查基础地址、模型名和 API Key".to_string(),
                                    ));
                                }
                                Ok(SaveSettingsOutcome::KeyRequired) => {
                                    error.set(Some("更换基础地址后需要重新输入 API Key".to_string()));
                                }
                                Ok(SaveSettingsOutcome::Busy) => {
                                    error.set(Some("请求进行中，请稍后再试".to_string()));
                                }
                                Ok(SaveSettingsOutcome::Storage) | Err(_) => {
                                    error.set(Some("保存失败，请稍后重试".to_string()));
                                }
                            }
                        });
                    },
                    "{save_label}"
                }
            }
        }
    }
}
