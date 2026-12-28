//! 产品宿主界面：生活伴侣首页、通用导航与系统返回处理。
//! 演示入口只在启用 `demo` feature 时注册；关闭后这里仍独立渲染首页。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use dioxus::prelude::*;

use crate::platform;

const STYLE_CSS: &str = include_str!("style.css");

/// 当前是否处于二级页面（可返回首页）。系统返回回调在 Java 主线程读取。
static ON_SUBPAGE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    #[cfg(feature = "demo")]
    Demo,
}

pub fn app() -> Element {
    let mut page = use_signal(|| Page::Home);
    #[cfg(feature = "demo")]
    let mut demo_entered = use_signal(|| false);

    // 系统返回键在 Java 主线程触发，UI 状态只在 Dioxus 任务线程修改：
    // 用 channel 传一个「返回首页」消息，通过 Option::take 把接收端移入异步任务（只移动一次）。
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
                page.set(Page::Home);
            }
        }
    });

    use_effect(move || {
        ON_SUBPAGE.store(page() != Page::Home, Ordering::SeqCst);
    });

    // 演示入口与演示页只在启用 `demo` feature 时注册；首次进入才挂载演示页，返回首页只隐藏。
    #[cfg(feature = "demo")]
    let demo_entry = {
        let title = crate::demo::HOME_TITLE;
        let subtitle = crate::demo::HOME_SUBTITLE;
        rsx! {
            div {
                class: "content-width home-card",
                onclick: move |_| {
                    crate::demo::opened();
                    demo_entered.set(true);
                    page.set(Page::Demo);
                },
                div {
                    div {
                        class: "home-card-title-row",
                        div { class: "home-card-title", "{title}" }
                        div { class: "home-card-badge", "演示" }
                    }
                    div { class: "home-card-subtitle", "{subtitle}" }
                }
                div { class: "home-card-arrow", "›" }
            }
        }
    };
    #[cfg(not(feature = "demo"))]
    let demo_entry = rsx! {};

    #[cfg(feature = "demo")]
    let demo_page = rsx! {
        if demo_entered() {
            crate::demo::DemoPage {
                visible: page() == Page::Demo,
                on_back: move |_| page.set(Page::Home),
            }
        }
    };
    #[cfg(not(feature = "demo"))]
    let demo_page = rsx! {};

    rsx! {
        style { "{STYLE_CSS}" }
        if page() == Page::Home {
            div {
                class: "app-root",
                h1 { class: "brand-title", "mina" }
                p { class: "brand-subtitle", "个人生活伴侣" }

                {demo_entry}

                button {
                    class: "content-width maintenance-link",
                    onclick: move |_| platform::event("maintenance_open"),
                    "更新与诊断"
                }
            }
        }
        {demo_page}
    }
}
