# mina

个人自用的 Android 应用。首页提供 2048 和「更新与诊断」。游戏、存档和诊断记录都能离线使用；只有用户主动检查更新、下载或确认发送报告时才需要访问外部服务。

**AI 接手请先读 [AGENTS.md](AGENTS.md)**。首版范围见 [需求](docs/01-requirements.md)，工程细节见 [技术选型](docs/02-tech-stack.md) 和 [软件设计](docs/03-design.md)。[签名、更新与发版](docs/release.md) · [诊断接收端](server/README.md)

## 从哪里开始

- `src/core`：纯 Rust 规则和测试；`src/storage`：JSON 存档；`src/ui`：Dioxus 界面和 CSS；`src/platform`：Android JNI 桥。
- `android/app`：自持 Gradle 工程、主 Activity、更新与诊断页。`buildRust` 直接用 Cargo 交叉编译 `libmain.so`，wry 在构建时生成辅助 Kotlin。`dev/dioxus/main/` 仅手写 `BuildConfigTypeAlias.kt`。
- `scripts`：环境、检查、模拟器、设备测试、发布元数据；`server`：只写诊断接收端及 HTTP 集成测试；`.github`：编译门禁和签名发布（只跑可缓存步骤，不启模拟器）。

## 本地验证

在仓库根目录执行。主机需要 Bash、Git、JDK 17、Rust stable（`aarch64-linux-android` 目标）、Python 3.11+ 和 uv。`source scripts/env.sh` 指向本地 `.android-sdk/`、`.android-avd/`、`.android-user/`、`.cargo-home/`、`.gradle-home/` 和 `.tools/uv-cache/`。已有这些工具时直接复用。Android 需要 SDK platform 35、build-tools 35.0.0、NDK 30.0.16248370；设备测试还需 platform-tools、emulator、Android 14 Google APIs x86_64 镜像（带 arm64 转译）和可用 KVM。正式签名见 [发版说明](docs/release.md)。

```bash
# 秒级反馈，日常改纯逻辑先跑这个
bash scripts/check.sh fast

# 只在改到 Android 或需要产物时选用下列入口之一
bash scripts/check.sh apk       # JVM 测试、签名打包、版本/签名/权限/ABI/JNI 校验、冻结
bash scripts/check.sh device    # 包含 apk 步骤，复用或启动模拟器，再跑用户路径
```

本地模拟器默认 `mina_api34` / `emulator-5554`。脚本拒绝其他 AVD 和物理设备。测试会在专用 AVD 内覆盖安装、移动棋盘、强停并重开应用。调试签名与正式签名不同，请分开用设备，安装失败时不要自动卸载。Linux 沙箱无法访问 KVM 时，先在有权限的宿主环境运行 `source scripts/env.sh && bash scripts/emulator.sh start`，然后回到工作区跑设备测试。

### 特性 A 跑设备测试时，继续开发 B

等到输出 **已冻结**，再修改同一目录的源码。此时设备测试已使用 `.emulator-artifacts/candidate-*/dist/` 下的独立副本，下一轮打包可以写 Gradle 输出目录。构建锁和设备锁分开；同一模拟器排队，多台设备用不同的 `MINA_AVD` 和 `ANDROID_SERIAL`。如果编译期间输入发生变化，脚本会拒绝这次结果。

重跑设备测试直接指定已冻结的 APK，无需重新编译。将下面的路径替换为实际输出；`--reports` 额外启动临时本机接收端、配置测试令牌并比对预览与回执，要求测试 AVD 没有预先配置接收端。普通冒烟可去掉该参数。

```bash
source scripts/env.sh
bash scripts/emulator.sh start
uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python scripts/smoke.py <已冻结的APK> --reports
```

验收检查真实首页、滑动、杀进程后 16 个格子与两项分数、系统返回与重新打开、维护入口和本次进程崩溃记录。失败时查看 `.emulator-artifacts/smoke-*/` 下的摘要、进程日志和可用的界面证据。证据仅供本地排障，不进仓库。模拟器运行手机同一份 ARM64 包，涉及厂商安装设置和手势体验时还应在自己的手机上确认。

## 交付

日常 GitHub push/PR 只检查 `cargo check --locked` 和 `assembleDebug`。GitHub Actions 不下载模拟器镜像；模拟器验收统一在本地复用 `mina_api34` 执行（`bash scripts/check.sh device`）。打 tag 发版前先在本地通过设备验收，推送匹配版本的标签后触发：**构建一次 → 静态校验原包 → 复核摘要 → 发布**。首个带更新入口的版本手动安装一次，以后在「更新与诊断」里检查更新，安装由 Android 确认。诊断接收端单独配置，未配置时仍能在本机预览。
