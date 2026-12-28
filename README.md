# mina

个人自用的安卓聚合 App（Rust 技术栈）。第一版（`v0.1.0`）以标准 2048 验证从需求、设计、AI 编码测试到 GitHub Release 发布的完整链路。

## 开发流程与文档

按软件工程阶段推进，每个阶段产物确认后进入下一阶段：

| 阶段 | 文档 | 状态 |
|---|---|---|
| 1. 需求规格 | [docs/01-requirements.md](docs/01-requirements.md) | 已整理，待确认 |
| 2. 技术选型 | `docs/02-tech-stack.md` | 待开始 |
| 3. 软件设计 | `docs/03-design.md` | 待开始 |
| 4. 计划与实现 | `docs/04-plan.md` + 源码 | 待开始 |

## 第一版目录结构

```text
mina/
├── .github/
│   └── workflows/              # GitHub Actions：日常检查 ci.yml、tag 发布 release.yml（选型后补齐）
├── .secrets/                   # 【gitignored】签名密钥与密码（signing/），绝不提交
├── .android-sdk/               # 【gitignored】工作区内 Android SDK / NDK r30 / build-tools / adb
├── .android-user/              # 【gitignored】SDK 管理器缓存与配置
├── android/                    # 安卓打包壳（标准 Gradle 工程，随选型补齐构建文件）
│   ├── local.properties        # 【gitignored】本机 SDK 绝对路径指向 .android-sdk
│   └── app/src/main/
│       ├── AndroidManifest.xml # 包名、竖屏、权限、Activity 声明（选型后写入）
│       └── res/                # 应用图标与字符串资源
├── docs/                       # 各阶段正式文档（01 需求、release 发版说明等）
├── scripts/                    # 辅助脚本（env.sh：一键设置本地 SDK/NDK 环境变量）
├── src/                        # Rust 主代码（cdylib 供安卓加载，rlib 供 PC 测试）
│   ├── core/                   # 2048 纯规则与状态机：无 UI/安卓依赖，PC 可直接单测
│   ├── storage/                # 本地存档读写：当前棋局 + 最高分（JSON）
│   ├── ui/                     # 界面层：首页功能列表、2048 游戏页
│   ├── platform/               # 平台层：安卓入口、存储路径、返回事件等系统接口
│   └── lib.rs                  # 模块组装与 App 入口（随实现创建）
├── Cargo.toml                  # Rust 包定义与依赖（选型后创建）
├── Cargo.lock                  # 依赖锁定文件（提交入库，保证 CI 与本地一致）
├── rust-toolchain.toml         # Rust 工具链与组件约定
├── .gitignore
└── README.md
```

### 分层原则

- `src/core`：只关心 2048 规则与状态，不知道屏幕、手势、文件路径的存在。
- `src/storage`：只负责把存档数据结构序列化到指定路径并安全读回。
- `src/platform`：负责把安卓系统提供的私有存储目录、生命周期事件、返回事件翻译给上层。
- `src/ui`：负责首页列表和游戏页展示、把触摸滑动转为方向指令。
- 后续新增功能模块时，在 `src/ui` 增加对应页面、`src/core` 或独立目录承载新逻辑，不侵入 2048 模块。

## 签名与发布约定

- 包名：`com.jerry.mina`；ABI：`arm64-v8a`；最低系统：Android 8.0（API 26）；锁定竖屏。
- 固定签名 keystore 保存在项目内 `.secrets/signing/`（已 gitignore，密码见同目录 `signing.properties`），详情见 [docs/release.md](docs/release.md)。
- 本地 Android SDK 安装在项目内 `.android-sdk/`（已 gitignore），构建前先执行 `source scripts/env.sh`。
- GitHub 公开仓库：`https://github.com/Jerry2262/mina`，APK 通过 GitHub Releases 发布。
