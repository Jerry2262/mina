//! 平台接口层：所有平台差异收口在这里。
//! 提供存档目录、游戏落盘入口、Android 返回手势回调注册。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::core::GameState;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static ON_GAME_PAGE: AtomicBool = AtomicBool::new(false);
type BackHandler = Box<dyn Fn() -> bool + Send + Sync>;
static BACK_HANDLER: OnceLock<Mutex<BackHandler>> = OnceLock::new();

/// UI 同步当前是否处于游戏页（供跨线程的返回键回调读取）。
pub fn set_on_game_page(on_game: bool) {
    ON_GAME_PAGE.store(on_game, Ordering::SeqCst);
}

pub fn is_on_game_page() -> bool {
    ON_GAME_PAGE.load(Ordering::SeqCst)
}

/// 设置应用私有数据目录（安卓由 MainActivity 在启动 Rust UI 前传入 filesDir）。
pub fn set_data_dir(path: PathBuf) {
    let _ = DATA_DIR.set(path);
}

/// 获取存档所在目录。
pub fn data_dir() -> PathBuf {
    if let Some(dir) = DATA_DIR.get() {
        return dir.clone();
    }
    #[cfg(target_os = "android")]
    {
        PathBuf::from("/data/data/com.jerry.mina/files")
    }
    #[cfg(not(target_os = "android"))]
    {
        std::env::var("MINA_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".mina-data"))
    }
}

/// 保存棋局到本地存档（失败时输出到日志，绝不 panic 导致闪退）。
pub fn save_game(state: &GameState) {
    let dir = data_dir();
    if let Err(e) = crate::storage::save(&dir, state) {
        eprintln!("mina: failed to save game: {e}");
        #[cfg(target_os = "android")]
        android::event("save_failed");
    }
}

/// 注册系统返回手势处理器：返回 true 表示界面已消费（例如退回首页），false 表示应退出 App。
pub fn set_back_handler<F>(handler: F)
where
    F: Fn() -> bool + Send + Sync + 'static,
{
    let _ = BACK_HANDLER.set(Mutex::new(Box::new(handler)));
}

/// 触发返回处理，返回 true 表示已消费。
pub fn handle_back() -> bool {
    match BACK_HANDLER.get() {
        Some(cell) => match cell.lock() {
            Ok(f) => f(),
            Err(poisoned) => poisoned.into_inner()(),
        },
        None => false,
    }
}

#[cfg(target_os = "android")]
mod android;

#[cfg(target_os = "android")]
pub fn open_maintenance() {
    android::event("maintenance_open");
}

#[cfg(target_os = "android")]
pub fn game_opened() {
    android::event("game_open");
}
