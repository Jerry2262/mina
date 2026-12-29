//! 产品宿主界面：首页、页面深度与系统返回处理。
//! 对话规则在 `chat`；这里只负责入口、页面栈，以及对话页的挂载/隐藏。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use dioxus::prelude::*;

use crate::chat::{ChatPage, ChatSnapshot, SettingsPage};
use crate::platform;

const STYLE_CSS: &str = include_str!("style.css");

/// 当前是否处于首页之外（可返回上一级）。系统返回回调在 Java 主线程读取。
static ON_SUBPAGE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Chat,
    Settings,
}

pub fn app() -> Element {
    let mut page = use_signal(|| Page::Home);
    let mut chat_entered = use_signal(|| false);
    let mut settings_saving = use_signal(|| false);
    let chat_snapshot = use_signal(ChatSnapshot::loading);

    // 系统返回键在 Java 主线程触发，UI 状态只在 Dioxus 任务线程修改：
    // 用 channel 传一个「返回」消息，通过 Option::take 把接收端移入异步任务（只移动一次）。
    let back_rx_holder = use_hook(|| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        platform::set_back_handler(move || {
            if ON_SUBPAGE.load(Ordering::SeqCst) {
                let _ = tx.send(());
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
                match page() {
                    Page::Home => {}
                    Page::Chat => page.set(Page::Home),
                    Page::Settings => {
                        // 设置保存中忽略返回，等保存结果出来再导航。
                        if !settings_saving() {
                            page.set(Page::Chat);
                        }
                    }
                }
            }
        }
    });

    use_effect(move || {
        ON_SUBPAGE.store(page() != Page::Home, Ordering::SeqCst);
    });

    rsx! {
        style { "{STYLE_CSS}" }
        if page() == Page::Home {
            div {
                class: "app-root",
                h1 { class: "brand-title", "mina" }
                p { class: "brand-subtitle", "个人生活伴侣" }

                div {
                    class: "content-width home-card",
                    onclick: move |_| {
                        chat_entered.set(true);
                        page.set(Page::Chat);
                    },
                    div {
                        div { class: "home-card-title", "对话" }
                        div { class: "home-card-subtitle", "和 mina 说说话" }
                    }
                    div { class: "home-card-arrow", "›" }
                }

                button {
                    class: "content-width maintenance-link",
                    onclick: move |_| platform::event("maintenance_open"),
                    "更新与诊断"
                }
            }
        }
        if chat_entered() {
            ChatPage {
                visible: page() == Page::Chat,
                snapshot: chat_snapshot,
                on_open_settings: move |_| page.set(Page::Settings),
                on_back_home: move |_| page.set(Page::Home),
            }
        }
        if page() == Page::Settings {
            SettingsPage {
                snapshot: chat_snapshot,
                on_close: move |_| page.set(Page::Chat),
                on_saved: move |_| page.set(Page::Chat),
                on_saving_change: move |saving| settings_saving.set(saving),
            }
        }
    }
}
