//! Dioxus UI 层：首页功能列表 + 2048 游戏页。
//! 样式集中在同目录 style.css 中，保持结构清晰易改。

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::prelude::*;

use crate::core::{Direction, GameState, Rng};
use crate::platform;
use crate::storage;

const STYLE_CSS: &str = include_str!("style.css");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Game2048,
}

fn seed_from_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E3779B97F4A7C15)
        ^ ((std::process::id() as u64) << 16)
}

fn classify_swipe(dx: f64, dy: f64, threshold: f64) -> Option<Direction> {
    if dx.abs() < threshold && dy.abs() < threshold {
        return None;
    }
    if dx.abs() > dy.abs() {
        if dx > 0.0 {
            Some(Direction::Right)
        } else {
            Some(Direction::Left)
        }
    } else if dy > 0.0 {
        Some(Direction::Down)
    } else {
        Some(Direction::Up)
    }
}

fn do_move(mut game: Signal<GameState>, rng: &Rc<RefCell<Rng>>, dir: Direction) {
    let mut next = game.peek().clone();
    if next.apply_move(dir, &mut *rng.borrow_mut()) {
        platform::save_game(&next);
        game.set(next);
    }
}

fn restart_game(mut game: Signal<GameState>, rng: &Rc<RefCell<Rng>>) {
    let best = game.peek().best_score;
    let fresh = GameState::new(best, &mut *rng.borrow_mut());
    platform::save_game(&fresh);
    game.set(fresh);
}

pub fn app() -> Element {
    let rng = use_hook(|| Rc::new(RefCell::new(Rng::new(seed_from_time()))));
    let game = use_signal(|| {
        let mut r = rng.borrow_mut();
        storage::load_or_new(&platform::data_dir(), &mut r)
    });
    let mut page = use_signal(|| Page::Home);
    let mut touch_start = use_signal(|| None::<(f64, f64)>);

    // 系统返回键在 Java 主线程触发，UI 状态只在 Dioxus 任务线程修改：
    // 用 channel 传一个「返回首页」消息，通过 Option::take 把接收端移入异步任务（只移动一次）。
    let back_rx_holder = use_hook(|| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        platform::set_back_handler(move || {
            if platform::is_on_game_page() {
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
                platform::set_on_game_page(false);
            }
        }
    });

    use_effect(move || {
        platform::set_on_game_page(page() == Page::Game2048);
    });

    match page() {
        Page::Home => rsx! {
            style { "{STYLE_CSS}" }
            div {
                class: "app-root",
                h1 { class: "brand-title", "mina" }
                p { class: "brand-subtitle", "你的生活小空间" }

                div {
                    class: "content-width home-card",
                    onclick: move |_| {
                        platform::game_opened();
                        page.set(Page::Game2048);
                    },
                    div {
                        div { class: "home-card-title", "2048" }
                        div { class: "home-card-subtitle", "经典数字合成 · 滑动方块" }
                    }
                    div { class: "home-card-arrow", "›" }
                }
                button {
                    class: "content-width maintenance-link",
                    onclick: move |_| platform::open_maintenance(),
                    "更新与诊断"
                }
            }
        },
        Page::Game2048 => {
            let g = game();
            let rows = g
                .board
                .chunks_exact(4)
                .map(|row| row.iter().map(u32::to_string).collect::<Vec<_>>().join(" "))
                .collect::<Vec<_>>()
                .join("；");
            rsx! {
                style { "{STYLE_CSS}" }
                div {
                    class: "app-root",

                    div {
                        class: "content-width top-bar",
                        button {
                            class: "btn btn-muted",
                            onclick: move |_| page.set(Page::Home),
                            "‹ 返回"
                        }
                        div {
                            class: "score-row",
                            ScoreBox { label: "分数", value: g.score }
                            ScoreBox { label: "最高分", value: g.best_score }
                        }
                    }

                    div {
                        class: "content-width title-row",
                        h2 { class: "game-title", "2048" }
                        button {
                            class: "btn btn-primary",
                            onclick: {
                                let rng = rng.clone();
                                move |_| restart_game(game, &rng)
                            },
                            "重新开始"
                        }
                    }

                    if g.game_over {
                        div {
                            class: "content-width game-over-banner",
                            "游戏结束！本局得分 {g.score}，点击「重新开始」再来一局"
                        }
                    }

                    div {
                        class: "content-width board",
                        role: "img",
                        aria_label: "棋盘（0 为空）：{rows}",
                        onpointerdown: move |e| {
                            let p = e.client_coordinates();
                            touch_start.set(Some((p.x, p.y)));
                        },
                        onpointerup: {
                            let rng = rng.clone();
                            move |e| {
                                let start = *touch_start.peek();
                                touch_start.set(None);
                                if let Some((sx, sy)) = start {
                                    let p = e.client_coordinates();
                                    if let Some(dir) = classify_swipe(p.x - sx, p.y - sy, 30.0) {
                                        do_move(game, &rng, dir);
                                    }
                                }
                            }
                        },
                        onpointercancel: move |_| {
                            touch_start.set(None);
                        },
                        for (i, val) in g.board.iter().enumerate() {
                            div {
                                key: "{i}",
                                class: tile_class(*val),
                                if *val != 0 {
                                    "{val}"
                                }
                            }
                        }
                    }

                    p { class: "hint-text", "在棋盘上上下左右滑动来合成数字" }
                }
            }
        }
    }
}

#[component]
fn ScoreBox(label: &'static str, value: u64) -> Element {
    rsx! {
        div {
            class: "score-box",
            role: "group",
            aria_label: "{label}：{value}",
            div { class: "score-label", "{label}" }
            div { class: "score-value", "{value}" }
        }
    }
}

fn tile_class(v: u32) -> String {
    let color_cls = match v {
        0 => "tile-empty",
        2 => "tile-2",
        4 => "tile-4",
        8 => "tile-8",
        16 => "tile-16",
        32 => "tile-32",
        64 => "tile-64",
        128 => "tile-128",
        256 => "tile-256",
        512 => "tile-512",
        1024 => "tile-1024",
        _ => "tile-super",
    };
    let font_cls = if v >= 1000 {
        " tile-tiny-font"
    } else if v >= 100 {
        " tile-small-font"
    } else {
        ""
    };
    format!("tile {color_cls}{font_cls}")
}
