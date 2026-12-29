//! mina crate 根模块。
//! - `app`：产品宿主界面（对话主界面、更多菜单、设置导航与系统返回），仅安卓目标编译。
//! - `chat`：单对话规则、存储、控制器，以及仅安卓编译的界面与 JNI 适配。
//! - `platform`：平台桥接（数据目录、系统返回分发、安卓 JNI），不含产品与演示概念。

#[cfg(target_os = "android")]
pub mod app;
pub mod chat;
pub mod platform;

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn main() {
    // dioxus-desktop 安卓入口通过 dlsym("main") 调用这里（符号名必须为 main）。
    dioxus::launch(app::app);
}
