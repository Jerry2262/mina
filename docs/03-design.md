# mina v1 软件设计（软件工程视图）

- 日期：2026-12-28
- 状态：已落地实现并与代码保持一致（用户在选型后直接要求快速实现一版 demo）
- 范围：游戏、存档和 `0.1.1` 增加的更新与诊断。开发流程见 [AGENTS.md](../AGENTS.md)。

## 1. 目标与设计原则

- **核心与界面分离**：2048 规则、计分、结束判定、存档容错全部是纯 Rust，PC 直接 `cargo test`。
- **状态唯一真源在 Rust**：UI（Dioxus `rsx!`）只读取 Rust 的 `GameState` 快照并发出方向/重开/导航意图；不在 DOM 或局部 JS 状态里保存业务状态。
- **平台特化收口**：所有 `#[cfg(target_os = "android")]`、JNI 接口集中在 `src/platform/` 与 `lib.rs` 的入口导出；UI 只调用 `platform::save_game` 等简单函数。
- **奥卡姆剃刀**：v1 不引入路由库（一个页面枚举搞定两页切换）、不引第三方打包工具（纯 `cargo` + 自持 Gradle）、不自写脚本封装简单命令。

## 2. 架构与模块分层视图

```text
┌─────────────────────────────────────────────────────────────┐
│ 安卓系统层：com.jerry.mina.MainActivity（Kotlin，android/）   │
│  - nativeInit(filesDir, noBackupFilesDir)                   │
│  - OnBackPressedCallback -> nativeOnBack()                   │
└──────────────┬──────────────────────────────▲───────────────┘
               │ JNI                          │ JNI 返回值 / 回调
┌──────────────▼──────────────────────────────┴───────────────┐
│ src/platform/                                               │
│  - data_dir() / set_data_dir()                              │
│  - save_game(state)                                         │
│  - set_back_handler(f) / handle_back()                      │
│  - android.rs：JNI nativeInit / nativeOnBack 导出           │
└───────┬───────────────────────────────────────────▲─────────┘
        │ 调用                                      │ 回调/状态通知
┌───────▼──────────────────────────────┐  ┌─────────┴─────────┐
│ src/storage/（存档序列化与原子落盘）   │  │ src/ui/（Dioxus） │
│  - save(dir, &GameState)             │◄─┤  - app()          │
│  - load_or_new(dir, &mut Rng)        │  │  - 首页/2048页    │
└───────▲──────────────────────────────┘  └─────────┬─────────┘
        │ 读写 GameState                            │ 调用
┌───────┴──────────────────────────────────────────▼─────────┐
│ src/core/（纯规则：GameState / Direction / slide_line / Rng）│
│  零 UI、零平台、零文件 IO 依赖                              │
└─────────────────────────────────────────────────────────────┘
```

### 各模块职责与边界

| 模块 | 职责 | 允许依赖 | 禁止出现 |
|---|---|---|---|
| `src/core` | 4×4 棋盘表示、滑动合并规则、计分与最高分、游戏结束判定、SplitMix64 随机数 | 标准库、`serde` | `slint`/`dioxus`、文件 IO、安卓 JNI |
| `src/storage` | JSON 结构转换、原子写盘（`.tmp` + `rename`）、损坏容错恢复 | `std::fs`、`serde`/`serde_json`、`core` | UI 状态、系统路径硬编码 |
| `src/platform` | 存档目录管理、落盘入口封装、返回事件回调注册、安卓 JNI 导出 | `std`、`jni`（安卓下）、`storage`/`core` | 具体页面渲染代码 |
| `src/ui` | 首页列表页与游戏页渲染、触摸滑动识别为方向、按钮点击与返回绑定 | `dioxus`、`core`、`storage`、`platform` | 直接写合并算法、直接拼 JNI 类名 |

## 3. 领域模型与状态机视图

### 3.1 核心数据模型（`src/core`）

```rust
pub struct GameState {
    pub board: [u32; 16], // 行优先 0..15，0 表示空格，非零必为 2 的幂
    pub score: u64,       // 当前局得分（合并产生的新块数值累加）
    pub best_score: u64,  // 历史最高分（单调不减）
    pub game_over: bool,  // 由 is_board_over 计算得出
}
```

### 3.2 状态转移

```text
        新开局 GameState::new(best_score, rng)
        生成 2 个初始块（每个 90% 为 2，10% 为 4），score=0
                         │
                         ▼
            ┌───────────────────────┐
   无效移动 │      Playing          │  有效移动（棋盘变化）
  (返回 false)│ board 不变、不生成   │◄─────────────┐
     ┌──────►│ 新块、不加分、不写盘   │              │
     └───────┤                       ├──────────────┤
             └───────────┬───────────┘              │
                         │ 移动/合并后满盘且         │ 重开
                         │ 四邻均不相等             │ (score=0，生成2块，
                         ▼                         │  best_score 保留)
             ┌───────────────────────┐             │
   任何滑动  │      GameOver         │─────────────┘
  (忽略返回   │ 展示结束提示与重开入口 │  或者点击界面「重新开始」
  false)     └───────────────────────┘  （任意时刻均可重开）
```

- 单行合并语义 `slide_line`：先剔除 0 压缩，再从左往右两两检查；若当前与下一个相等则合成一个两倍值方块并累加得分、跳过两个，否则原样保留一个。**同一次移动中一个原方块最多参与一次合并**（例如 `[2,2,2,2]→[4,4]`、`[2,4,2,2]→[2,4,4]`）。
- 无效移动立即返回 `false`，不执行 `spawn_tile`、不改 `score`、不写存档（对应 FR-5）。

### 3.3 持久化模型与容错策略

存档文件：`<filesDir>/mina_save_v1.json`

JSON 结构（`SaveFile`）：

```json
{
  "version": 1,
  "board": [2, 0, 4, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
  "score": 4,
  "best_score": 24
}
```

- **写入原子性**：先写同目录 `mina_save_v1.json.tmp`，写完后 `fs::rename` 覆盖正式文件；进程中途被杀不会留下半截正式存档。
- **写入时机**：每次有效移动后、每次重新开始后（重启 App 时已落盘即最新，天然覆盖「退到后台时保存」的要求）。
- **恢复优先级**：
  1. JSON 完整解析成功且 `board.len() == 16` 且每个值合法（0 或 ≥2 的 2 的幂）→ 恢复棋盘与分数，`best_score` 取 `max(best_score, score)`，`game_over` 重算保证状态一致（若存档本身是死局，忠实展示死局）。
  2. JSON 合法但棋盘值非法或长度不对 → 保留可读的 `best_score`，重新开新局并立刻覆盖干净存档。
  3. JSON 语法损坏 → 尝试从部分 JSON 值中抢救 `best_score`（失败则为 0），重新开新局并立刻覆盖干净存档。

## 4. 导航与手势交互视图

- **导航状态**：`enum Page { Home, Game2048 }` 存于 `use_signal`。`Home` 展示「2048」和「更新与诊断」；后者通过 JNI 在 Android 主线程打开非导出的 `MaintenanceActivity`，接收令牌不经过 WebView。`Game2048` 展示棋盘和分数，并用无障碍标签提供棋盘行列信息。
- **存活期内返回首页再进入**：`GameState` 信号在 `app()` 顶层持有，切回 `Home` 不会销毁 `GameState`，所以再次进入棋盘保持不变（对应 FR-2）。
- **触摸滑动**：棋盘容器 CSS 设置 `touch-action: none; user-select: none;`，避免 WebView 把纵向滑动劫持成页面滚动或下拉刷新。通过 `onpointerdown` 记录坐标、`onpointerup` 计算 `(dx, dy)`，位移阈值 `30px`；`abs(dx) > abs(dy)` 取左右，否则取上下。`onpointercancel` 清理起点状态防止误触。
- **返回键/手势**：
  - 界面内「‹ 返回」按钮：直接 `page.set(Page::Home)`。
  - 安卓系统返回手势：`MainActivity` 的 `OnBackPressedCallback` 调 `nativeOnBack()`。游戏页通过通道通知 Dioxus 线程回首页；首页调用 `moveTaskToBack(true)` 回到桌面，避免主动销毁 Wry 事件循环。设备测试要求紧接着重新打开时仍能看到首页。

## 5. 安卓进程启动时序（消除初始化竞态）

```text
Android 创建 MainActivity 实例（JVM 先初始化父类 WryActivity）
  └─ WryActivity.<clinit> 执行 System.loadLibrary("main") -> 加载 libmain.so
MainActivity.onCreate(savedInstanceState)
  1. 安装本地诊断处理器，nativeInit(filesDir, noBackupFilesDir) 注册目录、Activity 弱引用和 Rust panic 标记
  2. super.onCreate(...)（WryActivity.onCreate -> create(this) JNI）
       └─ tao 启动 Rust 工作线程 -> 线程内查找并调用 dlsym("main")
            └─ src/lib.rs: #[no_mangle] pub extern "C" fn main()
                 └─ dioxus::launch(ui::app)
                      └─ app() 首次读取 platform::data_dir()（此时必已设置）-> load_or_new 恢复棋局
  3. 检查并提示上次可识别的异常退出，注册 OnBackPressedCallback
```

步骤 `1` 放在 `super.onCreate` **之前**，因为父类会启动 Rust 线程。Dioxus 通过 `ws://127.0.0.1` 将更新送入 WebView；清单必须声明 `INTERNET`，网络安全策略只允许 `127.0.0.1` 明文通信。曾在模拟器上复现过缺权限导致 panic 和已获权限但回环受阻导致白屏，故同时检查权限与实际渲染。

## 6. 构建、签名与发布视图

### 6.1 本地与 CI 共用的一套构建入口

`android/app/build.gradle.kts` 注册 `buildRust` 任务并挂到 `preBuild`：

1. 从 `local.properties`（本机，gitignored）或环境变量 `ANDROID_HOME`（CI）找到 SDK。
2. 使用 `ANDROID_NDK_HOME` 或 SDK 下指定的 NDK 30.0.16248370，定位 `aarch64-linux-android26-clang` 等工具。
3. 设置环境变量（链接器 `CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER`、`CC`、`AR`、`CLANG_PATH`、`ANDROID_NDK_*`、`WRY_ANDROID_*` 等）执行 `cargo build --release --lib --target aarch64-linux-android`。
4. 将产物 `target/aarch64-linux-android/release/libmain.so` 复制到 `android/app/build/rust-jnilibs/arm64-v8a/libmain.so`。
5. AGP 把 `src/main/kotlin`（含我们的 `MainActivity.kt` 和 wry 自动生成的 Kotlin）与 `jniLibs` 编译合并为 APK。
6. 若根目录存在 `keystore.properties`（本机或 CI 生成，已 gitignore），release 自动使用该固定密钥签名。

因此构建只需一句：`cd android && ./gradlew assembleDebug`（或 `assembleRelease`）。**不需要 `dx`，不需要 `cargo-ndk`，不需要 `cargo-apk2`。**

### 6.2 GitHub Actions 工作流

- **初始门禁（`ci.yml`）**：push / PR 触发，只卡**编译通过**：
  1. `cargo check --locked`（PC 纯 Rust 核心与存档编译）
  2. `cd android && ./gradlew assembleDebug`（安卓 Rust 交叉编译 + Kotlin 编译 + APK 打包）
- **发布流（`release.yml`）**：推送 `v<version>` tag 触发：
   1. Gradle 和 CI 共用 `scripts/release-metadata.py`，从 `Cargo.toml` 计算 `versionCode`。检查 tag 和已发布版本顺序。
  2. 从 GitHub Secrets 解码 keystore 到 `$RUNNER_TEMP` 并生成 `android/keystore.properties`（权限 600）。
   3. 运行 Rust 和 JVM 测试，构建一次签名 `assembleRelease`，清理签名输入。
   4. 冻结 APK 和两份元数据，执行强制静态校验（模拟器验收在打 tag 前于本地复用 AVD 执行）。
   5. 复核 SHA-256 后一次发布 `mina-<version>.apk`、`SHA256SUMS` 和 `update.json`，不覆写旧版本。

## 7. 测试策略（与当前执行口径一致）

- **本地单元测试与集成测试（AI 每次交付前跑）**：`cargo test` 跑 `core` 规则测试与 `storage` 存档/模拟杀进程重进测试。
- **CI 门禁**：仅编译门禁（按用户指示，后续需要时再加测试门禁）。
- **本地打包产物冒烟校验**：`llvm-readelf --dyn-syms` 检查 `main`、`start_app`、`Java_dev_dioxus_main_WryActivity_create` 导出；`apksigner` 验签与指纹比对；`aapt dump badging` / `permissions` 核对包名、版本、竖屏、ABI、minSdk 与权限清单。
- **设备验收**：`scripts/smoke.py` 使用持久 UIAutomator 连接在本地复用的 `mina_api34` 上操作已签名 APK，以可见控件、棋盘状态、进程和日志为准；不在 CI 里反复下载模拟器镜像。具体命令见 [README](../README.md)。模拟器不能覆盖厂商安装授权和真机手势体验。

## 8. 维护页

`Updates` 在后台检查 GitHub 的稳定版，`UpdatePolicy` 验证来源、版本、完整性和签名，`FileProvider` 只授权安装器读取单个缓存文件。详见 [发版与升级](release.md)。

`Diagnostics` 在本地保留最近的白名单事件，`Reports` 只上传用户预览过并明确确认的快照。崩溃发生时不访问网络。接收端鉴权、部署与验证见 [服务说明](../server/README.md)。
