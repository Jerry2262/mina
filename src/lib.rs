//! mina crate 根模块。
//! - `core`、`storage`：纯 Rust，PC 可直接运行 `cargo test`。
//! - `platform`：平台相关实现收口目录（安卓 JNI、存储路径等）。
//! - `ui`：Dioxus 界面层（仅在安卓目标编译，PC 单测无需 GUI 依赖）。

pub mod core;
pub mod platform;
pub mod storage;

#[cfg(target_os = "android")]
pub mod ui;

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn main() {
    // dioxus-desktop 安卓入口通过 dlsym("main") 调用这里（符号名必须为 main）。
    dioxus::launch(ui::app);
}
