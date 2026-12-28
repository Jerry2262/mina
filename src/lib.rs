//! mina crate 根模块。
//! - `app`：产品宿主界面（首页、通用导航、系统返回），仅安卓目标编译。
//! - `platform`：平台桥接（数据目录、系统返回分发、安卓 JNI），不含产品与演示概念。
//! - `demo`：可整体移除的 2048 工程演示（规则、兼容存档、界面、样式、测试），由默认 feature `demo` 启用。

#[cfg(target_os = "android")]
pub mod app;
#[cfg(feature = "demo")]
pub mod demo;
pub mod platform;

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn main() {
    // dioxus-desktop 安卓入口通过 dlsym("main") 调用这里（符号名必须为 main）。
    dioxus::launch(app::app);
}
