//! 平台桥接层：数据目录、系统返回分发与宿主事件上报。
//! 只处理系统机制，不包含应用页面或对话概念。

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static NO_BACKUP_DIR: OnceLock<PathBuf> = OnceLock::new();
type BackHandler = Box<dyn Fn() -> bool + Send + Sync>;
static BACK_HANDLER: OnceLock<Mutex<BackHandler>> = OnceLock::new();

/// 设置应用私有数据目录（安卓由 MainActivity 在启动 Rust UI 前传入 filesDir）。
pub fn set_data_dir(path: PathBuf) {
    let _ = DATA_DIR.set(path);
}

/// 获取应用私有数据目录。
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

/// 设置不参与系统备份的应用私有目录（安卓由 MainActivity 传入 noBackupFilesDir）。
pub fn set_no_backup_dir(path: PathBuf) {
    let _ = NO_BACKUP_DIR.set(path);
}

/// 获取不参与系统备份的应用私有目录。
pub fn no_backup_dir() -> PathBuf {
    if let Some(dir) = NO_BACKUP_DIR.get() {
        return dir.clone();
    }
    #[cfg(target_os = "android")]
    {
        PathBuf::from("/data/data/com.jerry.mina/no_backup")
    }
    #[cfg(not(target_os = "android"))]
    {
        std::env::var("MINA_NO_BACKUP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".mina-no-backup"))
    }
}

/// 注册系统返回处理器：返回 true 表示界面已消费，false 表示交给 Android 处理。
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

/// 上报宿主事件：安卓侧转交 MainActivity 记入本机诊断，白名单由宿主维护。
pub fn event(name: &'static str) {
    #[cfg(target_os = "android")]
    android::event(name);
    #[cfg(not(target_os = "android"))]
    let _ = name;
}

#[cfg(target_os = "android")]
mod android;
