//! 对话页、最近请求页与设置页：只渲染快照/只读查询结果并发意图；规则、存档与控制器在各自模块。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::*;

use super::clear_ui::{retry_allowed, send_allowed, ActionGate};
use super::context_selection::{Omitted, Status};
use super::controller::{
    ChatPhase, ChatSnapshot, ConversationView, RetryOutcome, RetryRejection, SendOutcome,
    SendRejection, StreamProjectionState,
};
use super::conversation::{Role, Turn};
use super::memory_extract::{
    self, MemoryExtractionRecordView, MemoryExtractionResult, MemoryExtractionStage,
    MemoryExtractionSummary,
};
use super::recent::{self, Selection};
use super::requests::{RequestList, RequestRecord, RequestResult, RequestScopeToken};
use super::store::UnavailableReason;

mod settings;
pub use settings::SettingsPage;
mod profile;
pub use profile::ProfilePage;
mod memory;
pub use memory::MemoryPage;

const STYLE_CSS: &str = include_str!("style.css");
/// 仅在用户位于底部时跟随最新内容；跟随状态只由底部位置或用户实际向上滚动改变，
/// 不被输入法/布局/程序化滚动等非用户 scroll 事件误清；MutationObserver 在内容
/// 变更布局后补一次跟随。上滚后不再强制拉回，完成后也不强行跳回；不含对话内容。
const FOLLOW_LATEST_JS: &str = r#"requestAnimationFrame(function () {
  var body = document.querySelector('.chat-body');
  if (!body) { return; }
  if (body.dataset.minaFollowBound !== '1') {
    body.dataset.minaFollowBound = '1';
    if (body.dataset.minaFollowBottom !== '0' && body.dataset.minaFollowBottom !== '1') {
      body.dataset.minaFollowBottom = '1';
    }
    body.__minaLastTop = body.scrollTop;
    body.__minaLastHeight = body.clientHeight;
    var saveRoleScroll = function () {
      if (body.dataset.roleLoading === 'true') { return; }
      var role = body.dataset.role;
      if (role === undefined || body.dataset.minaRoleReady !== role) { return; }
      var map = window.__minaRoleScroll || {};
      map[role] = {
        top: body.scrollTop,
        follow: body.dataset.minaFollowBottom !== '0'
      };
      window.__minaRoleScroll = map;
    };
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
      saveRoleScroll();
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
  var role = body.dataset.role;
  if (role !== undefined) {
    var map = window.__minaRoleScroll || {};
    map[role] = { top: 0, follow: true };
    window.__minaRoleScroll = map;
    body.dataset.minaRoleReady = role;
  }
}"#;

/// 切回角色时恢复其进程内阅读位置；无记录或该角色已被清空时跟随最新。
fn restore_role_scroll_js(role_id: u64) -> String {
    format!(
        r#"requestAnimationFrame(function () {{
  var role = '{role_id}';
  var body = document.querySelector('.chat-body');
  if (!body) {{ return; }}
  var map = window.__minaRoleScroll || {{}};
  var saved = map[role];
  var hasMessages = body.querySelector('.chat-bubble') !== null;
  if (!saved || !hasMessages) {{
    body.dataset.minaFollowBottom = '1';
    body.scrollTop = body.scrollHeight;
  }} else {{
    body.dataset.minaFollowBottom = saved.follow ? '1' : '0';
    body.scrollTop = saved.follow ? body.scrollHeight : (saved.top || 0);
  }}
  body.__minaLastTop = body.scrollTop;
  body.__minaLastHeight = body.clientHeight;
  map[role] = {{ top: body.scrollTop, follow: body.dataset.minaFollowBottom !== '0' }};
  window.__minaRoleScroll = map;
  body.dataset.minaRoleReady = role;
  if (body.__minaScrollToLatest) {{ body.__minaScrollToLatest(false); }}
}});"#
    )
}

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

pub(super) fn focus_element(data: Rc<MountedData>) {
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
        UnavailableReason::UnsupportedVersion => {
            "本机对话来自更新版本，当前版本无法打开，请先更新应用"
        }
        UnavailableReason::CorruptNotPreserved => "本机对话损坏且无法保留原文件，已停用对话",
        UnavailableReason::Storage => "无法读取本机对话",
    }
}

fn action_gate(snapshot: &ChatSnapshot, has_draft: bool, sending: bool) -> ActionGate {
    ActionGate {
        clear_state: snapshot.clear_state,
        has_draft,
        sending,
        pending: snapshot.is_pending(),
        role_loading: snapshot.role_loading,
        in_flight: snapshot.in_flight_role_id.is_some() || snapshot.organizing_role_id.is_some(),
        settings_ok: !snapshot.settings.requires_recheck() && !snapshot.settings.is_newer(),
        configured: snapshot.settings.is_configured(),
    }
}

fn input_editable(snapshot: &ChatSnapshot) -> bool {
    !snapshot.loading
        && !snapshot.role_loading
        && !snapshot.clear_locks_chat()
        && snapshot.in_flight_role_id.is_none()
        && snapshot.organizing_role_id.is_none()
        && !snapshot.settings.requires_recheck()
        && !snapshot.settings.is_newer()
        && snapshot.settings.is_configured()
}

fn requests_unavailable(snapshot: &ChatSnapshot) -> bool {
    snapshot.clear_locks_chat()
        || snapshot.loading
        || snapshot.role_loading
        || snapshot.settings.requires_recheck()
        || snapshot.settings.is_newer()
        || snapshot.corrupted()
        || matches!(&snapshot.conversation, ConversationView::Loading)
        || matches!(&snapshot.conversation, ConversationView::Unavailable(_))
}

fn bubble_class(role: Role) -> &'static str {
    match role {
        Role::User => "chat-bubble chat-bubble-user",
        Role::Assistant => "chat-bubble chat-bubble-assistant",
    }
}

fn speaker_label(role: Role, role_name: &str) -> String {
    match role {
        Role::User => "你：".to_string(),
        Role::Assistant => format!("{role_name}："),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ScrollKey {
    role_id: u64,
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
        role_id: snapshot.selected_role_id,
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

pub(super) fn back_icon() -> Element {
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
    drafts: Signal<HashMap<u64, String>>,
    clear_reset_epoch: Signal<u64>,
    on_open_settings: EventHandler<()>,
) -> Element {
    let mut drafts = drafts;
    let mut notice = use_signal(|| Option::<Notice>::None);
    let mut sending = sending;
    let mut last_scroll_key = use_signal(|| Option::<ScrollKey>::None);
    let last_clear_reset = use_hook(|| Rc::new(Cell::new(*clear_reset_epoch.peek())));
    let last_role = use_hook(|| Rc::new(Cell::new(Option::<u64>::None)));
    let was_role_loading = use_hook(|| Rc::new(Cell::new(false)));

    // 使用当前 Dioxus 移动后端的 WebView 句柄执行静态滚动/输入框自适应脚本；
    // 不依赖新 Cargo feature，也不读取或发送任何对话内容。
    let window = dioxus::mobile::use_window();
    // 切换/加载完成后恢复该角色进程内阅读位置；首次进入或角色已被清空时跟随最新。
    let restore_window = window.clone();
    use_effect(move || {
        let snap = snapshot();
        if snap.loading || snap.role_loading {
            if snap.role_loading {
                was_role_loading.set(true);
            }
            return;
        }
        let role_id = snap.selected_role_id;
        let changed = last_role.get() != Some(role_id);
        let loading_finished = was_role_loading.get();
        if changed || loading_finished {
            last_role.set(Some(role_id));
            was_role_loading.set(false);
            if changed {
                notice.set(None);
            }
            last_scroll_key.set(Some(scroll_key(&snap)));
            let _ = restore_window
                .webview
                .evaluate_script(&restore_role_scroll_js(role_id));
        }
    });
    let scroll_window = window.clone();
    use_effect(move || {
        // 始终读取快照，保持对消息数量、phase、turn 与流式投影变化的订阅；隐藏时不滚动。
        let snap = snapshot();
        if !visible || snap.loading || snap.role_loading {
            return;
        }
        let key = scroll_key(&snap);
        let previous = last_scroll_key();
        let Some(previous) = previous else {
            return;
        };
        // 角色切换由上面的恢复 effect 处理；这里只跟随同一角色后续内容变化。
        if previous.role_id != key.role_id || previous == key {
            return;
        }
        let force = key.phase == ChatPhase::Waiting && previous.phase != ChatPhase::Waiting;
        last_scroll_key.set(Some(key));
        let _ = scroll_window.webview.evaluate_script(if force {
            FORCE_LATEST_JS
        } else {
            FOLLOW_LATEST_JS
        });
    });

    let grow_window = window.clone();
    use_effect(move || {
        let _ = drafts();
        let _ = snapshot().selected_role_id;
        let _ = grow_window.webview.evaluate_script(AUTO_GROW_INPUT_JS);
    });

    // 父层只在已提交清除（Cleared/Incomplete）递增重置代次；未开始/恢复不清，保留草稿与旧提示。
    let reset_window = window.clone();
    use_effect(move || {
        let epoch = clear_reset_epoch();
        if last_clear_reset.get() != epoch {
            last_clear_reset.set(epoch);
            let snap = snapshot();
            let role_id = snap.selected_role_id;
            drafts.write().remove(&role_id);
            notice.set(None);
            sending.set(false);
            last_scroll_key.set(Some(scroll_key(&snap)));
            let _ = reset_window.webview.evaluate_script(RESET_CHAT_VIEW_JS);
        }
    });

    // 切换角色先收起键盘；旧输入/草稿随 role_loading 隐藏，不进入新角色页面。
    let blur_window = window.clone();
    use_effect(move || {
        let snap = snapshot();
        if snap.role_loading {
            let _ = blur_window.webview.evaluate_script(BLUR_INPUT_JS);
        }
    });

    // 挂载时注册快照订阅（页面重建会重新订阅并立即取得当前快照）；页面隐藏期间仍持续更新。
    use_future(move || async move {
        let mut snapshot = snapshot;
        let Some(mut events) = super::start() else {
            return;
        };
        while let Some(next) = events.recv().await {
            let (current_clear_generation, current_timeline_generation) = {
                let current = snapshot.peek();
                (current.clear_generation, current.timeline_generation)
            };
            if next.clear_generation < current_clear_generation
                || next.timeline_generation < current_timeline_generation
            {
                continue;
            }
            snapshot.set(next);
        }
    });

    let snap = snapshot();
    let role_id = snap.selected_role_id;
    let role_name = snap
        .settings
        .selected_role()
        .map(|role| role.name.clone())
        .unwrap_or_else(|| "mina".to_string());
    let assistant_label = format!("{role_name}：");
    let settings_ok = !snap.settings.requires_recheck() && !snap.settings.is_newer();
    let configured = snap.settings.is_configured();
    let phase = snap.phase();
    let pending = snap.is_pending();
    let organizing_role_id = snap.organizing_role_id;
    let organizing = organizing_role_id.is_some();
    let processing = matches!(phase, ChatPhase::Waiting | ChatPhase::Streaming) && !organizing;
    let in_flight = snap.in_flight_role_id.is_some() || organizing;
    let busy_prompt = if snap.loading || snap.role_loading {
        None
    } else if let Some(id) = organizing_role_id {
        let name = snap
            .settings
            .role(id)
            .map(|role| role.name.clone())
            .unwrap_or_else(|| "其他角色".to_string());
        Some(format!("正在整理{name}的记忆，结束后可发送"))
    } else {
        snap.in_flight_role_id
            .filter(|id| *id != role_id)
            .map(|id| {
                let name = snap
                    .settings
                    .role(id)
                    .map(|role| role.name.clone())
                    .unwrap_or_else(|| "其他角色".to_string());
                format!("{name}正在等回复，结束后可发送")
            })
    };
    let settings_enabled =
        snap.settings_enabled() && !sending() && !snap.clear_locks_chat() && !organizing;
    let messages = snap.messages();
    let stream_projection = snap.stream();
    let streaming_text = if phase == ChatPhase::Streaming && !organizing {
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
        let label = assistant_label.clone();
        rsx! {
            div {
                class: "chat-bubble chat-bubble-assistant chat-bubble-streaming",
                span { class: "sr-only", "{label}" }
                "{text}"
            }
        }
    });
    let failed_partial_node = failed_partial.map(|text| {
        let text = text.to_string();
        let label = assistant_label.clone();
        rsx! {
            div {
                class: "chat-partial",
                div { class: "chat-partial-badge", "未完成 · 未保存" }
                div {
                    class: "chat-bubble chat-bubble-assistant chat-bubble-partial",
                    span { class: "sr-only", "{label}" }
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
    let draft_map = drafts();
    let draft_value = draft_map.get(&role_id).cloned().unwrap_or_default();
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
    let send_gate = action_gate(&snap, !draft_value.trim().is_empty(), sending());
    let send_disabled = !send_allowed(send_gate);
    let retry_allowed_now = retry_allowed(action_gate(&snap, false, sending()));
    let input_disabled = sending()
        || pending
        || in_flight
        || snap.clear_locks_chat()
        || snap.role_loading
        || !settings_ok
        || !configured;
    let loading_text = if snap.role_loading {
        "正在读取对话…"
    } else {
        "正在读取本机对话与配置"
    };
    let empty_text = format!("还没有对话，和{role_name}说点什么吧");
    let role_loading_attr = if snap.loading || snap.role_loading {
        "true"
    } else {
        "false"
    };
    let messages_label = format!("{role_name}的对话记录");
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
                "data-role": "{role_id}",
                "data-role-loading": "{role_loading_attr}",
                if corrupted && phase != ChatPhase::Loading {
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
                        aria_label: "{messages_label}",
                        aria_live: "polite",
                        aria_busy: "{aria_busy}",
                        for message in messages.iter() {
                            div {
                                key: "{message.id}",
                                class: bubble_class(message.role),
                                span { class: "sr-only", "{speaker_label(message.role, &role_name)}" }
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
                        p { class: "chat-state-message", "{loading_text}" }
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
                if phase == ChatPhase::Empty {
                    div {
                        class: "chat-state-block",
                        role: "status",
                        p { class: "chat-state-message", "{empty_text}" }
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
                    if retry_allowed_now {
                        button {
                            class: "chat-retry primary-button",
                            disabled: sending(),
                            onclick: move |_| {
                                let (current_role_id, timeline_generation, clear_generation, allowed) = {
                                    let snap = snapshot.peek();
                                    (
                                        snap.selected_role_id,
                                        snap.timeline_generation,
                                        snap.clear_generation,
                                        retry_allowed(
                                            action_gate(&snap, false, sending()),
                                        ),
                                    )
                                };
                                if !allowed || current_role_id != role_id {
                                    return;
                                }
                                sending.set(true);
                                notice.set(None);
                                let rx = super::request_retry(
                                    current_role_id,
                                    timeline_generation,
                                    clear_generation,
                                );
                                spawn(async move {
                                    match rx.await {
                                        Ok(RetryOutcome::Accepted { .. }) => {}
                                        Ok(RetryOutcome::Rejected(RetryRejection::Stale)) => {}
                                        Ok(RetryOutcome::Rejected(reason)) => {
                                            let current = snapshot.peek();
                                            if current.selected_role_id == current_role_id
                                                && current.timeline_generation
                                                    == timeline_generation
                                                && current.clear_generation == clear_generation
                                            {
                                                notice.set(Some(retry_rejection_notice(reason)));
                                            }
                                        }
                                        Err(_) => {
                                            let current = snapshot.peek();
                                            if current.selected_role_id == current_role_id
                                                && current.timeline_generation
                                                    == timeline_generation
                                                && current.clear_generation == clear_generation
                                            {
                                                notice.set(Some(Notice::error(
                                                    "应用内部错误，请重试",
                                                )));
                                            }
                                        }
                                    }
                                    sending.set(false);
                                });
                            },
                            "重试"
                        }
                    }
                }
                if let Some(prompt) = busy_prompt.as_ref() {
                    if !input_visible {
                        div {
                            class: "chat-busy-prompt",
                            role: "status",
                            aria_live: "polite",
                            "{prompt}"
                        }
                    }
                }
            }

            if input_visible {
                div {
                    class: "chat-input-area",
                    if let Some(prompt) = busy_prompt.as_ref() {
                        div {
                            class: "chat-busy-prompt",
                            role: "status",
                            aria_live: "polite",
                            "{prompt}"
                        }
                    }
                    {notice_node}
                    div {
                        class: "chat-input-row",
                        textarea {
                            class: "chat-input",
                            rows: 1,
                            placeholder: "输入消息…",
                            aria_label: "输入消息",
                            value: "{draft_value}",
                            disabled: input_disabled,
                            oninput: move |event| {
                                let snap = snapshot.peek();
                                if snap.selected_role_id != role_id
                                    || sending()
                                    || snap.is_pending()
                                    || !input_editable(&snap)
                                {
                                    return;
                                }
                                drafts.write().insert(role_id, event.value());
                            },
                        }
                        button {
                            class: "chat-send primary-button",
                            disabled: send_disabled,
                            onclick: move |_| {
                                let snap = snapshot.peek();
                                if snap.selected_role_id != role_id {
                                    return;
                                }
                                let text = {
                                    let guard = drafts.read();
                                    guard.get(&role_id).cloned().unwrap_or_default()
                                };
                                if text.trim().is_empty() {
                                    return;
                                }
                                if !send_allowed(action_gate(&snap, true, sending())) {
                                    return;
                                }
                                let timeline_generation = snap.timeline_generation;
                                let clear_generation = snap.clear_generation;
                                let sent_text = text.clone();
                                sending.set(true);
                                notice.set(None);
                                let rx = super::request_send(
                                    text,
                                    role_id,
                                    timeline_generation,
                                    clear_generation,
                                );
                                spawn(async move {
                                    let mut drafts = drafts;
                                    match rx.await {
                                        Ok(SendOutcome::Accepted { .. }) => {
                                            let unchanged = {
                                                let guard = drafts.read();
                                                guard.get(&role_id).is_some_and(|draft| {
                                                    draft == &sent_text
                                                })
                                            };
                                            if unchanged {
                                                drafts.write().remove(&role_id);
                                            }
                                        }
                                        Ok(SendOutcome::Rejected(SendRejection::Stale)) => {}
                                        Ok(SendOutcome::Rejected(reason)) => {
                                            let current = snapshot.peek();
                                            if current.selected_role_id == role_id
                                                && current.timeline_generation
                                                    == timeline_generation
                                                && current.clear_generation == clear_generation
                                            {
                                                notice.set(Some(send_rejection_notice(reason)));
                                            }
                                        }
                                        Err(_) => {
                                            let current = snapshot.peek();
                                            if current.selected_role_id == role_id
                                                && current.timeline_generation
                                                    == timeline_generation
                                                && current.clear_generation == clear_generation
                                            {
                                                notice.set(Some(Notice::error(
                                                    "应用内部错误，请重试",
                                                )));
                                            }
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
    profile: bool,
    memory: bool,
    related_history: bool,
    recent: bool,
    input: bool,
    unselected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExpandedField {
    Role,
    Profile,
    Memory,
    RelatedHistory,
    Recent,
    Input,
    Unselected,
}

fn toggle_expanded(mut expanded: Signal<ExpandedSections>, field: ExpandedField) {
    let mut next = expanded();
    match field {
        ExpandedField::Role => next.role = !next.role,
        ExpandedField::Profile => next.profile = !next.profile,
        ExpandedField::Memory => next.memory = !next.memory,
        ExpandedField::RelatedHistory => next.related_history = !next.related_history,
        ExpandedField::Recent => next.recent = !next.recent,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecentTab {
    Dialogue,
    Memory,
}

#[derive(Clone, PartialEq, Eq)]
enum MemoryExtractionListState {
    Loading,
    Ready {
        entries: Vec<MemoryExtractionSummary>,
        has_evicted: bool,
    },
    Unavailable,
}

#[derive(Clone, PartialEq, Eq)]
struct TurnOption {
    turn_number: u64,
    label: String,
    selected: bool,
    first: bool,
    latest: Option<Selection>,
    latest_over_budget: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct AttemptButton {
    selection: Selection,
    selected: bool,
    available: bool,
    over_budget: bool,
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
    memory_detail_open: Signal<bool>,
    on_close: EventHandler<()>,
) -> Element {
    let mut layer_open = layer_open;
    let mut memory_detail_open = memory_detail_open;
    let mut tab = use_signal(|| RecentTab::Dialogue);
    let mut list_state = use_signal(|| RequestListState::Loading);
    let mut list_applied = use_signal(|| Option::<(RequestScopeToken, u64)>::None);
    let mut selected = use_signal(|| Option::<Selection>::None);
    let mut detail = use_signal(|| Option::<RequestRecord>::None);
    let mut detail_unavailable = use_signal(|| Option::<u64>::None);
    let mut expanded = use_signal(ExpandedSections::default);
    let mut selector_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut title_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let layer_was_open = use_hook(|| Rc::new(RefCell::new(false)));
    let last_token = use_hook(|| Rc::new(Cell::new(Option::<RequestScopeToken>::None)));
    let previous_memory_detail = use_hook(|| Rc::new(Cell::new(false)));

    let window = dioxus::mobile::use_window();
    use_effect(move || {
        let _ = window.webview.evaluate_script(BLUR_INPUT_JS);
    });
    use_effect(move || {
        let open = memory_detail_open();
        let was = previous_memory_detail.get();
        if open != was {
            previous_memory_detail.set(open);
            if let Some(title) = title_ref() {
                focus_element(title);
            }
        }
    });

    let current_token = use_memo(move || {
        let snap = snapshot();
        RequestScopeToken {
            role_id: snap.selected_role_id,
            timeline_generation: snap.timeline_generation,
            clear_generation: snap.clear_generation,
        }
    });
    let query_key = use_memo(move || (current_token(), snapshot().request_revision));
    let unavailable = use_memo(move || requests_unavailable(&snapshot()));
    let selected_id = use_memo(move || selected().map(|selection| selection.request_id));

    // 角色/时间线/清除代次变化：清空旧归属的选择、详情与展开项，回到加载态后重新查询。
    use_effect(move || {
        let token = current_token();
        if last_token.get() != Some(token) {
            last_token.set(Some(token));
            list_state.set(RequestListState::Loading);
            list_applied.set(None);
            selected.set(None);
            detail.set(None);
            detail_unavailable.set(None);
            expanded.set(ExpandedSections::default());
            layer_open.set(false);
        }
    });

    // 列表查询：挂载、角色/时间线/清除代次与修订号变化时按需读取；丢弃旧 token/旧修订响应。
    use_effect(move || {
        let (token, revision) = query_key();
        if unavailable() {
            list_state.set(RequestListState::Unavailable);
            return;
        }
        let mut list_state = list_state;
        let mut list_applied = list_applied;
        let mut selected = selected;
        spawn(async move {
            let response = super::request_list(token).await;
            let (current_token, current_revision, current_unavailable) = {
                let snap = snapshot.peek();
                (
                    RequestScopeToken {
                        role_id: snap.selected_role_id,
                        timeline_generation: snap.timeline_generation,
                        clear_generation: snap.clear_generation,
                    },
                    snap.request_revision,
                    requests_unavailable(&snap),
                )
            };
            if current_unavailable || current_token != token || current_revision != revision {
                return;
            }
            if let Some((applied_token, applied_revision)) = *list_applied.peek() {
                if applied_token == token && applied_revision > revision {
                    return;
                }
            }
            match response {
                Ok(view) => {
                    if view.token != token {
                        return;
                    }
                    let list = view.list;
                    list_applied.set(Some((token, revision)));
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

    // 详情查询：选择、角色/时间线/清除代次或修订号变化时按需读取；只接受当前 token/选择且不旧于已显示版本的结果。
    use_effect(move || {
        let Some(request_id) = selected_id() else {
            return;
        };
        let (token, revision) = query_key();
        if unavailable() {
            return;
        }
        let mut detail = detail;
        let mut detail_unavailable = detail_unavailable;
        spawn(async move {
            let response = super::request_detail(request_id, token).await;
            let current_selection = *selected.peek();
            if current_selection.map(|selection| selection.request_id) != Some(request_id) {
                return;
            }
            let (current_token, current_revision, current_unavailable) = {
                let snap = snapshot.peek();
                (
                    RequestScopeToken {
                        role_id: snap.selected_role_id,
                        timeline_generation: snap.timeline_generation,
                        clear_generation: snap.clear_generation,
                    },
                    snap.request_revision,
                    requests_unavailable(&snap),
                )
            };
            if current_unavailable || current_token != token || current_revision != revision {
                return;
            }
            match response {
                Ok(view) => {
                    if view.token != token || view.id != request_id {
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
        let ready = !unavailable()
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
    let (groups, list_loading, list_unavailable, list_empty, has_evicted) = if unavailable() {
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
            latest_over_budget: group
                .attempts
                .last()
                .is_some_and(|summary| summary.over_budget),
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
            over_budget: option.over_budget,
            class: attempt_button_class(option.selected, option.available),
            label: recent::attempt_label(option.sequence),
        })
        .collect();
    let budget_omission_marker = recent::budget_omission_marker();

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
            let profile_text = content
                .and_then(|content| content.profile.as_deref())
                .unwrap_or("");
            let profile_kind = content.map(recent::profile_source);
            let profile_included =
                matches!(profile_kind, Some(recent::ProfileSourceKind::Included));
            let profile_omitted = content.is_some_and(|content| {
                content
                    .unselected
                    .iter()
                    .any(|item| matches!(item.source, Omitted::Profile))
            });
            let show_profile_row = !profile_omitted
                && matches!(
                    profile_kind,
                    Some(recent::ProfileSourceKind::NotSet | recent::ProfileSourceKind::Included)
                );
            let profile_label = recent::profile_source_label();
            let memory_status = content
                .map(recent::memory_source_status)
                .unwrap_or_default();
            let memory_included = content.is_some_and(|content| {
                content.memory_status == Status::Included && !content.memory.is_empty()
            });
            let memory_entries: Vec<&str> = content
                .map(|content| content.memory.iter().map(String::as_str).collect())
                .unwrap_or_default();
            let related_status = content
                .map(recent::history_source_status)
                .unwrap_or_default();
            let related_included = content.is_some_and(|content| {
                content.history_status == Status::Included && !content.related_history.is_empty()
            });
            let related_entries: Vec<(u64, &str)> = content
                .map(|content| {
                    content
                        .related_history
                        .iter()
                        .map(|entry| (entry.turn_number, entry.quote.as_str()))
                        .collect()
                })
                .unwrap_or_default();
            let recent_status = content
                .map(recent::recent_source_status)
                .unwrap_or_default();
            let recent_included = content.is_some_and(|content| !content.recent.is_empty());
            let recent_turns: Vec<(u64, Vec<(&'static str, String)>)> = content
                .map(|content| {
                    recent::history_turns(&content.recent)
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
            let has_unselected = content.is_some_and(|content| !content.unselected.is_empty());
            let over_budget = content.is_some_and(|content| content.over_budget);
            let show_budget = content.is_some_and(recent::has_budget_omission);
            let budget_summary = content.map(recent::budget_summary).unwrap_or_default();
            let unselected_rows: Vec<(String, &'static str)> = content
                .map(|content| {
                    content
                        .unselected
                        .iter()
                        .map(|entry| {
                            (
                                recent::unselected_item_label(entry),
                                recent::unselected_reason(entry.source, entry.reason),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let role_expanded = if expanded_value.role { "true" } else { "false" };
            let profile_expanded = if expanded_value.profile {
                "true"
            } else {
                "false"
            };
            let memory_expanded = if expanded_value.memory {
                "true"
            } else {
                "false"
            };
            let related_expanded = if expanded_value.related_history {
                "true"
            } else {
                "false"
            };
            let recent_expanded = if expanded_value.recent {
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
                                    span { class: "request-row-label", "角色设定（system）" }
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
                                    span { class: "request-row-label", "角色设定（system）" }
                                    span { class: "request-row-status", "未设置" }
                                }
                            }
                            if show_profile_row {
                                if profile_included {
                                    button {
                                        class: "request-row request-row-button",
                                        r#type: "button",
                                        aria_expanded: "{profile_expanded}",
                                        aria_controls: "request-profile-content",
                                        onclick: move |_| {
                                            toggle_expanded(expanded, ExpandedField::Profile);
                                        },
                                        span { class: "request-row-label", "{profile_label}" }
                                        span { class: "request-row-status", "已选入" }
                                        span { class: "request-chevron", aria_hidden: "true",
                                            if expanded_value.profile {
                                                {chevron_up()}
                                            } else {
                                                {chevron_down()}
                                            }
                                        }
                                    }
                                    if expanded_value.profile {
                                        div {
                                            class: "request-row-content",
                                            id: "request-profile-content",
                                            "{profile_text}"
                                        }
                                    }
                                } else {
                                    div { class: "request-row request-row-static",
                                        span { class: "request-row-label", "{profile_label}" }
                                        span { class: "request-row-status", "未设置" }
                                    }
                                }
                            }
                            if memory_included {
                                button {
                                    class: "request-row request-row-button",
                                    r#type: "button",
                                    aria_expanded: "{memory_expanded}",
                                    aria_controls: "request-role-memory-content",
                                    onclick: move |_| {
                                        toggle_expanded(expanded, ExpandedField::Memory);
                                    },
                                    span { class: "request-row-label", "角色记忆（system）" }
                                    span { class: "request-row-status", "{memory_status}" }
                                    span { class: "request-chevron", aria_hidden: "true",
                                        if expanded_value.memory {
                                            {chevron_up()}
                                        } else {
                                            {chevron_down()}
                                        }
                                    }
                                }
                                if expanded_value.memory {
                                    div {
                                        class: "request-row-content request-role-memory",
                                        id: "request-role-memory-content",
                                        for (index, block) in memory_entries.iter().enumerate() {
                                            div {
                                                key: "{index}",
                                                class: "request-role-memory-entry",
                                                "{block}"
                                            }
                                        }
                                    }
                                }
                            } else {
                                div { class: "request-row request-row-static",
                                    span { class: "request-row-label", "角色记忆（system）" }
                                    span { class: "request-row-status", "{memory_status}" }
                                }
                            }
                            if related_included {
                                button {
                                    class: "request-row request-row-button",
                                    r#type: "button",
                                    aria_expanded: "{related_expanded}",
                                    aria_controls: "request-related-history-content",
                                    onclick: move |_| {
                                        toggle_expanded(expanded, ExpandedField::RelatedHistory);
                                    },
                                    span { class: "request-row-label", "相关历史（system）" }
                                    span { class: "request-row-status", "{related_status}" }
                                    span { class: "request-chevron", aria_hidden: "true",
                                        if expanded_value.related_history {
                                            {chevron_up()}
                                        } else {
                                            {chevron_down()}
                                        }
                                    }
                                }
                                if expanded_value.related_history {
                                    div {
                                        class: "request-row-content request-related-history",
                                        id: "request-related-history-content",
                                        for (turn_number, quote) in related_entries.iter() {
                                            div {
                                                key: "{turn_number}",
                                                class: "request-related-history-turn",
                                                div {
                                                    class: "request-related-history-quote",
                                                    "{quote}"
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                div { class: "request-row request-row-static",
                                    span { class: "request-row-label", "相关历史（system）" }
                                    span { class: "request-row-status", "{related_status}" }
                                }
                            }
                            if recent_included {
                                button {
                                    class: "request-row request-row-button",
                                    r#type: "button",
                                    aria_expanded: "{recent_expanded}",
                                    aria_controls: "request-recent-content",
                                    onclick: move |_| {
                                        toggle_expanded(expanded, ExpandedField::Recent);
                                    },
                                    span { class: "request-row-label", "近期对话" }
                                    span { class: "request-row-status", "{recent_status}" }
                                    span { class: "request-chevron", aria_hidden: "true",
                                        if expanded_value.recent {
                                            {chevron_up()}
                                        } else {
                                            {chevron_down()}
                                        }
                                    }
                                }
                                if expanded_value.recent {
                                    div {
                                        class: "request-row-content request-history",
                                        id: "request-recent-content",
                                        for (turn_number, messages) in recent_turns.iter() {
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
                                    span { class: "request-row-label", "近期对话" }
                                    span { class: "request-row-status", "{recent_status}" }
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
                                span { class: "request-row-label", "本次输入（user）" }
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
                            if show_budget {
                                div { class: "request-budget-summary", role: "status", aria_live: "polite",
                                    p { class: "request-budget-title", "本次有内容因预算未带入" }
                                    p { class: "request-budget-detail", "{budget_summary}" }
                                }
                            }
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
                                    span { class: "request-section-actions",
                                        if over_budget {
                                            span { class: "request-section-badge", "{budget_omission_marker}" }
                                        }
                                        span { class: "request-chevron", aria_hidden: "true",
                                            if expanded_value.unselected {
                                                {chevron_up()}
                                            } else {
                                                {chevron_down()}
                                            }
                                        }
                                    }
                                }
                                if expanded_value.unselected {
                                    div {
                                        class: "request-unselected-content",
                                        id: "request-unselected-content",
                                        for (index, (label, reason)) in unselected_rows.iter().enumerate() {
                                            div {
                                                key: "{index}",
                                                class: "request-unselected-row",
                                                span { class: "request-unselected-range", "{label}" }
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
                                span { class: "request-turn-option-body",
                                    span { class: "request-turn-option-label", "{option.label}" }
                                    if option.latest_over_budget {
                                        span { class: "request-turn-marker", "{budget_omission_marker}" }
                                    }
                                }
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
                        span { class: "request-attempt-label", "{option.label}" }
                        if option.over_budget {
                            span { class: "request-attempt-marker", "{budget_omission_marker}" }
                        }
                        if !option.available {
                            span { class: "sr-only", "，详情不可用" }
                        }
                    }
                }
            }
            div { inert: if layer_is_open { Some("true") } else { None }, {detail_node} }
        }
    };

    let tab_value = tab();
    let memory_detail_open_value = memory_detail_open();
    let title_text = if memory_detail_open_value {
        "记忆整理"
    } else {
        "最近请求"
    };
    let back_label = if memory_detail_open_value {
        "返回记忆整理列表"
    } else {
        "返回对话"
    };
    let dialogue_selected = if tab_value == RecentTab::Dialogue {
        "true"
    } else {
        "false"
    };
    let memory_selected = if tab_value == RecentTab::Memory {
        "true"
    } else {
        "false"
    };
    let dialogue_tab_class = if tab_value == RecentTab::Dialogue {
        "request-tab request-tab-selected"
    } else {
        "request-tab"
    };
    let memory_tab_class = if tab_value == RecentTab::Memory {
        "request-tab request-tab-selected"
    } else {
        "request-tab"
    };

    rsx! {
        div {
            class: "request-root",
            onkeydown: move |event| {
                if event.key() == Key::Escape {
                    if memory_detail_open() {
                        memory_detail_open.set(false);
                    } else if layer_open() {
                        layer_open.set(false);
                    }
                }
            },
            div { class: "request-top-bar",
                button {
                    class: "icon-button request-back",
                    aria_label: "{back_label}",
                    onmounted: move |event| focus_element(event.data()),
                    onclick: move |_| {
                        if memory_detail_open() {
                            memory_detail_open.set(false);
                        } else if layer_open() {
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
                    "{title_text}"
                }
            }
            if !memory_detail_open_value {
                div {
                    class: "request-tabs",
                    role: "tablist",
                    aria_label: "最近请求类型",
                    button {
                        class: "{dialogue_tab_class}",
                        r#type: "button",
                        role: "tab",
                        aria_selected: "{dialogue_selected}",
                        onclick: move |_| {
                            if layer_open() {
                                layer_open.set(false);
                            }
                            memory_detail_open.set(false);
                            tab.set(RecentTab::Dialogue);
                        },
                        "对话"
                    }
                    button {
                        class: "{memory_tab_class}",
                        r#type: "button",
                        role: "tab",
                        aria_selected: "{memory_selected}",
                        onclick: move |_| {
                            if layer_open() {
                                layer_open.set(false);
                            }
                            memory_detail_open.set(false);
                            tab.set(RecentTab::Memory);
                        },
                        "记忆整理"
                    }
                }
            }
            div { class: "request-scroll",
                if tab_value == RecentTab::Memory || memory_detail_open_value {
                    MemoryExtractionPanel {
                        snapshot: snapshot,
                        memory_detail_open: memory_detail_open,
                    }
                } else {
                    p { class: "request-retention", "{retention}" }
                    {body_node}
                }
            }
        }
    }
}

fn memory_extraction_badge_class(result: Option<MemoryExtractionResult>) -> &'static str {
    match result {
        Some(MemoryExtractionResult::ProposalGenerated) => {
            "request-memory-badge request-memory-badge-success"
        }
        Some(MemoryExtractionResult::Failed(_)) | Some(MemoryExtractionResult::Invalid) => {
            "request-memory-badge request-memory-badge-error"
        }
        None => "request-memory-badge request-memory-badge-pending",
    }
}

fn memory_extraction_badge_label(
    stage: MemoryExtractionStage,
    written: bool,
    result: Option<MemoryExtractionResult>,
) -> &'static str {
    match result {
        Some(_) => memory_extract::result_text(result),
        None => memory_extract::stage_text(stage, written).0,
    }
}

fn memory_extraction_stage_line(
    stage: MemoryExtractionStage,
    written: bool,
    result: Option<MemoryExtractionResult>,
) -> String {
    let (stage_label, stage_note) = memory_extract::stage_text(stage, written);
    let result_label = memory_extract::result_text(result);
    match stage_note {
        Some(note) => format!("发送：{stage_label}（{note}） · 结果：{result_label}"),
        None => format!("发送：{stage_label} · 结果：{result_label}"),
    }
}

fn memory_extraction_content_status(record: &MemoryExtractionRecordView) -> &'static str {
    if record.body.is_none() {
        "不可用"
    } else {
        memory_extract::content_status_text(
            record.stage,
            record.handover,
            record.pre_write_rejected,
        )
    }
}

fn memory_extraction_card_node(
    summary: MemoryExtractionSummary,
    mut memory_detail_open: Signal<bool>,
    mut selected_id: Signal<Option<u64>>,
    mut detail: Signal<Option<MemoryExtractionRecordView>>,
    mut detail_unavailable: Signal<Option<u64>>,
    mut body_expanded: Signal<bool>,
) -> Element {
    let id = summary.id.get();
    let kind = memory_extract::kind_label();
    let range = memory_extract::range_text(summary.first_turn, summary.last_turn);
    let badge_label = memory_extraction_badge_label(summary.stage, summary.written, summary.result);
    let badge_class = memory_extraction_badge_class(summary.result);
    let stage_line = memory_extraction_stage_line(summary.stage, summary.written, summary.result);
    let source_line = format!(
        "来源：{} 轮对话 + 核心记忆全文/索引摘要",
        summary.turn_count
    );
    let meta_line = format!("受理顺序 #{} · 非流式", summary.accepted_order);
    let hint = match summary.result {
        Some(MemoryExtractionResult::ProposalGenerated) => Some("提案待记忆页确认保存"),
        Some(MemoryExtractionResult::Failed(_)) | Some(MemoryExtractionResult::Invalid) => {
            Some("记忆没有改变，可回记忆页重试")
        }
        None => None,
    };
    rsx! {
        button {
            key: "{id}",
            class: "request-memory-card",
            r#type: "button",
            onclick: move |_| {
                memory_detail_open.set(true);
                selected_id.set(Some(id));
                detail.set(None);
                detail_unavailable.set(None);
                body_expanded.set(false);
            },
            div { class: "request-memory-card-head",
                span { class: "request-memory-card-title", "{kind} · {range}" }
                span { class: "{badge_class}", "{badge_label}" }
            }
            div { class: "request-memory-meta", "{meta_line}" }
            div { class: "request-memory-source", "{source_line}" }
            div { class: "request-memory-stage", "{stage_line}" }
            if let Some(hint) = hint {
                div { class: "request-memory-hint", "{hint}" }
            }
        }
    }
}

fn memory_extraction_detail_node(
    record: &MemoryExtractionRecordView,
    mut body_expanded: Signal<bool>,
) -> Element {
    let kind = memory_extract::kind_label();
    let range = memory_extract::range_text(record.source.first_turn, record.source.last_turn);
    let dialogue_label = format!("{range}对话");
    let service_label = memory_extract::service_label(record.service);
    let model = if record.model.trim().is_empty() {
        "无法确认"
    } else {
        record.model.trim()
    };
    let (stage_label, stage_note) = memory_extract::stage_text(record.stage, record.written);
    let stage_value = match stage_note {
        Some(note) => format!("{stage_label}（{note}）"),
        None => stage_label.to_string(),
    };
    let result_label = memory_extract::result_text(record.result);
    let content_status = memory_extraction_content_status(record);
    let body_available = record.body.is_some();
    let dialogue_status = if body_available {
        format!("{} 轮", record.source.turn_count)
    } else {
        "不可用".to_string()
    };
    let remaining = (record.source.remaining_turns > 0)
        .then(|| format!("另有 {} 轮待下次整理", record.source.remaining_turns));
    let stage_unknown = matches!(record.stage, MemoryExtractionStage::Unknown);
    let result_failed = matches!(
        record.result,
        Some(MemoryExtractionResult::Failed(_)) | Some(MemoryExtractionResult::Invalid)
    );
    let result_proposal = matches!(
        record.result,
        Some(MemoryExtractionResult::ProposalGenerated)
    );
    let result_none = record.result.is_none();
    let hint = if result_proposal {
        Some("已生成提案，请在记忆页确认保存；保存前不会写入记忆。")
    } else if result_failed {
        Some("记忆没有改变，可回记忆页重试。")
    } else if result_none {
        Some("整理仍在进行；阶段与结果以最新证据为准。")
    } else {
        None
    };
    let hint_class = if result_failed {
        "request-memory-failure"
    } else {
        "request-memory-hint"
    };
    let body_open = body_expanded();
    let body_expanded_attr = if body_open { "true" } else { "false" };
    let expand_label = if body_open {
        "收起完整请求体"
    } else {
        "展开查看完整请求体"
    };
    let body = record.body.as_deref();
    let top_line = format!("{range} · {kind}请求，不属于聊天轮次");
    let service_line = format!("{service_label} · {model}");
    let order_line = format!("#{} · 非流式 · 当前角色时间线", record.accepted_order);
    rsx! {
        div { class: "request-memory-detail",
            p { class: "request-memory-range", "{top_line}" }
            div { class: "request-evidence", role: "status", aria_live: "polite",
                div { class: "request-evidence-row",
                    span { class: "request-evidence-label", "服务类别" }
                    span { class: "request-evidence-value", "{service_line}" }
                }
                div { class: "request-evidence-row",
                    span { class: "request-evidence-label", "受理顺序" }
                    span { class: "request-evidence-value", "{order_line}" }
                }
            }
            div { class: "request-evidence", role: "status", aria_live: "polite",
                div { class: "request-evidence-row",
                    span { class: "request-evidence-label", "阶段" }
                    span { class: "request-evidence-value", "{stage_value}" }
                }
                div { class: "request-evidence-row",
                    span { class: "request-evidence-label", "结果" }
                    span { class: "request-evidence-value", "{result_label}" }
                }
            }
            if stage_unknown {
                div { class: "request-memory-warning", role: "status",
                    "未收到可证实的阶段证据；按最强可证实状态显示，不推断已发出、已写出或收到响应。"
                }
            }
            if let Some(hint) = hint {
                div { class: "{hint_class}", role: "status", "{hint}" }
            }
            div { class: "request-section",
                div { class: "request-section-head",
                    h2 { class: "request-section-title", "请求内容" }
                    span { class: "request-section-hint", "按请求顺序" }
                }
                p { class: "request-memory-note", "完整请求体顶部含当前时间；以下分节与最终请求体一致。" }
                div { class: "request-row request-row-static",
                    span { class: "request-row-label", "固定整理指令" }
                    span { class: "request-row-status", "{content_status}" }
                }
                div { class: "request-row request-row-static",
                    span { class: "request-row-label", "{dialogue_label}" }
                    span { class: "request-row-status", "{dialogue_status}" }
                }
                div { class: "request-row request-row-static",
                    span { class: "request-row-label", "当前核心记忆全文" }
                    span { class: "request-row-status", "{content_status}" }
                }
                div { class: "request-row request-row-static",
                    span { class: "request-row-label", "二层索引摘要" }
                    span { class: "request-row-status", "{content_status}" }
                }
                div { class: "request-row request-row-static",
                    span { class: "request-row-label", "已纠正与已过去约束" }
                    span { class: "request-row-status", "{content_status}" }
                }
                div { class: "request-row request-row-static",
                    span { class: "request-row-label", "已移除来源锚点约束" }
                    span { class: "request-row-status", "{content_status}" }
                }
                if let Some(remaining) = remaining {
                    div { class: "request-memory-note", "{remaining}" }
                }
                if let Some(body_text) = body {
                    button {
                        class: "request-section-row request-section-row-button request-memory-expand",
                        r#type: "button",
                        aria_expanded: "{body_expanded_attr}",
                        aria_controls: "request-memory-body",
                        onclick: move |_| body_expanded.set(!body_open),
                        span { class: "request-section-title", "{expand_label}" }
                        span { class: "request-section-status", "最终请求体" }
                        span { class: "request-chevron", aria_hidden: "true",
                            if body_open {
                                {chevron_up()}
                            } else {
                                {chevron_down()}
                            }
                        }
                    }
                    if body_open {
                        div {
                            class: "request-row-content request-memory-body",
                            id: "request-memory-body",
                            "{body_text}"
                        }
                    }
                } else {
                    div { class: "request-row request-row-static",
                        span { class: "request-row-label", "完整请求体" }
                        span { class: "request-row-status", "不可用" }
                    }
                }
            }
            div { class: "request-memory-notes",
                p { class: "request-memory-note", "只保留在本次运行内存，不写入聊天历史、日志或诊断；进程结束、清除本机历史或角色时间线失效后不可用。" }
                p { class: "request-memory-note", "不显示其他角色/时间线数据；内部角色引用与批次不展示；不显示完整地址或密钥。" }
                p { class: "request-memory-note", "查看只读：不重发、不改变记忆、不推进整理范围。" }
            }
        }
    }
}

#[component]
fn MemoryExtractionPanel(
    snapshot: Signal<ChatSnapshot>,
    memory_detail_open: Signal<bool>,
) -> Element {
    let mut memory_detail_open = memory_detail_open;
    let mut list_state = use_signal(|| MemoryExtractionListState::Loading);
    let mut list_applied = use_signal(|| Option::<(RequestScopeToken, u64)>::None);
    let mut selected_id = use_signal(|| Option::<u64>::None);
    let mut detail = use_signal(|| Option::<MemoryExtractionRecordView>::None);
    let mut detail_unavailable = use_signal(|| Option::<u64>::None);
    let mut body_expanded = use_signal(|| false);
    let last_token = use_hook(|| Rc::new(Cell::new(Option::<RequestScopeToken>::None)));
    let token = use_memo(move || {
        let snap = snapshot();
        RequestScopeToken {
            role_id: snap.selected_role_id,
            timeline_generation: snap.timeline_generation,
            clear_generation: snap.clear_generation,
        }
    });
    let revision = use_memo(move || snapshot().memory_extraction_revision);
    let unavailable = use_memo(move || requests_unavailable(&snapshot()));

    use_effect(move || {
        let token = token();
        let revision = revision();
        let is_unavailable = unavailable();
        if last_token.get() != Some(token) {
            last_token.set(Some(token));
            list_state.set(MemoryExtractionListState::Loading);
            list_applied.set(None);
            selected_id.set(None);
            detail.set(None);
            detail_unavailable.set(None);
            body_expanded.set(false);
            memory_detail_open.set(false);
        }
        if is_unavailable {
            list_state.set(MemoryExtractionListState::Unavailable);
            selected_id.set(None);
            detail.set(None);
            detail_unavailable.set(None);
            body_expanded.set(false);
            memory_detail_open.set(false);
            return;
        }
        let mut list_state = list_state;
        let mut list_applied = list_applied;
        let mut selected_id = selected_id;
        let mut detail = detail;
        let mut detail_unavailable = detail_unavailable;
        let mut body_expanded = body_expanded;
        let mut memory_detail_open = memory_detail_open;
        spawn(async move {
            let response = super::request_memory_extraction_list(token).await;
            let (current_token, current_revision, current_unavailable) = {
                let snap = snapshot.peek();
                (
                    RequestScopeToken {
                        role_id: snap.selected_role_id,
                        timeline_generation: snap.timeline_generation,
                        clear_generation: snap.clear_generation,
                    },
                    snap.memory_extraction_revision,
                    requests_unavailable(&snap),
                )
            };
            if current_unavailable || current_token != token || current_revision != revision {
                return;
            }
            if let Some((applied_token, applied_revision)) = *list_applied.peek() {
                if applied_token == token && applied_revision > revision {
                    return;
                }
            }
            match response {
                Ok(view) => {
                    if view.role_id != token.role_id
                        || view.timeline_generation != token.timeline_generation
                        || view.clear_generation != token.clear_generation
                    {
                        return;
                    }
                    if view.memory_extraction_revision < revision {
                        return;
                    }
                    if let Some((applied_token, applied_revision)) = *list_applied.peek() {
                        if applied_token == token
                            && applied_revision > view.memory_extraction_revision
                        {
                            return;
                        }
                    }
                    list_applied.set(Some((token, view.memory_extraction_revision)));
                    let mut entries = view.list;
                    entries.sort_by(|a, b| b.accepted_order.cmp(&a.accepted_order));
                    let has_evicted = view.has_evicted;
                    let selected_now = *selected_id.peek();
                    if let Some(id) = selected_now {
                        if !entries.iter().any(|summary| summary.id.get() == id) {
                            selected_id.set(None);
                            detail.set(None);
                            detail_unavailable.set(None);
                            body_expanded.set(false);
                            memory_detail_open.set(false);
                        }
                    }
                    list_state.set(MemoryExtractionListState::Ready {
                        entries,
                        has_evicted,
                    });
                }
                Err(_) => {
                    list_state.set(MemoryExtractionListState::Unavailable);
                    selected_id.set(None);
                    detail.set(None);
                    detail_unavailable.set(None);
                    body_expanded.set(false);
                    memory_detail_open.set(false);
                }
            }
        });
    });

    use_effect(move || {
        if !memory_detail_open() && selected_id.peek().is_some() {
            selected_id.set(None);
            detail.set(None);
            detail_unavailable.set(None);
            body_expanded.set(false);
        }
    });

    use_effect(move || {
        let Some(id) = selected_id() else {
            return;
        };
        if !memory_detail_open() || unavailable() {
            return;
        }
        let token = token();
        let revision = revision();
        let mut detail = detail;
        let mut detail_unavailable = detail_unavailable;
        spawn(async move {
            let response = super::request_memory_extraction_detail(id, token).await;
            if *selected_id.peek() != Some(id) || !memory_detail_open() {
                return;
            }
            let (current_token, current_revision, current_unavailable) = {
                let snap = snapshot.peek();
                (
                    RequestScopeToken {
                        role_id: snap.selected_role_id,
                        timeline_generation: snap.timeline_generation,
                        clear_generation: snap.clear_generation,
                    },
                    snap.memory_extraction_revision,
                    requests_unavailable(&snap),
                )
            };
            if current_unavailable || current_token != token || current_revision != revision {
                return;
            }
            match response {
                Ok(view) => {
                    if view.id != id
                        || view.role_id != token.role_id
                        || view.timeline_generation != token.timeline_generation
                        || view.clear_generation != token.clear_generation
                    {
                        return;
                    }
                    if view.memory_extraction_revision < revision {
                        return;
                    }
                    if let Some((applied_token, applied_revision)) = *list_applied.peek() {
                        if applied_token == token
                            && applied_revision > view.memory_extraction_revision
                        {
                            return;
                        }
                    }
                    match view.record {
                        Some(record) => {
                            if record.id.get() != id {
                                return;
                            }
                            detail.set(Some(record));
                            detail_unavailable.set(None);
                        }
                        None => {
                            detail.set(None);
                            detail_unavailable.set(Some(id));
                        }
                    }
                }
                Err(_) => {
                    detail.set(None);
                    detail_unavailable.set(Some(id));
                }
            }
        });
    });

    let detail_open_now = memory_detail_open();
    let selected_now = selected_id();
    let detail_now = detail();
    let detail_unavailable_now = detail_unavailable();
    let list_snapshot = list_state();
    let (list_loading, list_unavailable, list_empty, has_evicted, cards): (
        bool,
        bool,
        bool,
        bool,
        Vec<Element>,
    ) = match list_snapshot {
        MemoryExtractionListState::Loading => (true, false, false, false, Vec::new()),
        MemoryExtractionListState::Unavailable => (false, true, false, false, Vec::new()),
        MemoryExtractionListState::Ready {
            entries,
            has_evicted,
        } => {
            let empty = entries.is_empty();
            let cards = entries
                .into_iter()
                .map(|summary| {
                    memory_extraction_card_node(
                        summary,
                        memory_detail_open,
                        selected_id,
                        detail,
                        detail_unavailable,
                        body_expanded,
                    )
                })
                .collect();
            (false, false, empty, has_evicted, cards)
        }
    };
    let retention_line = memory_extract::retention_text();
    let empty_text = memory_extract::list_empty_text();
    let retention_text = memory_extract::list_retention_text();
    let evicted_text = memory_extract::list_evicted_text();

    rsx! {
        div { class: "request-memory-view",
            if detail_open_now && selected_now.is_some() {
                if let Some(record) = detail_now.as_ref() {
                    {memory_extraction_detail_node(record, body_expanded)}
                } else if detail_unavailable_now == selected_now {
                    div { class: "request-state-block", role: "status", aria_live: "polite",
                        p { class: "request-state-message", "详情不可用" }
                    }
                } else {
                    div { class: "request-state-block", role: "status", aria_live: "polite",
                        p { class: "request-state-message", "正在读取最近请求…" }
                    }
                }
            } else {
                p { class: "request-retention", "{retention_line}" }
                p { class: "request-memory-note", "与对话轮次分开显示；不占对话轮次号/尝试号" }
                if list_loading {
                    div { class: "request-state-block", role: "status", aria_live: "polite",
                        p { class: "request-state-message", "正在读取最近请求…" }
                    }
                } else if list_unavailable {
                    div { class: "request-state-block", role: "status", aria_live: "polite",
                        p { class: "request-state-message", "详情不可用" }
                    }
                } else if list_empty {
                    if has_evicted {
                        div { class: "request-evicted-hint", role: "status", aria_live: "polite", "{evicted_text}" }
                    }
                    div { class: "request-state-block", role: "status",
                        p { class: "request-state-title", "{empty_text}" }
                        p { class: "request-state-helper", "{retention_text}" }
                    }
                } else {
                    if has_evicted {
                        div { class: "request-evicted-hint", role: "status", aria_live: "polite", "{evicted_text}" }
                    }
                    for card in cards.into_iter() {
                        {card}
                    }
                }
                div { class: "request-memory-notes",
                    p { class: "request-memory-note", "记录只在本次运行内存，不写入聊天历史、日志或诊断；进程结束、清除本机历史或角色时间线失效后不可用。" }
                    p { class: "request-memory-note", "对话视图保留既有轮次与尝试；记忆整理视图只显示当前角色时间线的记录，不显示其他角色。" }
                    p { class: "request-memory-note", "查看只读：不重发、不改变记忆、不推进整理范围。" }
                }
            }
        }
    }
}
