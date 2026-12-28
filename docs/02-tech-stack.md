# mina 技术选型报告（定稿）

- 日期：2026-12-28
- 状态：**已定稿**（用户在明确产品长期方向后授权 AI 根据需求拍板 Rust 技术栈路线）
- 约束来源：`docs/01-requirements.md` 及对话中的长期产品演进定位

## 1. 长期产品定位与选型权重

mina 的长期定位不是一堆孤立小工具，而是**个人定制的生活伴侣型 Agent（个人版 Muse）**：

- 专注生活、伴侣、健身、饮食、习惯、推荐与日常规划，**不碰严肃工作**（严肃工作由用户已有的 DSH Mobile 承担）。
- 核心交互是**对话流 + Markdown 表格/计划卡片 + 图表 + 中文输入法输入**，外加本地记忆和提醒。
- 大脑使用**云端大模型 API**；**记忆、数据与工具执行尽量落在手机本地**（区别于 Muse 把工具放在云端服务器执行）。
- 要求：长期维护十年尺度少积累技术债；兼顾资源性能与 UI 开发简洁性；少平台特化、尽量复用；语言大方向为 **Rust**。

第一版（v1）先用「功能列表首页 + 标准 2048 + 本地存档」验证完整安卓构建发布链路与基础分层。

## 2. 最终选定方案（我的拍板）

| 层 | 选择 | 版本与配置 |
|---|---|---|
| UI 框架 | **Dioxus**（`mobile` 模式，底层为 `dioxus-desktop` + `wry` WebView） | `=0.7.10`，`default-features = false`，`features = ["mobile", "minimal"]` |
| 界面写法 | Rust 内 `rsx!` + HTML/CSS 样式 | `src/ui/style.css` 编译进应用；安装和诊断操作集中在原生维护页 |
| 安卓入口 / JNI | 自持 `MainActivity.kt`（继承 `wry` 的 `WryActivity`）+ `jni` crate | `jni = "0.21"`；包名 `com.jerry.mina` |
| 核心逻辑 | 纯 Rust（`src/core/`、`src/storage/`） | 零 `dioxus` / 零 `android` 依赖，PC 直接 `cargo test` |
| 本地存档 | `serde` + `serde_json`（原子写文件） | JSON 存于安卓私有 `filesDir`；后续 Agent 结构化数据可平滑引入 SQLite（`rusqlite`） |
| 打包工程 | **仓库自持的标准 `android/` Gradle 工程**（不使用 `dx` 生成 `target/` 工程，也不使用 `cargo-apk2`） | AGP `8.7.3`、Kotlin `2.0.20`、Gradle `8.10.2` wrapper |
| 交叉编译 | 由 Gradle 的 `buildRust` 任务直接调用标准 `cargo build --release --lib --target aarch64-linux-android` | 仅用 NDK 自带 clang/llvm-ar + `wry` 自带 `build.rs`，无需安装 `dx` 或 `cargo-ndk` |
| CI / 发布 | GitHub Actions：编译门禁、tag 签名发布 | 共用 Android 准备动作（只跑可缓存步骤）；设备验收在本地复用模拟器 |
| 许可证 | 项目代码 **MIT**（Dioxus 为 MIT OR Apache-2.0，零附加条件） | 仓库含 `LICENSE` |

## 3. Approaches：考虑过的三个候选与取舍

1. **Slint `1.19.1`（原生自绘 FemtoVG 渲染）**
   - 优势：无 WebView、内存与冷启动开销最小；内置返回键 `Key.Back` 和安全区 insets；有官方 AI 技能指南。
   - 未选原因：mina 的终局是以**聊天、Markdown 表格计划、推荐卡片、长按选择复制、大量中文文本输入**为核心的伴侣 Agent。在自绘组件库里长期自行补齐富文本/Markdown 表格渲染与跨段文本选择，会随着迭代持续积累 UI 技术债。
2. **Makepad `2.0`（git `dev` 分支）**
   - 优势：纯 Rust GPU 直绘，热重载，自研渲染管线上限高。
   - 未选原因：2.0 依赖 git `dev` 滚动分支（含打包工具 `cargo-makepad`），crates.io 主包停滞，社区规模最小，长期升级的技术债最高，不符合「少技术债」诉求。
3. **Dioxus `0.7.10`（WebView 模式，自持标准 Gradle 工程）——选中**
   - UI 开发简洁性与长期内容表达力最契合「生活伴侣 Agent」：Markdown 表格（食谱、训练周计划）、卡片、SVG 图表、流式文本、输入框都是 HTML/CSS 的主场；同一套 `rsx!` 后续也可扩展到 PC 桌面。
   - 我们对 Dioxus 的三项顾虑及其在工程上的根除方式：
     - **`dx` 生成模板黑盒与写死 `versionCode = 1`** → 不依赖 `dx`。源码已核实 `dioxus` 的 HTML 引导壳经 `include_str!` 内嵌在 `.so` 内，`wry` 的 Kotlin 文件由 `wry` 自己的 `build.rs` 根据环境变量生成。因此标准 `cargo build` + 自持 Gradle 即可完整构建签名 release APK。`versionCode`、签名、权限全部写在我们入库的 `build.gradle.kts` 与 `AndroidManifest.xml` 里，显式可控。
     - **WebView 重载丢状态的双运行时隐患** → 架构规定**状态唯一真源在 Rust + 本地存档，不在 DOM**。v1 每次有效移动即落盘，UI 每次从 `GameState` 快照渲染；后续 Agent 会话与记忆也全部放 Rust + 数据库，UI 只是投影。
     - **`0.x` 跨版本 breaking changes 与平台胶水扩散** → `Cargo.toml` 精确锁 `=0.7.10` 并提交 `Cargo.lock`；`core` 与 `storage` 零 Dioxus 依赖；`#[cfg(target_os = "android")]` 与 JNI 只出现在 `platform` 模块和 `lib.rs` 的启动导出函数中，后续升级 UI 框架只动 `src/ui/`。

## 4. 从源码核实的安卓 ABI 契约（维护者必读，不可随意改动）

当前锁定版本为 `dioxus-desktop 0.7.10`、`tao 0.34.8`、`wry 0.53.5`：

1. **JNI 类名硬编码为 `dev.dioxus.main.WryActivity`**：`dioxus-desktop/src/mobile.rs` 的 `start_app` 调用 `tao::android_binding!(dev_dioxus, main, WryActivity, ...)`。因此 `WRY_ANDROID_PACKAGE` 必须设为 `"dev.dioxus.main"`，wry 生成的 7 个 Kotlin 文件必须位于 `android/app/src/main/kotlin/dev/dioxus/main/`（该目录已 gitignore）。我们自己的 Activity 放在另一个包 `com.jerry.mina.MainActivity` 并继承 `WryActivity` 即可，互不冲突。
2. **原生库名默认 `main`**：`WryActivity` 伴生对象执行 `System.loadLibrary("{{library}}")`，由 `WRY_ANDROID_LIBRARY="main"` 替换，加载 `libmain.so`。所以 `Cargo.toml` 的 `[lib] name = "main"` 必须保持为 `main`。
3. **Rust 入口通过 `dlsym("main")` 查找**：`dioxus-desktop/src/mobile.rs` 的 `root()` 用 `libc::dlsym(libc::RTLD_DEFAULT, b"main\0")` 取 `main` 函数指针并以 `extern "C" fn()` 调用。因此我们在 `src/lib.rs` 显式写了 `#[no_mangle] pub extern "C" fn main()`，让 `cdylib` 导出 `main` 动态符号。构建后可用 `llvm-readelf --dyn-syms` 验证。
4. **`wry` Kotlin 依赖**：`WryActivity` 继承 `AppCompatActivity` 并用到 `androidx.webkit`，因此 `app/build.gradle.kts` 必须包含 `androidx.webkit:webkit`、`androidx.appcompat:appcompat`（外加 `activity` 提供 `OnBackPressedCallback`）依赖。
5. **系统手势返回 vs 按键返回**：`WryActivity` 自带的 `onKeyDown` 只在按键事件路径处理 `mWebView.goBack()`，全面屏手势返回走 `OnBackPressedDispatcher`。我们在 `MainActivity.kt` 注册 `OnBackPressedCallback`，转调 Rust 的 `nativeOnBack()`，由 Rust 决定「退回首页还是退出 App」。
6. **全面屏安全区与 `targetSdk`**：Android 15 对 `targetSdk >= 35` 强制 edge-to-edge，若未处理 insets 会导致页面被状态栏/手势条遮挡。v1 设 `targetSdk = 34`（`compileSdk = 35`、`minSdk = 26`）保持系统默认非沉浸安全布局；后续版本要沉浸式时再加显式 insets 适配。
7. **R8/混淆关闭**：v1 `isMinifyEnabled = false`，防止 R8 裁剪 JNI 入口类方法导致真机崩溃，同时减少构建时间。

## 5. 版本号与 `versionCode` 规则

- `versionName` 取自 `Cargo.toml` 的 `package.version`（首版 `0.1.0`），发版 tag 必须为 `v<versionName>`（`release.yml` 强校验，不一致则失败）。
- `versionCode` 由语义化版本计算：`major * 10000 + minor * 100 + patch`（`0.1.0` → `100`，`0.2.0` → `200`），保证正常递增发版严格单调递增，满足未来自更新比较要求。
