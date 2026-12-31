//! 产品宿主界面：对话根页面、更多菜单与系统返回处理。
//! 对话规则在 `chat`；这里只负责页面深度、入口菜单、焦点与返回优先级。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use dioxus::prelude::*;

use crate::chat::clear_ui::{
    clear_notices_on_send_start, reset_chat_view_for_outcome, should_reset_incomplete_state,
};
use crate::chat::{
    ChatPage, ChatSnapshot, ClearBlockReason, ClearOutcome, ClearResult, ClearState,
    RecentRequestsPage, SettingsPage,
};
use crate::platform;

const STYLE_CSS: &str = include_str!("style.css");

/// 系统返回是否由 Rust UI 消费；为 false 时交 Android 把任务移到后台。
/// 菜单打开或处于设置页/最近请求页/清除确认框时为 true；根对话页且菜单关闭时为 false。
static BACK_CONSUMED: AtomicBool = AtomicBool::new(false);
/// 设置保存中：系统返回仍被消费，但不投递返回事件，避免保存失败后误离开设置页。
static SETTINGS_SAVING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Chat,
    Settings,
    RecentRequests,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClearPanelView {
    Clearing,
    Incomplete,
    PendingVerification,
}

#[derive(Clone, Copy)]
struct ClearUiSignals {
    snapshot: Signal<ChatSnapshot>,
    sending: Signal<bool>,
    menu_open: Signal<bool>,
    clear_pending: Signal<bool>,
    clear_pending_generation: Signal<Option<u64>>,
    clear_unstarted_notice: Signal<bool>,
    clear_success_notice: Signal<bool>,
    clear_action_busy: Signal<bool>,
    focus_more_pending: Signal<bool>,
    chat_epoch: Signal<u64>,
    last_incomplete_generation: Signal<Option<u64>>,
}

fn focus_element(data: Rc<MountedData>) {
    spawn(async move {
        let _ = data.set_focus(true).await;
    });
}

fn focus_more_button(more_ref: Signal<Option<Rc<MountedData>>>) {
    if let Some(more) = more_ref() {
        focus_element(more);
    }
}

fn close_menu_to_more(
    mut menu_open: Signal<bool>,
    page: Signal<Page>,
    mut focus_more_pending: Signal<bool>,
) {
    menu_open.set(false);
    BACK_CONSUMED.store(page() != Page::Chat, Ordering::SeqCst);
    focus_more_pending.set(true);
}

fn return_to_chat(
    mut page: Signal<Page>,
    mut focus_more_pending: Signal<bool>,
    mut recent_layer_open: Signal<bool>,
) {
    page.set(Page::Chat);
    BACK_CONSUMED.store(false, Ordering::SeqCst);
    SETTINGS_SAVING.store(false, Ordering::SeqCst);
    recent_layer_open.set(false);
    focus_more_pending.set(true);
}

fn clear_panel_view(snapshot: &ChatSnapshot, pending: bool) -> Option<ClearPanelView> {
    match &snapshot.clear_state {
        ClearState::Incomplete => Some(ClearPanelView::Incomplete),
        ClearState::PendingVerification => Some(ClearPanelView::PendingVerification),
        ClearState::Clearing => Some(ClearPanelView::Clearing),
        ClearState::Ready if pending => Some(ClearPanelView::Clearing),
        ClearState::Ready => None,
    }
}

fn clear_lock_reason_text(snapshot: &ChatSnapshot) -> &'static str {
    match &snapshot.clear_state {
        ClearState::Clearing => "正在清除本机历史…",
        ClearState::Incomplete => "清除未完成，可能仍有本机数据。请检查存储空间后重试。",
        ClearState::PendingVerification => "暂时无法确认本机历史状态",
        ClearState::Ready => "",
    }
}

fn clear_block_reason_text(snapshot: &ChatSnapshot) -> &'static str {
    match snapshot.clear_block_reason() {
        Some(ClearBlockReason::Loading) => "正在读取本机对话与配置",
        Some(ClearBlockReason::UnsupportedVersion) => "本机对话来自更新版本，请先更新应用",
        Some(ClearBlockReason::Storage) => "无法读取本机对话，请检查存储后重启",
        Some(ClearBlockReason::InProgress) => clear_lock_reason_text(snapshot),
        None => "",
    }
}

fn apply_clear_outcome(outcome: ClearOutcome, is_start: bool, mut ui: ClearUiSignals) {
    let generation = outcome.clear_generation;
    let current_generation = ui.snapshot.peek().clear_generation;
    if generation < current_generation {
        ui.clear_pending.set(false);
        ui.clear_pending_generation.set(None);
        ui.clear_action_busy.set(false);
        return;
    }

    if reset_chat_view_for_outcome(outcome.result) {
        ui.sending.set(false);
        ui.chat_epoch.set((ui.chat_epoch)() + 1);
    }

    match outcome.result {
        ClearResult::Cleared => {
            ui.clear_unstarted_notice.set(false);
            ui.clear_success_notice.set(true);
            ui.focus_more_pending.set(true);
            if (ui.menu_open)() {
                ui.menu_open.set(false);
            }
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::NotStarted => {
            ui.clear_success_notice.set(false);
            ui.clear_unstarted_notice.set(true);
            ui.focus_more_pending.set(true);
            if (ui.menu_open)() {
                ui.menu_open.set(false);
            }
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::Restored => {
            ui.clear_success_notice.set(false);
            ui.clear_unstarted_notice.set(false);
            ui.focus_more_pending.set(true);
            if (ui.menu_open)() {
                ui.menu_open.set(false);
            }
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::Incomplete => {
            ui.clear_success_notice.set(false);
            ui.clear_unstarted_notice.set(false);
            ui.focus_more_pending.set(false);
            ui.last_incomplete_generation.set(Some(generation));
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::PendingVerification => {
            ui.clear_success_notice.set(false);
            ui.clear_unstarted_notice.set(false);
            ui.focus_more_pending.set(false);
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::Stale => {
            ui.clear_pending.set(false);
            ui.clear_pending_generation.set(None);
        }
        ClearResult::Blocked => {
            ui.clear_pending.set(false);
            ui.clear_pending_generation.set(None);
            if is_start {
                let state_ready = {
                    let snap = ui.snapshot.peek();
                    matches!(&snap.clear_state, ClearState::Ready)
                };
                if state_ready {
                    ui.clear_success_notice.set(false);
                    ui.clear_unstarted_notice.set(true);
                    ui.focus_more_pending.set(true);
                }
            }
        }
    }
    ui.clear_action_busy.set(false);
}

fn start_retry_clear(mut ui: ClearUiSignals) {
    if (ui.clear_action_busy)() {
        return;
    }
    let generation = ui.snapshot.peek().clear_generation;
    ui.clear_action_busy.set(true);
    ui.focus_more_pending.set(false);
    ui.clear_pending_generation.set(None);
    ui.clear_pending.set(true);
    spawn(async move {
        let mut ui = ui;
        match crate::chat::request_retry_clear(generation).await {
            Ok(outcome) => apply_clear_outcome(outcome, false, ui),
            Err(_) => {
                ui.clear_pending.set(false);
                ui.clear_pending_generation.set(None);
                ui.clear_action_busy.set(false);
            }
        }
    });
}

fn start_recheck_clear(mut ui: ClearUiSignals) {
    if (ui.clear_action_busy)() {
        return;
    }
    let generation = ui.snapshot.peek().clear_generation;
    ui.clear_action_busy.set(true);
    ui.focus_more_pending.set(false);
    ui.clear_pending_generation.set(None);
    ui.clear_pending.set(true);
    spawn(async move {
        let mut ui = ui;
        match crate::chat::request_recheck_clear(generation).await {
            Ok(outcome) => apply_clear_outcome(outcome, false, ui),
            Err(_) => {
                ui.clear_pending.set(false);
                ui.clear_pending_generation.set(None);
                ui.clear_action_busy.set(false);
            }
        }
    });
}

fn more_icon() -> Element {
    rsx! {
        svg {
            class: "icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            "aria-hidden": "true",
            circle { cx: "12", cy: "6", r: "1.6", fill: "currentColor" }
            circle { cx: "12", cy: "12", r: "1.6", fill: "currentColor" }
            circle { cx: "12", cy: "18", r: "1.6", fill: "currentColor" }
        }
    }
}

#[component]
fn ClearConfirmDialog(on_cancel: EventHandler<()>, on_confirm: EventHandler<()>) -> Element {
    let mut cancel_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut confirm_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let cancel = on_cancel;
    let confirm = on_confirm;

    rsx! {
        div { class: "clear-dialog-overlay",
            div {
                class: "clear-dialog-backdrop",
                aria_hidden: "true",
                onclick: move |_| cancel.call(()),
            }
            div {
                class: "clear-dialog",
                role: "dialog",
                aria_modal: "true",
                aria_labelledby: "clear-dialog-title",
                aria_describedby: "clear-dialog-desc",
                onkeydown: move |event| {
                    if event.key() == Key::Escape {
                        event.prevent_default();
                        cancel.call(());
                    }
                },
                h2 { id: "clear-dialog-title", class: "clear-dialog-title", "清除本机历史？" }
                div { id: "clear-dialog-desc", class: "clear-dialog-body",
                    p { "将删除全部聊天、草稿、未完成的回复、最近请求及相关副本，无法恢复。" }
                    p { "保留角色设定、模型设置和 API Key。角色设定仍会影响回复。" }
                    p { "进行中的回复会停止显示。已发往外部服务的数据无法撤回。" }
                }
                div { class: "clear-dialog-actions",
                    button {
                        class: "secondary-button clear-dialog-cancel",
                        r#type: "button",
                        onmounted: move |event| {
                            let data = event.data();
                            cancel_ref.set(Some(data.clone()));
                            focus_element(data);
                        },
                        onkeydown: move |event| {
                            if event.key() == Key::Tab {
                                event.prevent_default();
                                if let Some(confirm) = confirm_ref() {
                                    focus_element(confirm);
                                }
                            }
                        },
                        onclick: move |_| cancel.call(()),
                        "取消"
                    }
                    button {
                        class: "primary-button clear-dialog-confirm",
                        r#type: "button",
                        onmounted: move |event| confirm_ref.set(Some(event.data())),
                        onkeydown: move |event| {
                            if event.key() == Key::Tab {
                                event.prevent_default();
                                if let Some(cancel) = cancel_ref() {
                                    focus_element(cancel);
                                }
                            }
                        },
                        onclick: move |_| confirm.call(()),
                        "确认清除"
                    }
                }
            }
        }
    }
}

pub fn app() -> Element {
    let mut page = use_signal(|| Page::Chat);
    let mut menu_open = use_signal(|| false);
    let mut clear_dialog_open = use_signal(|| false);
    let mut recent_layer_open = use_signal(|| false);
    let mut settings_saving = use_signal(|| false);
    let mut sending = use_signal(|| false);
    let chat_snapshot = use_signal(ChatSnapshot::loading);
    let mut more_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut focus_more_pending = use_signal(|| false);
    let mut clear_pending = use_signal(|| false);
    let mut clear_pending_generation = use_signal(|| Option::<u64>::None);
    let mut clear_unstarted_notice = use_signal(|| false);
    let mut clear_success_notice = use_signal(|| false);
    let clear_action_busy = use_signal(|| false);
    let mut chat_epoch = use_signal(|| 0u64);
    let mut last_incomplete_generation = use_signal(|| Option::<u64>::None);
    let clear_ui = ClearUiSignals {
        snapshot: chat_snapshot,
        sending,
        menu_open,
        clear_pending,
        clear_pending_generation,
        clear_unstarted_notice,
        clear_success_notice,
        clear_action_busy,
        focus_more_pending,
        chat_epoch,
        last_incomplete_generation,
    };

    // 系统返回键在 Java 主线程触发，UI 状态只在 Dioxus 任务线程修改：
    // 用 channel 传一个「返回」消息，通过 Option::take 把接收端移入异步任务（只移动一次）。
    let back_rx_holder = use_hook(|| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        platform::set_back_handler(move || {
            if BACK_CONSUMED.load(Ordering::SeqCst) {
                if !SETTINGS_SAVING.load(Ordering::SeqCst) {
                    let _ = tx.send(());
                }
                true
            } else {
                false
            }
        });
        Rc::new(RefCell::new(Some(rx)))
    });

    use_future(move || {
        let receiver = back_rx_holder.borrow_mut().take();
        async move {
            let Some(mut rx) = receiver else {
                return;
            };
            while rx.recv().await.is_some() {
                if clear_dialog_open() {
                    // 清除确认框打开时先取消确认，不退出应用。
                    clear_dialog_open.set(false);
                    focus_more_pending.set(true);
                    BACK_CONSUMED.store(page() != Page::Chat, Ordering::SeqCst);
                } else if menu_open() {
                    // 菜单打开时先关菜单，不退出应用。
                    close_menu_to_more(menu_open, page, focus_more_pending);
                } else if page() == Page::Settings && !settings_saving() {
                    // 设置保存中忽略返回，等保存结果出来再导航。
                    return_to_chat(page, focus_more_pending, recent_layer_open);
                } else if page() == Page::RecentRequests {
                    // 轮次选择层打开时先关闭选择层；关闭后返回对话。
                    if recent_layer_open() {
                        recent_layer_open.set(false);
                    } else {
                        return_to_chat(page, focus_more_pending, recent_layer_open);
                    }
                }
            }
        }
    });

    use_effect(move || {
        BACK_CONSUMED.store(
            page() != Page::Chat || menu_open() || clear_dialog_open(),
            Ordering::SeqCst,
        );
    });

    use_effect(move || {
        if page() == Page::Chat && focus_more_pending() && !menu_open() && !clear_dialog_open() {
            focus_more_pending.set(false);
            focus_more_button(more_ref);
        }
    });

    // 清除后首次发送/重试开始时收起成功或未开始提示，避免遮住新消息。
    let previous_sending = use_hook(|| Rc::new(RefCell::new(*sending.peek())));
    use_effect(move || {
        let current = sending();
        let previous = *previous_sending.borrow();
        *previous_sending.borrow_mut() = current;
        if clear_notices_on_send_start(previous, current) {
            clear_unstarted_notice.set(false);
            clear_success_notice.set(false);
        }
    });

    // 确认后本地立即遮蔽；待快照代次/清除状态追上结果后结束 pending。
    use_effect(move || {
        let snap = chat_snapshot();
        let pending = clear_pending();
        let expected = clear_pending_generation();
        if pending && expected.is_some_and(|generation| snap.clear_generation >= generation) {
            clear_pending.set(false);
            clear_pending_generation.set(None);
        } else if !pending && expected.is_some() {
            clear_pending_generation.set(None);
        }
    });

    // 已提交的未完成清除不再恢复旧草稿/页面状态。
    use_effect(move || {
        let snap = chat_snapshot();
        if should_reset_incomplete_state(
            snap.clear_state,
            snap.clear_generation,
            last_incomplete_generation(),
        ) {
            last_incomplete_generation.set(Some(snap.clear_generation));
            sending.set(false);
            chat_epoch.set(chat_epoch() + 1);
        }
    });

    let previous_clear_panel = use_hook(|| Rc::new(RefCell::new(None::<ClearPanelView>)));
    use_effect(move || {
        let snap = chat_snapshot();
        let pending = clear_pending();
        let view = clear_panel_view(&snap, pending);
        let previous = *previous_clear_panel.borrow();
        if previous.is_some() && view.is_none() {
            focus_more_pending.set(true);
        }
        *previous_clear_panel.borrow_mut() = view;
    });

    let snap = chat_snapshot();
    let dialog_open = clear_dialog_open();
    let clear_locks_chat = snap.clear_locks_chat();
    let settings_enabled = snap.settings_enabled() && !sending() && !clear_locks_chat;
    let recent_enabled = !clear_locks_chat;
    let clear_enabled = snap.clear_available();
    let clear_reason = clear_block_reason_text(&snap);
    let clear_lock_reason = clear_lock_reason_text(&snap);
    let settings_reason = if clear_locks_chat {
        clear_lock_reason
    } else {
        ""
    };
    let recent_reason = if clear_locks_chat {
        clear_lock_reason
    } else {
        ""
    };
    let clear_view = clear_panel_view(&snap, clear_pending());
    let clear_panel_active = clear_view.is_some();
    let menu_is_open = menu_open();
    let is_settings = page() == Page::Settings;
    let is_recent = page() == Page::RecentRequests;
    let shell_hidden = is_settings || is_recent;
    let shell_class = if shell_hidden {
        "app-shell app-shell-hidden"
    } else {
        "app-shell"
    };
    let shell_inert = if dialog_open { Some("true") } else { None };
    let more_class = if menu_is_open {
        "icon-button more-button more-button-open"
    } else {
        "icon-button more-button"
    };
    let more_expanded = if menu_is_open { "true" } else { "false" };
    let settings_disabled = if settings_enabled { "false" } else { "true" };
    let recent_disabled = if recent_enabled { "false" } else { "true" };
    let clear_disabled = if clear_enabled { "false" } else { "true" };
    let clear_describedby = if !clear_reason.is_empty() {
        "clear-menu-reason"
    } else {
        ""
    };
    let shell_aria_hidden = if shell_hidden || dialog_open {
        "true"
    } else {
        "false"
    };
    let chat_aria_hidden = if clear_panel_active { "true" } else { "false" };
    let chat_inert = if clear_panel_active {
        Some("true")
    } else {
        None
    };
    let clear_panel_node = clear_view.map(|view| {
        let (card_class, message_class, message, role, live) = match view {
            ClearPanelView::Clearing => (
                "clear-state-card",
                "clear-state-message",
                "正在清除本机历史…",
                "status",
                "polite",
            ),
            ClearPanelView::Incomplete => (
                "clear-state-card clear-state-card-error",
                "clear-state-message clear-state-message-error",
                "清除未完成，可能仍有本机数据。请检查存储空间后重试。",
                "alert",
                "assertive",
            ),
            ClearPanelView::PendingVerification => (
                "clear-state-card clear-state-card-warning",
                "clear-state-message clear-state-message-warning",
                "暂时无法确认本机历史状态",
                "status",
                "polite",
            ),
        };
        let action_node = match view {
            ClearPanelView::Clearing => None,
            ClearPanelView::Incomplete => Some(rsx! {
                button {
                    class: "primary-button clear-state-action",
                    r#type: "button",
                    disabled: clear_action_busy(),
                    onclick: move |_| start_retry_clear(clear_ui),
                    "重试清除"
                }
            }),
            ClearPanelView::PendingVerification => Some(rsx! {
                button {
                    class: "primary-button clear-state-action",
                    r#type: "button",
                    disabled: clear_action_busy(),
                    onclick: move |_| start_recheck_clear(clear_ui),
                    "重新检查"
                }
            }),
        };
        rsx! {
            div { class: "clear-state-panel",
                div { class: "clear-state-inner",
                    div {
                        class: "{card_class}",
                        "tabindex": "-1",
                        role: "{role}",
                        aria_live: "{live}",
                        onmounted: move |event| {
                            if !menu_open() && !clear_dialog_open() {
                                focus_element(event.data());
                            }
                        },
                        p { class: "{message_class}", "{message}" }
                        {action_node}
                    }
                }
            }
        }
    });
    let notice_node = if !clear_panel_active && clear_success_notice() {
        Some(rsx! {
            div { class: "app-clear-notice-wrap",
                div {
                    class: "app-clear-notice app-clear-notice-success",
                    role: "status",
                    aria_live: "polite",
                    "本机历史已清除"
                }
            }
        })
    } else if !clear_panel_active && clear_unstarted_notice() {
        Some(rsx! {
            div { class: "app-clear-notice-wrap",
                div {
                    class: "app-clear-notice app-clear-notice-error",
                    role: "alert",
                    aria_live: "assertive",
                    "未能开始清除，历史仍保留。请稍后重试。"
                }
            }
        })
    } else {
        None
    };
    let dialog_node = if dialog_open {
        Some(rsx! {
            ClearConfirmDialog {
                on_cancel: move |_| {
                    clear_dialog_open.set(false);
                    focus_more_pending.set(true);
                    BACK_CONSUMED.store(page() != Page::Chat, Ordering::SeqCst);
                },
                on_confirm: move |_| {
                    if !clear_dialog_open() {
                        return;
                    }
                    clear_dialog_open.set(false);
                    clear_unstarted_notice.set(false);
                    clear_success_notice.set(false);
                    clear_pending_generation.set(None);
                    clear_pending.set(true);
                    focus_more_pending.set(false);
                    BACK_CONSUMED.store(page() != Page::Chat, Ordering::SeqCst);
                    let generation = chat_snapshot.peek().clear_generation;
                    let ui = clear_ui;
                    spawn(async move {
                        let mut ui = ui;
                        match crate::chat::request_clear(generation).await {
                            Ok(outcome) => apply_clear_outcome(outcome, true, ui),
                            Err(_) => {
                                ui.clear_pending.set(false);
                                ui.clear_pending_generation.set(None);
                                ui.clear_success_notice.set(false);
                                ui.clear_unstarted_notice.set(true);
                                ui.focus_more_pending.set(true);
                            }
                        }
                    });
                },
            }
        })
    } else {
        None
    };

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "{shell_class}",
            aria_hidden: "{shell_aria_hidden}",
            inert: shell_inert,
            div {
                class: "top-bar-wrap",
                onkeydown: move |event| {
                    if menu_open() && event.key() == Key::Escape {
                        close_menu_to_more(menu_open, page, focus_more_pending);
                    }
                },
                header {
                    class: "top-bar",
                    onclick: move |_| {
                        if menu_open() {
                            close_menu_to_more(menu_open, page, focus_more_pending);
                        }
                    },
                    h1 { class: "wordmark", "mina" }
                    button {
                        class: "{more_class}",
                        aria_label: "更多",
                        aria_haspopup: "menu",
                        aria_expanded: "{more_expanded}",
                        onmounted: move |event| more_ref.set(Some(event.data())),
                        onclick: move |event| {
                            event.stop_propagation();
                            if menu_open() {
                                close_menu_to_more(menu_open, page, focus_more_pending);
                            } else {
                                if !clear_panel_active {
                                    clear_unstarted_notice.set(false);
                                    clear_success_notice.set(false);
                                }
                                menu_open.set(true);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            }
                        },
                        {more_icon()}
                    }
                }
                if menu_is_open {
                    div {
                        class: "more-menu",
                        role: "menu",
                        aria_label: "更多菜单",
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: !settings_enabled,
                            aria_disabled: "{settings_disabled}",
                            onmounted: move |event| {
                                if settings_enabled {
                                    focus_element(event.data());
                                }
                            },
                            onclick: move |_| {
                                if !settings_enabled {
                                    return;
                                }
                                menu_open.set(false);
                                clear_unstarted_notice.set(false);
                                clear_success_notice.set(false);
                                page.set(Page::Settings);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            },
                            "设置"
                            if !settings_reason.is_empty() {
                                span { class: "sr-only", "，{settings_reason}" }
                            }
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: !recent_enabled,
                            aria_disabled: "{recent_disabled}",
                            onmounted: move |event| {
                                if !settings_enabled && recent_enabled {
                                    focus_element(event.data());
                                }
                            },
                            onclick: move |_| {
                                if !recent_enabled {
                                    return;
                                }
                                menu_open.set(false);
                                clear_unstarted_notice.set(false);
                                clear_success_notice.set(false);
                                recent_layer_open.set(false);
                                page.set(Page::RecentRequests);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            },
                            "最近请求"
                            if !recent_reason.is_empty() {
                                span { class: "sr-only", "，{recent_reason}" }
                            }
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            onmounted: move |event| {
                                if !settings_enabled && !recent_enabled {
                                    focus_element(event.data());
                                }
                            },
                            onclick: move |_| {
                                if !clear_panel_active {
                                    clear_unstarted_notice.set(false);
                                    clear_success_notice.set(false);
                                }
                                close_menu_to_more(menu_open, page, focus_more_pending);
                                platform::event("maintenance_open");
                            },
                            "更新与诊断"
                        }
                        div { class: "menu-divider", role: "separator" }
                        button {
                            class: "menu-item menu-item-danger",
                            role: "menuitem",
                            disabled: !clear_enabled,
                            aria_disabled: "{clear_disabled}",
                            aria_describedby: "{clear_describedby}",
                            onclick: move |_| {
                                if !clear_enabled {
                                    return;
                                }
                                menu_open.set(false);
                                clear_unstarted_notice.set(false);
                                clear_success_notice.set(false);
                                focus_more_pending.set(false);
                                clear_dialog_open.set(true);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            },
                            "清除本机历史…"
                        }
                        if !clear_reason.is_empty() {
                            div { id: "clear-menu-reason", class: "menu-reason", "{clear_reason}" }
                        }
                    }
                }
            }
            div { class: "app-content",
                div {
                    class: "app-chat",
                    aria_hidden: "{chat_aria_hidden}",
                    inert: chat_inert,
                    ChatPage {
                        visible: page() == Page::Chat && !clear_panel_active,
                        snapshot: chat_snapshot,
                        sending: sending,
                        clear_reset_epoch: chat_epoch,
                        on_open_settings: move |_| {
                            if chat_snapshot.peek().clear_locks_chat() {
                                return;
                            }
                            menu_open.set(false);
                            clear_unstarted_notice.set(false);
                            clear_success_notice.set(false);
                            page.set(Page::Settings);
                            BACK_CONSUMED.store(true, Ordering::SeqCst);
                        },
                    }
                }
                {notice_node}
                {clear_panel_node}
            }
            if menu_is_open {
                div {
                    class: "menu-backdrop",
                    aria_hidden: "true",
                    onclick: move |_| close_menu_to_more(menu_open, page, focus_more_pending),
                }
            }
        }
        if is_settings {
            SettingsPage {
                snapshot: chat_snapshot,
                on_close: move |_| {
                    if !settings_saving() {
                        return_to_chat(page, focus_more_pending, recent_layer_open);
                    }
                },
                on_saved: move |_| {
                    return_to_chat(page, focus_more_pending, recent_layer_open);
                },
                on_saving_change: move |saving| {
                    settings_saving.set(saving);
                    SETTINGS_SAVING.store(saving, Ordering::SeqCst);
                },
            }
        }
        if is_recent {
            RecentRequestsPage {
                snapshot: chat_snapshot,
                layer_open: recent_layer_open,
                on_close: move |_| {
                    return_to_chat(page, focus_more_pending, recent_layer_open);
                },
            }
        }
        {dialog_node}
    }
}
