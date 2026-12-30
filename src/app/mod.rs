//! 产品宿主界面：对话根页面、更多菜单与系统返回处理。
//! 对话规则在 `chat`；这里只负责页面深度、入口菜单、焦点与返回优先级。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use dioxus::prelude::*;

use crate::chat::{ChatPage, ChatSnapshot, RecentRequestsPage, SettingsPage};
use crate::platform;

const STYLE_CSS: &str = include_str!("style.css");

/// 系统返回是否由 Rust UI 消费；为 false 时交 Android 把任务移到后台。
/// 菜单打开或处于设置页/最近请求页时为 true；根对话页且菜单关闭时为 false。
static BACK_CONSUMED: AtomicBool = AtomicBool::new(false);
/// 设置保存中：系统返回仍被消费，但不投递返回事件，避免保存失败后误离开设置页。
static SETTINGS_SAVING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Chat,
    Settings,
    RecentRequests,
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

pub fn app() -> Element {
    let mut page = use_signal(|| Page::Chat);
    let mut menu_open = use_signal(|| false);
    let mut recent_layer_open = use_signal(|| false);
    let mut settings_saving = use_signal(|| false);
    let sending = use_signal(|| false);
    let chat_snapshot = use_signal(ChatSnapshot::loading);
    let mut more_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut focus_more_pending = use_signal(|| false);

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
                if menu_open() {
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
        BACK_CONSUMED.store(page() != Page::Chat || menu_open(), Ordering::SeqCst);
    });

    use_effect(move || {
        if page() == Page::Chat && focus_more_pending() {
            focus_more_pending.set(false);
            focus_more_button(more_ref);
        }
    });

    let snap = chat_snapshot();
    let settings_enabled = snap.settings_enabled() && !sending();
    let menu_is_open = menu_open();
    let is_settings = page() == Page::Settings;
    let is_recent = page() == Page::RecentRequests;
    let shell_hidden = is_settings || is_recent;
    let shell_class = if shell_hidden {
        "app-shell app-shell-hidden"
    } else {
        "app-shell"
    };
    let more_class = if menu_is_open {
        "icon-button more-button more-button-open"
    } else {
        "icon-button more-button"
    };
    let more_expanded = if menu_is_open { "true" } else { "false" };
    let settings_disabled = if settings_enabled { "false" } else { "true" };
    let shell_aria_hidden = if shell_hidden { "true" } else { "false" };

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "{shell_class}",
            aria_hidden: "{shell_aria_hidden}",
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
                                page.set(Page::Settings);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            },
                            "设置"
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            onmounted: move |event| {
                                if !settings_enabled {
                                    focus_element(event.data());
                                }
                            },
                            onclick: move |_| {
                                menu_open.set(false);
                                recent_layer_open.set(false);
                                page.set(Page::RecentRequests);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            },
                            "最近请求"
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            onclick: move |_| {
                                close_menu_to_more(menu_open, page, focus_more_pending);
                                platform::event("maintenance_open");
                            },
                            "更新与诊断"
                        }
                    }
                }
            }
            ChatPage {
                visible: page() == Page::Chat,
                snapshot: chat_snapshot,
                sending: sending,
                on_open_settings: move |_| {
                    menu_open.set(false);
                    page.set(Page::Settings);
                    BACK_CONSUMED.store(true, Ordering::SeqCst);
                },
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
    }
}
