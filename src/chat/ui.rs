//! 对话页、最近请求页与设置页：只渲染快照/只读查询结果并发意图；规则、存档与控制器在各自模块。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dioxus::prelude::*;

use super::clear_ui::{retry_allowed, send_allowed};
use super::controller::{
    ChatPhase, ChatSnapshot, ConversationView, RetryOutcome, RetryRejection, SaveSettingsOutcome,
    SendOutcome, SendRejection, StreamProjectionState,
};
use super::conversation::{ErrorCode, Role, Turn};
use super::protocol::{
    is_reasoning_effort_target, ReasoningEffort, ReasoningEffortUpdate, RolePromptUpdate,
    SettingsState, DEFAULT_BASE_URL, DEFAULT_MODEL,
};
use super::recent::{self, Selection};
use super::requests::{RequestList, RequestRecord, RequestResult};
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
/// 角色文本域从 112px 最小高度随内容增长，达到 200px 上限后由 CSS 内部滚动。
const AUTO_GROW_ROLE_JS: &str = r#"requestAnimationFrame(function () {
  var input = document.querySelector('#settings-role');
  if (!input || !input.offsetParent) { return; }
  input.style.height = 'auto';
  input.style.height = Math.min(Math.max(input.scrollHeight + 2, 112), 200) + 'px';
});"#;
/// 进入最近请求页时收起软键盘；只让输入控件失焦，不影响页面控件的焦点。
const BLUR_INPUT_JS: &str = r#"var el = document.activeElement;
if (el && (el.tagName === 'TEXTAREA' || el.tagName === 'INPUT')) { el.blur(); }"#;
/// 已提交清除（Cleared/Incomplete）后丢弃旧页面状态：输入失焦、滚动回到空态顶部并恢复跟随。
const RESET_CHAT_VIEW_JS: &str = r#"var input = document.querySelector('.chat-input');
if (input && document.activeElement === input) { input.blur(); }
var body = document.querySelector('.chat-body');
if (body) {
  body.scrollTop = 0;
  body.dataset.minaFollowBottom = '1';
}"#;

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
    Role,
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

/// 思考强度四档选项：DOM id、提交 value、显示标签、对应档位（None 为默认省略）。
const EFFORT_OPTIONS: [(&str, &str, &str, Option<ReasoningEffort>); 4] = [
    ("settings-effort-default", "default", "默认", None),
    (
        "settings-effort-low",
        "low",
        "低",
        Some(ReasoningEffort::Low),
    ),
    (
        "settings-effort-high",
        "high",
        "高",
        Some(ReasoningEffort::High),
    ),
    (
        "settings-effort-max",
        "max",
        "最高",
        Some(ReasoningEffort::Max),
    ),
];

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
        SendRejection::ClearInProgress => "正在清除本机历史…",
        SendRejection::Stale => "对话状态已更新，请重试",
        SendRejection::Unavailable => "本机对话不可用",
        SendRejection::NotConfigured => "尚未配置模型 API",
        SendRejection::Config => "模型配置已变化，请重新设置",
        SendRejection::NotSaved => "消息未保存，未发送",
    }
}

fn send_rejection_notice(reason: SendRejection) -> Notice {
    match reason {
        SendRejection::Busy | SendRejection::ClearInProgress => {
            Notice::warning(send_rejection_text(reason))
        }
        _ => Notice::error(send_rejection_text(reason)),
    }
}

fn retry_rejection_text(reason: RetryRejection) -> &'static str {
    match reason {
        RetryRejection::Busy => "上一条消息仍在等待回复",
        RetryRejection::ClearInProgress => "正在清除本机历史…",
        RetryRejection::Stale => "对话状态已更新，请重试",
        RetryRejection::Unavailable => "本机对话不可用",
        RetryRejection::NotConfigured => "尚未配置模型 API",
        RetryRejection::Config => "模型配置已变化，请重新设置",
        RetryRejection::NotSaved => "无法保存到本机",
        RetryRejection::NothingToRetry => "没有可重试的消息",
    }
}

fn retry_rejection_notice(reason: RetryRejection) -> Notice {
    match reason {
        RetryRejection::Busy | RetryRejection::ClearInProgress => {
            Notice::warning(retry_rejection_text(reason))
        }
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

/// 对话页。对话为唯一根页面，始终挂载；进入设置页或最近请求页时只隐藏，草稿、滚动与等待保留。
#[component]
pub fn ChatPage(
    visible: bool,
    snapshot: Signal<ChatSnapshot>,
    sending: Signal<bool>,
    clear_reset_epoch: Signal<u64>,
    on_open_settings: EventHandler<()>,
) -> Element {
    let mut draft = use_signal(String::new);
    let mut notice = use_signal(|| Option::<Notice>::None);
    let mut sending = sending;
    let mut last_scroll_key = use_signal(|| Option::<ScrollKey>::None);
    let last_clear_reset = use_hook(|| Rc::new(Cell::new(*clear_reset_epoch.peek())));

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

    // 父层只在已提交清除（Cleared/Incomplete）递增重置代次；未开始/恢复不清，保留草稿与旧提示。
    let reset_window = window.clone();
    use_effect(move || {
        let epoch = clear_reset_epoch();
        if last_clear_reset.get() != epoch {
            last_clear_reset.set(epoch);
            draft.set(String::new());
            notice.set(None);
            last_scroll_key.set(None);
            let _ = reset_window.webview.evaluate_script(RESET_CHAT_VIEW_JS);
        }
    });

    // 挂载时注册快照订阅（页面重建会重新订阅并立即取得当前快照）；页面隐藏期间仍持续更新。
    use_future(move || async move {
        let mut snapshot = snapshot;
        let Some(mut events) = super::start() else {
            return;
        };
        while let Some(next) = events.recv().await {
            if next.clear_generation < snapshot.peek().clear_generation {
                continue;
            }
            snapshot.set(next);
        }
    });

    let snap = snapshot();
    let phase = snap.phase();
    let pending = snap.is_pending();
    let processing = matches!(phase, ChatPhase::Waiting | ChatPhase::Streaming);
    let busy = sending() || pending;
    let settings_enabled = snap.settings_enabled() && !sending() && !snap.clear_locks_chat();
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
    let send_disabled = !send_allowed(
        snap.clear_state,
        !draft_value.trim().is_empty(),
        sending(),
        pending,
    );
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
                    if retry_allowed(snap.clear_state, sending(), pending) {
                        button {
                            class: "chat-retry primary-button",
                            disabled: sending(),
                            onclick: move |_| {
                                let (generation, allowed) = {
                                    let snap = snapshot.peek();
                                    (
                                        snap.clear_generation,
                                        retry_allowed(
                                            snap.clear_state,
                                            sending(),
                                            snap.is_pending(),
                                        ),
                                    )
                                };
                                if !allowed {
                                    return;
                                }
                                sending.set(true);
                                notice.set(None);
                                let rx = super::request_retry(generation);
                                spawn(async move {
                                    match rx.await {
                                        Ok(RetryOutcome::Accepted { .. }) => {}
                                        Ok(RetryOutcome::Rejected(RetryRejection::Stale)) => {}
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
                            disabled: busy || snap.clear_locks_chat(),
                            oninput: move |event| {
                                if snapshot.peek().clear_locks_chat() {
                                    return;
                                }
                                draft.set(event.value());
                            },
                        }
                        button {
                            class: "chat-send primary-button",
                            disabled: send_disabled,
                            onclick: move |_| {
                                let text = draft();
                                if text.trim().is_empty() {
                                    return;
                                }
                                let (generation, allowed) = {
                                    let snap = snapshot.peek();
                                    (
                                        snap.clear_generation,
                                        send_allowed(
                                            snap.clear_state,
                                            true,
                                            sending(),
                                            snap.is_pending(),
                                        ),
                                    )
                                };
                                if !allowed {
                                    return;
                                }
                                sending.set(true);
                                notice.set(None);
                                let rx = super::request_send(text, generation);
                                spawn(async move {
                                    match rx.await {
                                        Ok(SendOutcome::Accepted { .. }) => {
                                            draft.set(String::new());
                                        }
                                        Ok(SendOutcome::Rejected(SendRejection::Stale)) => {}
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ExpandedSections {
    role: bool,
    history: bool,
    input: bool,
    unselected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExpandedField {
    Role,
    History,
    Input,
    Unselected,
}

fn toggle_expanded(mut expanded: Signal<ExpandedSections>, field: ExpandedField) {
    let mut next = expanded();
    match field {
        ExpandedField::Role => next.role = !next.role,
        ExpandedField::History => next.history = !next.history,
        ExpandedField::Input => next.input = !next.input,
        ExpandedField::Unselected => next.unselected = !next.unselected,
    }
    expanded.set(next);
}

#[derive(Clone, PartialEq, Eq)]
enum RequestListState {
    Loading,
    Ready(RequestList),
    Unavailable,
}

#[derive(Clone, PartialEq, Eq)]
struct TurnOption {
    turn_number: u64,
    label: String,
    selected: bool,
    first: bool,
    latest: Option<Selection>,
}

#[derive(Clone, PartialEq, Eq)]
struct AttemptButton {
    selection: Selection,
    selected: bool,
    available: bool,
    class: &'static str,
    label: String,
}

fn attempt_button_class(selected: bool, available: bool) -> &'static str {
    match (selected, available) {
        (true, true) => "request-attempt request-attempt-selected",
        (true, false) => "request-attempt request-attempt-selected request-attempt-unavailable",
        (false, true) => "request-attempt",
        (false, false) => "request-attempt request-attempt-unavailable",
    }
}

fn chevron_down() -> Element {
    rsx! {
        svg {
            class: "icon request-chevron-icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M6 9 L12 15 L18 9" }
        }
    }
}

fn chevron_up() -> Element {
    rsx! {
        svg {
            class: "icon request-chevron-icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M6 15 L12 9 L18 15" }
        }
    }
}

/// 最近请求页：只读查询当前角色时间线的最近尝试，不触发模型请求、不改变选择规则。
/// 作为独立次级页挂载；返回对话时卸载，对话页保持挂载以保留草稿、滚动与流式。
#[component]
pub fn RecentRequestsPage(
    snapshot: Signal<ChatSnapshot>,
    layer_open: Signal<bool>,
    on_close: EventHandler<()>,
) -> Element {
    let mut layer_open = layer_open;
    let mut list_state = use_signal(|| RequestListState::Loading);
    let mut list_applied = use_signal(|| Option::<(u64, u64, u64)>::None);
    let mut selected = use_signal(|| Option::<Selection>::None);
    let mut detail = use_signal(|| Option::<RequestRecord>::None);
    let mut detail_unavailable = use_signal(|| Option::<u64>::None);
    let mut expanded = use_signal(ExpandedSections::default);
    let mut selector_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut title_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let layer_was_open = use_hook(|| Rc::new(RefCell::new(false)));
    let list_timeline = use_hook(|| Rc::new(Cell::new(Option::<u64>::None)));
    let list_epoch = use_hook(|| Rc::new(Cell::new(0u64)));

    let window = dioxus::mobile::use_window();
    use_effect(move || {
        let _ = window.webview.evaluate_script(BLUR_INPUT_JS);
    });

    let timeline = use_memo(move || snapshot().timeline_id);
    let query_key = use_memo(move || {
        let snap = snapshot();
        (
            snap.timeline_id,
            snap.request_revision,
            snap.clear_generation,
        )
    });
    let clear_locked = use_memo(move || snapshot().clear_locks_chat());
    let selected_id = use_memo(move || selected().map(|selection| selection.request_id));

    // 时间线变化：清空旧时间线的选择、详情与展开项，回到加载态后重新查询。
    use_effect(move || {
        let _ = timeline();
        list_state.set(RequestListState::Loading);
        list_applied.set(None);
        selected.set(None);
        detail.set(None);
        detail_unavailable.set(None);
        expanded.set(ExpandedSections::default());
        layer_open.set(false);
    });

    // 列表查询：挂载、时间线变化与修订号变化时按需读取；丢弃旧时间线/旧修订响应。
    use_effect(move || {
        let (timeline_id, revision, generation) = query_key();
        if clear_locked() {
            return;
        }
        if list_timeline.get() != Some(timeline_id) {
            list_timeline.set(Some(timeline_id));
            list_epoch.set(list_epoch.get().wrapping_add(1));
        }
        let epoch = list_epoch.get();
        let epoch_guard = list_epoch.clone();
        let mut list_state = list_state;
        let mut list_applied = list_applied;
        let mut selected = selected;
        spawn(async move {
            let response = super::request_list().await;
            if epoch_guard.get() != epoch {
                return;
            }
            let (current_timeline, current_revision, current_generation, clear_locked) = {
                let snap = snapshot.peek();
                (
                    snap.timeline_id,
                    snap.request_revision,
                    snap.clear_generation,
                    snap.clear_locks_chat(),
                )
            };
            if clear_locked
                || current_timeline != timeline_id
                || current_revision != revision
                || current_generation != generation
            {
                return;
            }
            let applied = *list_applied.peek();
            if let Some((applied_timeline, applied_revision, applied_generation)) = applied {
                if applied_timeline == timeline_id
                    && applied_generation == generation
                    && applied_revision > revision
                {
                    return;
                }
            }
            match response {
                Ok(view) => {
                    if view.clear_generation != generation {
                        return;
                    }
                    let list = view.list;
                    list_applied.set(Some((timeline_id, revision, generation)));
                    let current_selection = *selected.peek();
                    let next_selection = recent::reconcile_selection(&list, current_selection);
                    let empty = list.entries.is_empty();
                    if empty {
                        if current_selection.is_some() {
                            selected.set(None);
                        }
                    } else if current_selection.is_none() {
                        selected.set(next_selection);
                    }
                    list_state.set(RequestListState::Ready(list));
                }
                Err(_) => {
                    list_state.set(RequestListState::Unavailable);
                }
            }
        });
    });

    // 选择变化：清空旧详情与展开项；详情查询由下一个 effect 按需发起。
    use_effect(move || {
        let _ = selected_id();
        detail.set(None);
        detail_unavailable.set(None);
        expanded.set(ExpandedSections::default());
    });

    // 详情查询：选择或修订号变化时按需读取；只接受当前时间线、当前选择且不旧于已显示版本的结果。
    use_effect(move || {
        let Some(request_id) = selected_id() else {
            return;
        };
        let (timeline_id, revision, generation) = query_key();
        if clear_locked() {
            return;
        }
        let mut detail = detail;
        let mut detail_unavailable = detail_unavailable;
        spawn(async move {
            let response = super::request_detail(request_id).await;
            let current_selection = *selected.peek();
            if current_selection.map(|selection| selection.request_id) != Some(request_id) {
                return;
            }
            let (current_timeline, current_revision, current_generation, clear_locked) = {
                let snap = snapshot.peek();
                (
                    snap.timeline_id,
                    snap.request_revision,
                    snap.clear_generation,
                    snap.clear_locks_chat(),
                )
            };
            if clear_locked
                || current_timeline != timeline_id
                || current_revision != revision
                || current_generation != generation
            {
                return;
            }
            match response {
                Ok(view) => {
                    if view.clear_generation != generation || view.id != request_id {
                        return;
                    }
                    match view.record {
                        Some(record) => {
                            if record.id.get() != request_id {
                                return;
                            }
                            let existing_version = {
                                let guard = detail.peek();
                                guard
                                    .as_ref()
                                    .filter(|existing| existing.id.get() == request_id)
                                    .map(|existing| existing.version)
                            };
                            if existing_version.is_some_and(|version| version > record.version) {
                                return;
                            }
                            detail.set(Some(record));
                            detail_unavailable.set(None);
                        }
                        None => {
                            detail.set(None);
                            detail_unavailable.set(Some(request_id));
                        }
                    }
                }
                Err(_) => {
                    detail.set(None);
                    detail_unavailable.set(Some(request_id));
                }
            }
        });
    });

    // 列表离开可用状态（加载、空或不可用）时，选择层不再渲染，同步关闭层状态。
    use_effect(move || {
        let ready = !clear_locked()
            && matches!(
                &list_state(),
                RequestListState::Ready(list) if !list.entries.is_empty()
            );
        if !ready && layer_open() {
            layer_open.set(false);
        }
    });

    // 轮次选择层关闭后焦点回选择器；选择器不可用时回页面标题。
    use_effect(move || {
        let open = layer_open();
        let was_open = *layer_was_open.borrow();
        if was_open && !open {
            let selector_available = matches!(
                &*list_state.peek(),
                RequestListState::Ready(list) if !list.entries.is_empty()
            ) && selected.peek().is_some();
            let selector_target: Option<Rc<MountedData>> = if selector_available {
                let guard = selector_ref.peek();
                (*guard).clone()
            } else {
                None
            };
            let title_target: Option<Rc<MountedData>> = {
                let guard = title_ref.peek();
                (*guard).clone()
            };
            if let Some(target) = selector_target.or(title_target) {
                focus_element(target);
            }
        }
        *layer_was_open.borrow_mut() = open;
    });

    let list_snapshot = list_state();
    let selected_value = selected();
    let detail_value = detail().filter(|record| {
        selected_value.is_some_and(|selection| selection.request_id == record.id.get())
    });
    let detail_is_unavailable =
        selected_value.is_some_and(|selection| detail_unavailable() == Some(selection.request_id));
    let expanded_value = expanded();
    let layer_is_open = layer_open();
    let retention = recent::retention_text();
    let (groups, list_loading, list_unavailable, list_empty, has_evicted) = if clear_locked() {
        (Vec::new(), false, true, false, false)
    } else {
        match &list_snapshot {
            RequestListState::Loading => (Vec::new(), true, false, false, false),
            RequestListState::Unavailable => (Vec::new(), false, true, false, false),
            RequestListState::Ready(list) => (
                recent::group_turns(list),
                false,
                false,
                list.entries.is_empty(),
                list.has_evicted,
            ),
        }
    };
    let selected_turn_label = recent::selected_turn_label(&groups, selected_value);
    let selected_turn_present = selected_value.is_some_and(|selection| {
        groups
            .iter()
            .any(|group| group.turn_number == selection.turn_number)
    });
    let turn_options: Vec<TurnOption> = groups
        .iter()
        .enumerate()
        .map(|(index, group)| TurnOption {
            turn_number: group.turn_number,
            label: recent::turn_label(group.turn_number, group.snippet.as_deref()),
            selected: selected_value
                .is_some_and(|selection| selection.turn_number == group.turn_number),
            first: index == 0,
            latest: group.attempts.last().map(recent::selection_for),
        })
        .collect();
    let attempt_buttons: Vec<AttemptButton> = recent::attempt_options(&groups, selected_value)
        .into_iter()
        .map(|option| AttemptButton {
            selection: Selection {
                turn_number: option.turn_number,
                request_id: option.request_id,
                sequence: option.sequence,
            },
            selected: option.selected,
            available: option.available,
            class: attempt_button_class(option.selected, option.available),
            label: recent::attempt_label(option.sequence),
        })
        .collect();

    let body_node: Element = if list_loading {
        rsx! {
            div { class: "request-state-block", role: "status", aria_live: "polite",
                p { class: "request-state-message", "正在读取最近请求…" }
            }
        }
    } else if list_unavailable {
        rsx! {
            div { class: "request-state-block", role: "status", aria_live: "polite",
                p { class: "request-state-message", "详情不可用" }
            }
        }
    } else if list_empty {
        rsx! {
            div { class: "request-state-block", role: "status",
                p { class: "request-state-title", "暂无请求详情" }
                p { class: "request-state-helper", "应用进程结束后，旧请求详情无法恢复。" }
            }
        }
    } else {
        let detail_node: Element = if detail_is_unavailable {
            rsx! {
                div { class: "request-state-block request-state-inline", role: "status", aria_live: "polite",
                    p { class: "request-state-message", "详情不可用" }
                }
            }
        } else if let Some(record) = detail_value.as_ref() {
            let overview = recent::overview(&record.params);
            let (stage, stage_note) = recent::stage_text(record);
            let reply = recent::reply_text(record);
            let reply_class = match record.result {
                None => "request-evidence-main request-reply-waiting",
                Some(RequestResult::Succeeded) => "request-evidence-main request-reply-success",
                Some(RequestResult::Failed(_)) => "request-evidence-main request-reply-error",
            };
            let preview = recent::is_preview(record);
            let content = record.content.as_ref();
            let role_text = content
                .and_then(|content| content.system.as_deref())
                .unwrap_or("");
            let input_text = content
                .map(|content| content.current_input.content.as_str())
                .unwrap_or("");
            let has_role = content.is_some_and(|content| content.system.is_some());
            let has_history = content.is_some_and(|content| !content.history.is_empty());
            let history_status = content
                .map(|content| recent::history_status(&content.history))
                .unwrap_or_default();
            let has_unselected = content.is_some_and(|content| !content.unselected.is_empty());
            let unselected_status = content
                .map(|content| recent::unselected_status(&content.unselected))
                .unwrap_or_default();
            let history_turns: Vec<(u64, Vec<(&'static str, String)>)> = content
                .map(|content| {
                    recent::history_turns(&content.history)
                        .into_iter()
                        .map(|turn| {
                            (
                                turn.turn_number,
                                turn.messages
                                    .into_iter()
                                    .map(|message| {
                                        (
                                            recent::speaker_label(message.role),
                                            message.content.clone(),
                                        )
                                    })
                                    .collect(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let unselected_rows: Vec<(String, &'static str)> = content
                .map(|content| {
                    content
                        .unselected
                        .iter()
                        .map(|entry| {
                            (
                                recent::range_label(entry.first_turn, entry.last_turn),
                                recent::unselected_reason_text(entry.reason),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let role_expanded = if expanded_value.role { "true" } else { "false" };
            let history_expanded = if expanded_value.history {
                "true"
            } else {
                "false"
            };
            let input_expanded = if expanded_value.input {
                "true"
            } else {
                "false"
            };
            let unselected_expanded = if expanded_value.unselected {
                "true"
            } else {
                "false"
            };

            rsx! {
                div { class: "request-detail",
                    p { class: "request-overview", "{overview.line}" }
                    if let Some(note) = overview.note {
                        p { class: "request-overview-note", "{note}" }
                    }
                    div { class: "request-evidence", role: "status", aria_live: "polite",
                        div { class: "request-evidence-row",
                            span { class: "request-evidence-label", "发送" }
                            span { class: "request-evidence-value",
                                span { class: "request-evidence-main", "{stage}" }
                                if let Some(note) = stage_note {
                                    span { class: "request-evidence-note", "{note}" }
                                }
                            }
                        }
                        div { class: "request-evidence-row",
                            span { class: "request-evidence-label", "回复" }
                            span { class: "request-evidence-value",
                                span { class: "{reply_class}", "{reply}" }
                            }
                        }
                    }
                    div { class: "request-section",
                        div { class: "request-section-head",
                            h2 { class: "request-section-title", "请求内容" }
                            if preview {
                                span { class: "request-preview-badge", "预览" }
                            }
                            span { class: "request-section-hint", "按请求顺序" }
                        }
                        if content.is_some() {
                            if has_role {
                                button {
                                    class: "request-row request-row-button",
                                    r#type: "button",
                                    aria_expanded: "{role_expanded}",
                                    aria_controls: "request-role-content",
                                    onclick: move |_| {
                                        toggle_expanded(expanded, ExpandedField::Role);
                                    },
                                    span { class: "request-row-label", "角色设定" }
                                    span { class: "request-row-status", "已选入" }
                                    span { class: "request-chevron", aria_hidden: "true",
                                        if expanded_value.role {
                                            {chevron_up()}
                                        } else {
                                            {chevron_down()}
                                        }
                                    }
                                }
                                if expanded_value.role {
                                    div {
                                        class: "request-row-content",
                                        id: "request-role-content",
                                        "{role_text}"
                                    }
                                }
                            } else {
                                div { class: "request-row request-row-static",
                                    span { class: "request-row-label", "角色设定" }
                                    span { class: "request-row-status", "未设置" }
                                }
                            }
                            if has_history {
                                button {
                                    class: "request-row request-row-button",
                                    r#type: "button",
                                    aria_expanded: "{history_expanded}",
                                    aria_controls: "request-history-content",
                                    onclick: move |_| {
                                        toggle_expanded(expanded, ExpandedField::History);
                                    },
                                    span { class: "request-row-label", "历史对话" }
                                    span { class: "request-row-status", "{history_status}" }
                                    span { class: "request-chevron", aria_hidden: "true",
                                        if expanded_value.history {
                                            {chevron_up()}
                                        } else {
                                            {chevron_down()}
                                        }
                                    }
                                }
                                if expanded_value.history {
                                    div {
                                        class: "request-row-content request-history",
                                        id: "request-history-content",
                                        for (turn_number, messages) in history_turns.iter() {
                                            div {
                                                key: "{turn_number}",
                                                class: "request-history-turn",
                                                div {
                                                    class: "request-history-turn-label",
                                                    "第 {turn_number} 轮"
                                                }
                                                for (role, text) in messages.iter() {
                                                    div { class: "request-history-message",
                                                        span { class: "request-message-role", "{role}" }
                                                        span { class: "request-message-text", "{text}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                div { class: "request-row request-row-static",
                                    span { class: "request-row-label", "历史对话" }
                                    span { class: "request-row-status", "无历史" }
                                }
                            }
                            button {
                                class: "request-row request-row-button",
                                r#type: "button",
                                aria_expanded: "{input_expanded}",
                                aria_controls: "request-input-content",
                                onclick: move |_| {
                                    toggle_expanded(expanded, ExpandedField::Input);
                                },
                                span { class: "request-row-label", "本次输入" }
                                span { class: "request-row-status", "已选入" }
                                span { class: "request-chevron", aria_hidden: "true",
                                    if expanded_value.input {
                                        {chevron_up()}
                                    } else {
                                        {chevron_down()}
                                    }
                                }
                            }
                            if expanded_value.input {
                                div {
                                    class: "request-row-content",
                                    id: "request-input-content",
                                    "{input_text}"
                                }
                            }
                        } else {
                            div {
                                class: "request-state-block request-state-inline",
                                role: "status",
                                aria_live: "polite",
                                p { class: "request-state-message", "详情不可用" }
                            }
                        }
                    }
                    if content.is_some() {
                        div { class: "request-section request-unselected",
                            if has_unselected {
                                button {
                                    class: "request-section-row request-section-row-button",
                                    r#type: "button",
                                    aria_expanded: "{unselected_expanded}",
                                    aria_controls: "request-unselected-content",
                                    onclick: move |_| {
                                        toggle_expanded(expanded, ExpandedField::Unselected);
                                    },
                                    span { class: "request-section-title", "未选入" }
                                    span { class: "request-section-status", "{unselected_status}" }
                                    span { class: "request-chevron", aria_hidden: "true",
                                        if expanded_value.unselected {
                                            {chevron_up()}
                                        } else {
                                            {chevron_down()}
                                        }
                                    }
                                }
                                if expanded_value.unselected {
                                    div {
                                        class: "request-unselected-content",
                                        id: "request-unselected-content",
                                        for (range, reason) in unselected_rows.iter() {
                                            div {
                                                key: "{range}",
                                                class: "request-unselected-row",
                                                span { class: "request-unselected-range", "{range}" }
                                                span { class: "request-unselected-reason", "{reason}" }
                                            }
                                        }
                                    }
                                }
                            } else {
                                div { class: "request-section-row request-section-row-static",
                                    span { class: "request-section-title", "未选入" }
                                    span { class: "request-section-status", "无" }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            rsx! {
                div { class: "request-state-block request-state-inline", role: "status", aria_live: "polite",
                    p { class: "request-state-message", "正在读取最近请求…" }
                }
            }
        };
        let selector_expanded = if layer_is_open { "true" } else { "false" };
        let selector_aria = format!("选择轮次：{selected_turn_label}");
        rsx! {
            if has_evicted {
                div {
                    class: "request-evicted-hint",
                    role: "status",
                    aria_live: "polite",
                    "更早的尝试已不可用"
                }
            }
            div { class: "request-turn-select-wrap",
                if layer_is_open {
                    div {
                        class: "request-layer-backdrop",
                        aria_hidden: "true",
                        onclick: move |_| layer_open.set(false),
                    }
                }
                button {
                    class: "request-turn-select",
                    r#type: "button",
                    aria_haspopup: "listbox",
                    aria_expanded: "{selector_expanded}",
                    aria_controls: "request-turn-layer",
                    aria_label: "{selector_aria}",
                    onmounted: move |event| selector_ref.set(Some(event.data())),
                    onclick: move |_| layer_open.set(!layer_open()),
                    span { class: "request-turn-select-text", "{selected_turn_label}" }
                    span { class: "request-turn-chevron", aria_hidden: "true",
                        if layer_is_open {
                            {chevron_up()}
                        } else {
                            {chevron_down()}
                        }
                    }
                }
                if layer_is_open {
                    div {
                        class: "request-turn-layer",
                        id: "request-turn-layer",
                        role: "listbox",
                        aria_label: "选择轮次",
                        for option in turn_options.into_iter() {
                            button {
                                key: "{option.turn_number}",
                                class: if option.selected {
                                    "request-turn-option request-turn-option-selected"
                                } else {
                                    "request-turn-option"
                                },
                                r#type: "button",
                                role: "option",
                                aria_selected: if option.selected { "true" } else { "false" },
                                onmounted: move |event| {
                                    if option.selected
                                        || (option.first && !selected_turn_present)
                                    {
                                        focus_element(event.data());
                                    }
                                },
                                onclick: move |_| {
                                    if let Some(selection) = option.latest {
                                        selected.set(Some(selection));
                                    }
                                    layer_open.set(false);
                                },
                                span { class: "request-turn-dot", aria_hidden: "true" }
                                span { class: "request-turn-option-label", "{option.label}" }
                            }
                        }
                    }
                }
            }
            div {
                class: "request-attempts",
                role: "group",
                aria_label: "尝试",
                inert: if layer_is_open { Some("true") } else { None },
                for option in attempt_buttons.into_iter() {
                    button {
                        key: "{option.selection.request_id}",
                        class: "{option.class}",
                        r#type: "button",
                        disabled: !option.available,
                        aria_disabled: if option.available { "false" } else { "true" },
                        aria_pressed: if option.selected { "true" } else { "false" },
                        onclick: move |_| {
                            selected.set(Some(option.selection));
                        },
                        "{option.label}"
                        if !option.available {
                            span { class: "sr-only", "，详情不可用" }
                        }
                    }
                }
            }
            div { inert: if layer_is_open { Some("true") } else { None }, {detail_node} }
        }
    };

    rsx! {
        div {
            class: "request-root",
            onkeydown: move |event| {
                if layer_open() && event.key() == Key::Escape {
                    layer_open.set(false);
                }
            },
            div { class: "request-top-bar",
                button {
                    class: "icon-button request-back",
                    aria_label: "返回对话",
                    onmounted: move |event| focus_element(event.data()),
                    onclick: move |_| {
                        if layer_open() {
                            layer_open.set(false);
                        } else {
                            on_close.call(());
                        }
                    },
                    {back_icon()}
                }
                h1 {
                    class: "page-title request-title",
                    "tabindex": "-1",
                    onmounted: move |event| title_ref.set(Some(event.data())),
                    "最近请求"
                }
            }
            div { class: "request-scroll",
                p { class: "request-retention", "{retention}" }
                {body_node}
            }
        }
    }
}

/// 设置页：打开时读取当前摘要预填；API Key 只显示本次新输入（单行可见文本，
/// 关闭自动填充、拼写、自动纠正与自动大写，不自动读取剪贴板），已保存密钥不回显；
/// 思考强度按当前表单的目标配置实时判定，换源/换模型回到默认并显式提交档位或清空；
/// 角色设定支持多行回读/修改/清空，保存时按当前输入显式提交；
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
    let initial_role_prompt = initial.role_prompt().to_string();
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
    let mut role_prompt = use_signal(|| initial_role_prompt);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| Option::<SettingsError>::None);
    let role_window = dioxus::mobile::use_window();
    use_effect(move || {
        let _ = role_prompt();
        let _ = role_window.webview.evaluate_script(AUTO_GROW_ROLE_JS);
    });

    let snap = snapshot();
    let has_saved_key = matches!(&snap.settings, SettingsState::Ok { has_key: true, .. });
    let base_value = base_url();
    let model_value = model();
    let key_value = api_key();
    let role_value = role_prompt();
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
    let role_invalid = field_invalid(error_value.as_ref(), ErrorField::Role);
    let base_invalid_attr = if base_invalid { "true" } else { "false" };
    let model_invalid_attr = if model_invalid { "true" } else { "false" };
    let key_invalid_attr = if key_invalid { "true" } else { "false" };
    let role_invalid_attr = if role_invalid { "true" } else { "false" };
    let role_describedby = if role_invalid {
        "settings-role-hint settings-role-limit settings-error"
    } else {
        "settings-role-hint settings-role-limit"
    };
    let error_node = error_value.map(|error| {
        let text = error.text;
        rsx! {
            div {
                id: "settings-error",
                class: "settings-error",
                role: "alert",
                aria_live: "assertive",
                "{text}"
            }
        }
    });
    let saving_value = saving();
    let effort_value = reasoning_effort();
    let effort_changed_value = effort_changed();
    let effort_target = is_reasoning_effort_target(&base_value, &model_value);
    let effort_disabled = saving_value || !effort_target;
    let effort_group_disabled_attr = if effort_disabled { "true" } else { "false" };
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
    let effort_options = EFFORT_OPTIONS.into_iter().map(|(id, value, label, option)| {
        let selected = effort_value == option;
        rsx! {
            label {
                key: "{id}",
                class: effort_option_class(selected, effort_disabled),
                input {
                    id: "{id}",
                    class: "sr-only settings-radio-input",
                    r#type: "radio",
                    name: "settings-effort",
                    value: "{value}",
                    checked: selected,
                    disabled: effort_disabled,
                    onchange: move |_| {
                        select_effort(reasoning_effort, effort_changed, !effort_disabled, option);
                    },
                    onclick: move |_| {
                        select_effort(reasoning_effort, effort_changed, !effort_disabled, option);
                    },
                }
                span { class: "settings-radio-mark", aria_hidden: "true" }
                span { class: "settings-radio-text", "{label}" }
            }
        }
    });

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
                        {effort_options}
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
                        aria_describedby: "{role_describedby}",
                        value: "{role_value}",
                        disabled: saving_value,
                        oninput: move |event| role_prompt.set(event.value()),
                    }
                    div {
                        id: "settings-role-hint",
                        class: "settings-hint",
                        "描述你希望 mina 保持的身份、语气或回答方式；留空则使用默认设置。"
                    }
                    div {
                        id: "settings-role-limit",
                        class: "settings-hint",
                        "最多 2000 字"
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
                        let rx = super::request_save_settings_with_stream_and_effort_and_role(
                            base_url(),
                            model(),
                            api_key(),
                            Some(stream_enabled()),
                            ReasoningEffortUpdate::explicit(reasoning_effort()),
                            RolePromptUpdate::explicit(role_prompt()),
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
                                Ok(SaveSettingsOutcome::RoleTooLong) => {
                                    error.set(Some(SettingsError::new(
                                        "角色设定最多 2000 字",
                                        ErrorField::Role,
                                    )));
                                }
                                Ok(SaveSettingsOutcome::RoleInvalid) => {
                                    error.set(Some(SettingsError::new(
                                        "角色设定包含不支持的字符",
                                        ErrorField::Role,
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
