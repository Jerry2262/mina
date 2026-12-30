//! 对话页与设置页：只渲染快照并发意图；规则、存档与控制器在各自模块。

use std::rc::Rc;

use dioxus::prelude::*;

use super::controller::{
    ChatPhase, ChatSnapshot, ConversationView, RetryOutcome, RetryRejection, SaveSettingsOutcome,
    SendOutcome, SendRejection, StreamProjectionState,
};
use super::conversation::{ErrorCode, Role, Turn};
use super::protocol::{
    is_reasoning_effort_target, ReasoningEffort, ReasoningEffortUpdate, SettingsState,
    DEFAULT_BASE_URL, DEFAULT_MODEL,
};
use super::store::UnavailableReason;

const STYLE_CSS: &str = include_str!("style.css");
/// 仅在用户位于底部时跟随最新内容；跟随状态只由底部位置或用户实际向上滚动改变，
/// 不被输入法/布局/程序化滚动等非用户 scroll 事件误清；MutationObserver 在内容
/// 变更布局后补一次跟随。上滚后不再强制拉回，完成后也不强行跳回；不含对话内容。
const FOLLOW_LATEST_JS: &str = r#"requestAnimationFrame(function () {
  var body = document.querySelector('.chat-body');
  if (!body) { return; }
  if (body.dataset.minaFollowBound !== '1') {
    body.dataset.minaFollowBound = '1';
    body.dataset.minaFollowBottom = '1';
    body.__minaLastTop = body.scrollTop;
    body.__minaLastHeight = body.clientHeight;
    var markUserScroll = function () {
      body.__minaUserScrolling = true;
      clearTimeout(body.__minaUserScrollTimer);
      body.__minaUserScrollTimer = setTimeout(function () {
        body.__minaUserScrolling = false;
        body.__minaScrollToLatest(false);
      }, 180);
    };
    body.__minaScrollToLatest = function (force) {
      if (force) {
        body.dataset.minaFollowBottom = '1';
        body.__minaUserScrolling = false;
        clearTimeout(body.__minaUserScrollTimer);
      } else if (body.dataset.minaFollowBottom !== '1' || body.__minaUserScrolling === true) {
        return;
      }
      body.scrollTop = body.scrollHeight;
      body.__minaLastTop = body.scrollTop;
    };
    var scheduleFollow = function () {
      if (body.__minaFollowScheduled) { return; }
      body.__minaFollowScheduled = true;
      requestAnimationFrame(function () {
        body.__minaFollowScheduled = false;
        body.__minaScrollToLatest(false);
      });
    };
    body.addEventListener('touchmove', markUserScroll, { passive: true });
    body.addEventListener('wheel', markUserScroll, { passive: true });
    body.addEventListener('scroll', function () {
      var top = body.scrollTop;
      var height = body.clientHeight;
      var near = body.scrollHeight - top - height <= 48;
      var resized = body.__minaLastHeight !== undefined && body.__minaLastHeight !== height;
      if (near) {
        body.dataset.minaFollowBottom = '1';
      } else if (!resized && (body.__minaUserScrolling === true
                 || (typeof body.__minaLastTop === 'number' && top < body.__minaLastTop - 1))) {
        body.dataset.minaFollowBottom = '0';
      }
      body.__minaLastTop = top;
      body.__minaLastHeight = height;
      if (body.__minaUserScrolling === true) { markUserScroll(); }
    }, { passive: true });
    new MutationObserver(function () {
      scheduleFollow();
    }).observe(body, { childList: true, subtree: true, characterData: true });
  }
  if (body.__minaScrollToLatest) {
    body.__minaScrollToLatest(false);
  }
});"#;
/// 新发送/手动重试进入等待时滚到最新并恢复跟随；沿用 #13 的发送后可见性。
const FORCE_LATEST_JS: &str = r#"requestAnimationFrame(function () {
  var body = document.querySelector('.chat-body');
  if (!body) { return; }
  if (body.__minaScrollToLatest) {
    body.__minaScrollToLatest(true);
    return;
  }
  body.dataset.minaFollowBottom = '1';
  body.scrollTop = body.scrollHeight;
});"#;
/// 输入框随内容增长至 CSS 上限后内部滚动；隐藏布局中不修改高度。
const AUTO_GROW_INPUT_JS: &str = r#"requestAnimationFrame(function () {
  var input = document.querySelector('.chat-input');
  if (!input || !input.offsetParent) { return; }
  input.style.height = 'auto';
  input.style.height = (input.scrollHeight + 2) + 'px';
});"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeKind {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Notice {
    text: String,
    kind: NoticeKind,
}

impl Notice {
    fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: NoticeKind::Error,
        }
    }

    fn warning(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: NoticeKind::Warning,
        }
    }

    fn class(&self) -> &'static str {
        match self.kind {
            NoticeKind::Error => "chat-notice chat-notice-error",
            NoticeKind::Warning => "chat-notice chat-notice-warning",
        }
    }

    fn role(&self) -> &'static str {
        match self.kind {
            NoticeKind::Error => "alert",
            NoticeKind::Warning => "status",
        }
    }

    fn live(&self) -> &'static str {
        match self.kind {
            NoticeKind::Error => "assertive",
            NoticeKind::Warning => "polite",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorField {
    None,
    All,
    Base,
    Model,
    Key,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SettingsError {
    text: String,
    field: ErrorField,
}

impl SettingsError {
    fn new(text: impl Into<String>, field: ErrorField) -> Self {
        Self {
            text: text.into(),
            field,
        }
    }
}

fn field_invalid(error: Option<&SettingsError>, field: ErrorField) -> bool {
    match error {
        Some(error) => error.field == ErrorField::All || error.field == field,
        None => false,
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

fn select_effort(
    mut reasoning_effort: Signal<Option<ReasoningEffort>>,
    mut effort_changed: Signal<bool>,
    enabled: bool,
    option: Option<ReasoningEffort>,
) {
    if enabled {
        reasoning_effort.set(option);
        effort_changed.set(false);
    }
}

fn note_effort_target_change(
    old_target: bool,
    new_target: bool,
    mut reasoning_effort: Signal<Option<ReasoningEffort>>,
    mut effort_changed: Signal<bool>,
) {
    if old_target != new_target {
        reasoning_effort.set(None);
        effort_changed.set(true);
    }
}

fn focus_element(data: Rc<MountedData>) {
    spawn(async move {
        let _ = data.set_focus(true).await;
    });
}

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

fn send_rejection_notice(reason: SendRejection) -> Notice {
    match reason {
        SendRejection::Busy => Notice::warning(send_rejection_text(reason)),
        _ => Notice::error(send_rejection_text(reason)),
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

fn retry_rejection_notice(reason: RetryRejection) -> Notice {
    match reason {
        RetryRejection::Busy => Notice::warning(retry_rejection_text(reason)),
        _ => Notice::error(retry_rejection_text(reason)),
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

fn speaker_label(role: Role) -> &'static str {
    match role {
        Role::User => "你：",
        Role::Assistant => "mina：",
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ScrollKey {
    message_count: usize,
    phase: ChatPhase,
    turn: Option<Turn>,
    stream: Option<(u64, StreamProjectionState, usize)>,
}

fn scroll_key(snapshot: &ChatSnapshot) -> ScrollKey {
    let turn = match &snapshot.conversation {
        ConversationView::Ready { conversation, .. } => conversation.turn.clone(),
        _ => None,
    };
    ScrollKey {
        message_count: snapshot.messages().len(),
        phase: snapshot.phase(),
        turn,
        stream: snapshot.stream().map(|projection| {
            (
                projection.attempt_id,
                projection.state,
                projection.text.len(),
            )
        }),
    }
}

fn back_icon() -> Element {
    rsx! {
        svg {
            class: "icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M15 5 L8 12 L15 19" }
        }
    }
}

/// 对话页。对话为唯一根页面，始终挂载；进入设置页时只隐藏，草稿、滚动与等待保留。
#[component]
pub fn ChatPage(
    visible: bool,
    snapshot: Signal<ChatSnapshot>,
    sending: Signal<bool>,
    on_open_settings: EventHandler<()>,
) -> Element {
    let mut draft = use_signal(String::new);
    let mut notice = use_signal(|| Option::<Notice>::None);
    let mut sending = sending;
    let mut last_scroll_key = use_signal(|| Option::<ScrollKey>::None);

    // 使用当前 Dioxus 移动后端的 WebView 句柄执行静态滚动/输入框自适应脚本；
    // 不依赖新 Cargo feature，也不读取或发送任何对话内容。
    let window = dioxus::mobile::use_window();
    let scroll_window = window.clone();
    use_effect(move || {
        // 始终读取快照，保持对消息数量、phase、turn 与流式投影变化的订阅；隐藏时不滚动。
        let snap = snapshot();
        if !visible {
            return;
        }
        let key = scroll_key(&snap);
        let previous = last_scroll_key();
        if previous.as_ref() != Some(&key) {
            let force = key.phase == ChatPhase::Waiting
                && previous
                    .as_ref()
                    .map_or(true, |previous| previous.phase != ChatPhase::Waiting);
            last_scroll_key.set(Some(key));
            let _ = scroll_window.webview.evaluate_script(if force {
                FORCE_LATEST_JS
            } else {
                FOLLOW_LATEST_JS
            });
        }
    });

    let grow_window = window.clone();
    use_effect(move || {
        let _ = draft();
        let _ = grow_window.webview.evaluate_script(AUTO_GROW_INPUT_JS);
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
    let processing = matches!(phase, ChatPhase::Waiting | ChatPhase::Streaming);
    let busy = sending() || pending;
    let settings_enabled = snap.settings_enabled() && !sending();
    let messages = snap.messages();
    let stream_projection = snap.stream();
    let streaming_text = if phase == ChatPhase::Streaming {
        stream_projection
            .filter(|projection| {
                projection.state == StreamProjectionState::Streaming && !projection.text.is_empty()
            })
            .map(|projection| projection.text.as_str())
    } else {
        None
    };
    let failed_partial = if phase == ChatPhase::Failed {
        stream_projection
            .filter(|projection| {
                projection.state == StreamProjectionState::FailedPartial
                    && !projection.text.is_empty()
            })
            .map(|projection| projection.text.as_str())
    } else {
        None
    };
    let aria_busy = if processing { "true" } else { "false" };
    let (status_class, status_text) = if phase == ChatPhase::Streaming {
        ("chat-streaming-status", "正在回复…")
    } else {
        ("chat-waiting", "正在等待回复…")
    };
    let streaming_node = streaming_text.map(|text| {
        let text = text.to_string();
        rsx! {
            div {
                class: "chat-bubble chat-bubble-assistant chat-bubble-streaming",
                span { class: "sr-only", "mina：" }
                "{text}"
            }
        }
    });
    let failed_partial_node = failed_partial.map(|text| {
        let text = text.to_string();
        rsx! {
            div {
                class: "chat-partial",
                div { class: "chat-partial-badge", "未完成 · 未保存" }
                div {
                    class: "chat-bubble chat-bubble-assistant chat-bubble-partial",
                    span { class: "sr-only", "mina：" }
                    "{text}"
                }
            }
        }
    });
    let unavailable = match &snap.conversation {
        ConversationView::Unavailable(reason) => Some(unavailable_text(*reason)),
        _ => None,
    };
    let failure_text = snap.failure_message().unwrap_or("");
    let corrupted = snap.corrupted();
    let draft_value = draft();
    let notice_node = notice().map(|notice| {
        let class = notice.class();
        let role = notice.role();
        let live = notice.live();
        let text = notice.text;
        rsx! {
            div { class: "{class}", role: "{role}", aria_live: "{live}", "{text}" }
        }
    });
    let input_visible = matches!(
        phase,
        ChatPhase::Empty
            | ChatPhase::Ready
            | ChatPhase::Failed
            | ChatPhase::Waiting
            | ChatPhase::Streaming
    );
    let aria_hidden = if visible { "false" } else { "true" };
    let send_disabled = busy || draft_value.trim().is_empty();
    let open_settings = move |_| {
        if settings_enabled {
            on_open_settings.call(());
        }
    };

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "chat-root",
            aria_hidden: "{aria_hidden}",

            div {
                class: "chat-body",
                if corrupted {
                    div {
                        class: "chat-banner",
                        role: "status",
                        aria_live: "polite",
                        "本机对话已损坏，已保留原文件并开启新对话"
                    }
                }
                if !messages.is_empty() {
                    div {
                        class: "chat-messages",
                        role: "log",
                        aria_label: "对话记录",
                        aria_live: "polite",
                        aria_busy: "{aria_busy}",
                        for message in messages.iter() {
                            div {
                                key: "{message.id}",
                                class: bubble_class(message.role),
                                span { class: "sr-only", "{speaker_label(message.role)}" }
                                "{message.text}"
                            }
                        }
                    }
                }
                {streaming_node}
                {failed_partial_node}
                if phase == ChatPhase::Loading {
                    div {
                        class: "chat-state-block",
                        role: "status",
                        aria_live: "polite",
                        p { class: "chat-state-message", "正在读取本机对话与配置" }
                    }
                }
                if phase == ChatPhase::Unavailable {
                    div {
                        class: "chat-state-block",
                        role: "alert",
                        p {
                            class: "chat-state-message chat-state-message-error",
                            "{unavailable.unwrap_or(\"\")}"
                        }
                        button {
                            class: "chat-primary primary-button",
                            disabled: !settings_enabled,
                            onclick: open_settings,
                            "打开设置"
                        }
                    }
                }
                if phase == ChatPhase::Unconfigured {
                    div {
                        class: "chat-state-block",
                        role: "status",
                        h2 { class: "chat-state-title", "尚未连接模型" }
                        p {
                            class: "chat-state-helper",
                            "填写基础地址、模型名和 API Key 后即可开始对话"
                        }
                        button {
                            class: "chat-primary primary-button",
                            disabled: !settings_enabled,
                            onclick: open_settings,
                            "去设置"
                        }
                    }
                }
                if phase == ChatPhase::ConfigUnreadable {
                    div {
                        class: "chat-state-block",
                        role: "alert",
                        p {
                            class: "chat-state-message chat-state-message-error",
                            "配置不可读，请重新设置"
                        }
                        button {
                            class: "chat-primary primary-button",
                            disabled: !settings_enabled,
                            onclick: open_settings,
                            "去设置"
                        }
                    }
                }
                if phase == ChatPhase::Empty {
                    div {
                        class: "chat-state-block",
                        role: "status",
                        p { class: "chat-state-message", "还没有对话，和 mina 说点什么吧" }
                    }
                }
                if processing {
                    div {
                        class: "{status_class}",
                        role: "status",
                        aria_live: "polite",
                        aria_atomic: "true",
                        "{status_text}"
                    }
                }
                if phase == ChatPhase::Failed {
                    div { class: "chat-failure", role: "alert", "{failure_text}" }
                    if !busy {
                        button {
                            class: "chat-retry primary-button",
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
                                            notice.set(Some(retry_rejection_notice(reason)));
                                        }
                                        Err(_) => {
                                            notice.set(Some(Notice::error("应用内部错误，请重试")));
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
                    {notice_node}
                    div {
                        class: "chat-input-row",
                        textarea {
                            class: "chat-input",
                            rows: 1,
                            placeholder: "输入消息…",
                            aria_label: "输入消息",
                            value: "{draft_value}",
                            disabled: busy,
                            oninput: move |event| draft.set(event.value()),
                        }
                        button {
                            class: "chat-send primary-button",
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
                                            notice.set(Some(send_rejection_notice(reason)));
                                        }
                                        Err(_) => {
                                            notice.set(Some(Notice::error("应用内部错误，请重试")));
                                        }
                                    }
                                    sending.set(false);
                                });
                            },
                            "发送"
                        }
                    }
                    div { class: "chat-limit-hint", "最多 2000 字" }
                }
            }
            // 返回对话页时重新挂载，按底部跟随策略检查滚动并触发输入框自适应；隐藏时移除。
            if visible {
                div {
                    class: "chat-scroll-sentinel",
                    aria_hidden: "true",
                    onmounted: move |_| {
                        // 返回时若内容有变化，仅在用户位于底部时跟随；
                        // 上滚或完成保存后不强制跳回，没有变化时保持原滚动位置。
                        let snap = snapshot();
                        let key = scroll_key(&snap);
                        let previous = last_scroll_key();
                        if previous.as_ref() != Some(&key) {
                            last_scroll_key.set(Some(key));
                            let _ = window.webview.evaluate_script(FOLLOW_LATEST_JS);
                        }
                        let _ = window.webview.evaluate_script(AUTO_GROW_INPUT_JS);
                    },
                }
            }
        }
    }
}

/// 设置页：打开时读取当前摘要预填；API Key 只显示本次新输入（单行可见文本，
/// 关闭自动填充、拼写、自动纠正与自动大写，不自动读取剪贴板），已保存密钥不回显；
/// 思考强度按当前表单的目标配置实时判定，换源/换模型回到默认并显式提交档位或清空；
/// 保存期间禁用输入和返回；顶栏返回语义为“返回对话”。
#[component]
pub fn SettingsPage(
    snapshot: Signal<ChatSnapshot>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
    on_saving_change: EventHandler<bool>,
) -> Element {
    let initial = snapshot.peek().settings.clone();
    let initial_stream_enabled = initial.stream_enabled();
    let initial_reasoning_effort = initial.reasoning_effort();
    let (initial_base_url, initial_model) = match initial {
        SettingsState::Ok {
            base_url, model, ..
        } => (base_url, model),
        _ => (DEFAULT_BASE_URL.to_string(), DEFAULT_MODEL.to_string()),
    };
    let mut base_url = use_signal(|| initial_base_url);
    let mut model = use_signal(|| initial_model);
    let mut api_key = use_signal(String::new);
    let mut stream_enabled = use_signal(|| initial_stream_enabled);
    let reasoning_effort = use_signal(|| initial_reasoning_effort);
    let effort_changed = use_signal(|| false);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| Option::<SettingsError>::None);

    let snap = snapshot();
    let has_saved_key = matches!(&snap.settings, SettingsState::Ok { has_key: true, .. });
    let base_value = base_url();
    let model_value = model();
    let key_value = api_key();
    let stream_on = stream_enabled();
    let stream_state = if stream_on {
        "开启（默认）"
    } else {
        "关闭"
    };
    let stream_checked_attr = if stream_on { "true" } else { "false" };
    let stream_switch_class = if stream_on {
        "settings-switch settings-switch-on"
    } else {
        "settings-switch"
    };
    let error_value = error();
    let base_invalid = field_invalid(error_value.as_ref(), ErrorField::Base);
    let model_invalid = field_invalid(error_value.as_ref(), ErrorField::Model);
    let key_invalid = field_invalid(error_value.as_ref(), ErrorField::Key);
    let base_invalid_attr = if base_invalid { "true" } else { "false" };
    let model_invalid_attr = if model_invalid { "true" } else { "false" };
    let key_invalid_attr = if key_invalid { "true" } else { "false" };
    let error_node = error_value.map(|error| {
        let text = error.text;
        rsx! {
            div { class: "settings-error", role: "alert", aria_live: "assertive", "{text}" }
        }
    });
    let saving_value = saving();
    let effort_value = reasoning_effort();
    let effort_changed_value = effort_changed();
    let effort_target = is_reasoning_effort_target(&base_value, &model_value);
    let effort_disabled = saving_value || !effort_target;
    let effort_group_disabled_attr = if effort_disabled { "true" } else { "false" };
    let default_selected = effort_value.is_none();
    let low_selected = effort_value == Some(ReasoningEffort::Low);
    let high_selected = effort_value == Some(ReasoningEffort::High);
    let max_selected = effort_value == Some(ReasoningEffort::Max);
    let rejected_failure =
        snap.failed_turn().and_then(|turn| turn.error) == Some(ErrorCode::Rejected);
    let show_rejection_guidance = effort_target && effort_value.is_some() && rejected_failure;
    let mut effort_described_by = Vec::new();
    if effort_target {
        effort_described_by.push("settings-effort-helper");
        if effort_changed_value {
            effort_described_by.push("settings-effort-changed");
        }
    } else {
        effort_described_by.push("settings-effort-unavailable");
    }
    if show_rejection_guidance {
        effort_described_by.push("settings-effort-guidance");
    }
    let effort_describedby = effort_described_by.join(" ");
    let save_label = if saving_value {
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
                    class: "icon-button settings-back",
                    aria_label: "返回对话",
                    disabled: saving_value,
                    onmounted: move |event| focus_element(event.data()),
                    onclick: move |_| {
                        if !saving() {
                            on_close.call(());
                        }
                    },
                    {back_icon()}
                }
                h1 { class: "page-title", "设置" }
            }
            div {
                class: "settings-form",
                div {
                    class: "settings-field",
                    label {
                        class: "settings-label",
                        r#for: "settings-base-url",
                        "基础地址"
                    }
                    input {
                        id: "settings-base-url",
                        class: "settings-input",
                        r#type: "url",
                        autocomplete: "off",
                        aria_invalid: "{base_invalid_attr}",
                        value: "{base_value}",
                        disabled: saving_value,
                        oninput: move |event| {
                            let next = event.value();
                            let old_target =
                                is_reasoning_effort_target(&base_url(), &model());
                            let new_target =
                                is_reasoning_effort_target(&next, &model());
                            base_url.set(next);
                            note_effort_target_change(
                                old_target,
                                new_target,
                                reasoning_effort,
                                effort_changed,
                            );
                        },
                    }
                    div {
                        class: "settings-hint",
                        "应用会追加 /chat/completions，只支持 HTTPS"
                    }
                }
                div {
                    class: "settings-field",
                    label {
                        class: "settings-label",
                        r#for: "settings-model",
                        "模型名"
                    }
                    input {
                        id: "settings-model",
                        class: "settings-input",
                        r#type: "text",
                        autocomplete: "off",
                        aria_invalid: "{model_invalid_attr}",
                        value: "{model_value}",
                        disabled: saving_value,
                        oninput: move |event| {
                            let next = event.value();
                            let old_target =
                                is_reasoning_effort_target(&base_url(), &model());
                            let new_target =
                                is_reasoning_effort_target(&base_url(), &next);
                            model.set(next);
                            note_effort_target_change(
                                old_target,
                                new_target,
                                reasoning_effort,
                                effort_changed,
                            );
                        },
                    }
                }
                div {
                    class: "settings-field",
                    div {
                        class: "settings-label-row",
                        label {
                            class: "settings-label",
                            r#for: "settings-api-key",
                            "API Key"
                        }
                        if has_saved_key {
                            span { class: "settings-key-saved", "已保存" }
                        }
                    }
                    input {
                        id: "settings-api-key",
                        class: "settings-input",
                        r#type: "text",
                        autocomplete: "off",
                        autocorrect: "off",
                        autocapitalize: "off",
                        spellcheck: "false",
                        inputmode: "text",
                        aria_invalid: "{key_invalid_attr}",
                        placeholder: key_placeholder,
                        value: "{key_value}",
                        disabled: saving_value,
                        oninput: move |event| api_key.set(event.value()),
                    }
                }
                div {
                    class: "settings-field settings-effort-field",
                    div {
                        id: "settings-effort-label",
                        class: "settings-label",
                        "思考强度"
                    }
                    div {
                        class: "settings-radio-options",
                        role: "radiogroup",
                        aria_labelledby: "settings-effort-label",
                        aria_describedby: "{effort_describedby}",
                        aria_disabled: "{effort_group_disabled_attr}",
                        label {
                            class: effort_option_class(default_selected, effort_disabled),
                            input {
                                id: "settings-effort-default",
                                class: "sr-only settings-radio-input",
                                r#type: "radio",
                                name: "settings-effort",
                                value: "default",
                                checked: default_selected,
                                disabled: effort_disabled,
                                onchange: move |_| {
                                    select_effort(
                                        reasoning_effort,
                                        effort_changed,
                                        !effort_disabled,
                                        None,
                                    );
                                },
                                onclick: move |_| {
                                    select_effort(
                                        reasoning_effort,
                                        effort_changed,
                                        !effort_disabled,
                                        None,
                                    );
                                },
                            }
                            span {
                                class: "settings-radio-mark",
                                aria_hidden: "true"
                            }
                            span { class: "settings-radio-text", "默认" }
                        }
                        label {
                            class: effort_option_class(low_selected, effort_disabled),
                            input {
                                id: "settings-effort-low",
                                class: "sr-only settings-radio-input",
                                r#type: "radio",
                                name: "settings-effort",
                                value: "low",
                                checked: low_selected,
                                disabled: effort_disabled,
                                onchange: move |_| {
                                    select_effort(
                                        reasoning_effort,
                                        effort_changed,
                                        !effort_disabled,
                                        Some(ReasoningEffort::Low),
                                    );
                                },
                                onclick: move |_| {
                                    select_effort(
                                        reasoning_effort,
                                        effort_changed,
                                        !effort_disabled,
                                        Some(ReasoningEffort::Low),
                                    );
                                },
                            }
                            span {
                                class: "settings-radio-mark",
                                aria_hidden: "true"
                            }
                            span { class: "settings-radio-text", "低" }
                        }
                        label {
                            class: effort_option_class(high_selected, effort_disabled),
                            input {
                                id: "settings-effort-high",
                                class: "sr-only settings-radio-input",
                                r#type: "radio",
                                name: "settings-effort",
                                value: "high",
                                checked: high_selected,
                                disabled: effort_disabled,
                                onchange: move |_| {
                                    select_effort(
                                        reasoning_effort,
                                        effort_changed,
                                        !effort_disabled,
                                        Some(ReasoningEffort::High),
                                    );
                                },
                                onclick: move |_| {
                                    select_effort(
                                        reasoning_effort,
                                        effort_changed,
                                        !effort_disabled,
                                        Some(ReasoningEffort::High),
                                    );
                                },
                            }
                            span {
                                class: "settings-radio-mark",
                                aria_hidden: "true"
                            }
                            span { class: "settings-radio-text", "高" }
                        }
                        label {
                            class: effort_option_class(max_selected, effort_disabled),
                            input {
                                id: "settings-effort-max",
                                class: "sr-only settings-radio-input",
                                r#type: "radio",
                                name: "settings-effort",
                                value: "max",
                                checked: max_selected,
                                disabled: effort_disabled,
                                onchange: move |_| {
                                    select_effort(
                                        reasoning_effort,
                                        effort_changed,
                                        !effort_disabled,
                                        Some(ReasoningEffort::Max),
                                    );
                                },
                                onclick: move |_| {
                                    select_effort(
                                        reasoning_effort,
                                        effort_changed,
                                        !effort_disabled,
                                        Some(ReasoningEffort::Max),
                                    );
                                },
                            }
                            span {
                                class: "settings-radio-mark",
                                aria_hidden: "true"
                            }
                            span { class: "settings-radio-text", "最高" }
                        }
                    }
                    if effort_target {
                        div {
                            id: "settings-effort-helper",
                            class: "settings-hint",
                            "模型默认档位为高。"
                        }
                        if effort_changed_value {
                            div {
                                id: "settings-effort-changed",
                                class: "settings-effort-notice",
                                role: "status",
                                aria_live: "polite",
                                "基础地址或模型名已变化：思考强度已回到默认。"
                            }
                        }
                    } else {
                        div {
                            id: "settings-effort-unavailable",
                            class: "settings-effort-notice",
                            role: "status",
                            aria_live: "polite",
                            if effort_changed_value {
                                div { "基础地址或模型名已变化：思考强度已回到默认。" }
                            }
                            div { "仅 DeepSeek 官方 Flash 支持此设置。" }
                        }
                    }
                    if show_rejection_guidance {
                        div {
                            id: "settings-effort-guidance",
                            class: "settings-hint",
                            "如果请求被拒绝，可将思考强度改回默认后手动重试。"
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
                                aria_checked: "{stream_checked_attr}",
                                aria_label: "流式输出",
                                aria_describedby: "settings-streaming-hint",
                                disabled: saving_value,
                                onclick: move |_| {
                                    if !saving() {
                                        stream_enabled.set(!stream_enabled());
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
                        id: "settings-streaming-hint",
                        class: "settings-hint",
                        "开启后逐步显示回复，关闭后一次显示完整回复。"
                    }
                }
                {error_node}
                button {
                    class: "settings-save primary-button",
                    disabled: saving_value,
                    onclick: move |_| {
                        if saving() {
                            return;
                        }
                        saving.set(true);
                        error.set(None);
                        on_saving_change.call(true);
                        let rx = super::request_save_settings_with_stream_and_effort(
                            base_url(),
                            model(),
                            api_key(),
                            Some(stream_enabled()),
                            ReasoningEffortUpdate::explicit(reasoning_effort()),
                        );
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
                                    error.set(Some(SettingsError::new(
                                        "配置无效，请检查基础地址、模型名和 API Key",
                                        ErrorField::All,
                                    )));
                                }
                                Ok(SaveSettingsOutcome::KeyRequired) => {
                                    error.set(Some(SettingsError::new(
                                        "更换基础地址后需要重新输入 API Key",
                                        ErrorField::Key,
                                    )));
                                }
                                Ok(SaveSettingsOutcome::Busy) => {
                                    error.set(Some(SettingsError::new(
                                        "请求进行中，请稍后再试",
                                        ErrorField::None,
                                    )));
                                }
                                Ok(SaveSettingsOutcome::Storage) | Err(_) => {
                                    error.set(Some(SettingsError::new(
                                        "保存失败，请稍后重试",
                                        ErrorField::None,
                                    )));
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
