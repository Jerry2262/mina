//! 2048 工程演示：规则、兼容存档、界面、样式与测试全部封装在此。
//! 由 Cargo feature `demo`（默认开启）整体启用；关闭后宿主与平台仍可独立构建运行。

pub mod core;
pub mod storage;

#[cfg(target_os = "android")]
mod ui;

#[cfg(target_os = "android")]
pub(crate) use ui::DemoPage;

use crate::platform;

/// 首页演示入口的标题与说明；宿主只负责注册入口与导航。
pub const HOME_TITLE: &str = "2048";
pub const HOME_SUBTITLE: &str = "经典数字合成";

/// 用户进入演示时上报（诊断白名单事件由宿主维护）。
pub fn opened() {
    platform::event("demo_open");
}

/// 将棋局写入兼容存档；失败只记本机事件，不影响界面。
pub fn save_game(state: &core::GameState) {
    if let Err(error) = storage::save(&platform::data_dir(), state) {
        eprintln!("mina: failed to save demo: {error}");
        platform::event("demo_save_failed");
    }
}
