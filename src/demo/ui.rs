//! 2048 演示界面：只渲染演示状态并发出移动/重开/返回意图，规则在 `demo::core`。

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::prelude::*;

use super::core::{Direction, GameState, Rng};
use super::{save_game, storage};
use crate::platform;

const STYLE_CSS: &str = include_str!("style.css");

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
        save_game(&next);
        game.set(next);
    }
}

fn restart_game(mut game: Signal<GameState>, rng: &Rc<RefCell<Rng>>) {
    let best = game.peek().best_score;
    let fresh = GameState::new(best, &mut *rng.borrow_mut());
    save_game(&fresh);
    game.set(fresh);
}

/// 演示页组件。宿主在首次进入演示时挂载，返回首页后以 `visible = false` 保留挂载，从而保留状态。
#[component]
pub(crate) fn DemoPage(visible: bool, on_back: EventHandler<()>) -> Element {
    let rng = use_hook(|| Rc::new(RefCell::new(Rng::new(seed_from_time()))));
    let game = use_signal(|| {
        let mut r = rng.borrow_mut();
        storage::load_or_new(&platform::data_dir(), &mut r)
    });
    let mut touch_start = use_signal(|| None::<(f64, f64)>);

    let g = game();
    let rows = g
        .board
        .chunks_exact(4)
        .map(|row| row.iter().map(u32::to_string).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("；");
    let root_class = if visible {
        "demo-root"
    } else {
        "demo-root demo-hidden"
    };
    let aria_hidden = if visible { "false" } else { "true" };

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "{root_class}",
            aria_hidden: "{aria_hidden}",

            div {
                class: "demo-content-width top-bar",
                button {
                    class: "btn btn-muted",
                    onclick: move |_| on_back.call(()),
                    "‹ 返回"
                }
                div {
                    class: "score-row",
                    ScoreBox { label: "分数", value: g.score }
                    ScoreBox { label: "最高分", value: g.best_score }
                }
            }

            div {
                class: "demo-content-width title-row",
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
                    class: "demo-content-width game-over-banner",
                    "游戏结束！本局得分 {g.score}，点击「重新开始」再来一局"
                }
            }

            div {
                class: "demo-content-width board",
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
