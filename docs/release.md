# 签名、密钥保管与发版说明

## 1. 固定签名密钥

所有 mina 版本的 release APK 都使用同一把 keystore 签名。Android 要求**包名相同且签名证书相同**才允许覆盖安装；未来 App 内自更新同样依赖这两点。

| 项 | 值 |
|---|---|
| Keystore 路径 | `<仓库根目录>/.secrets/signing/mina-release.keystore` |
| 密码与别名文件 | `<仓库根目录>/.secrets/signing/signing.properties`（权限 `600`） |
| 别名（alias） | `mina` |
| 算法 / 长度 | RSA 4096 |
| 有效期 | 2026-12-28 至 2056-12-20（30 年） |
| 证书 SHA-256 指纹（带冒号） | `9B:23:D5:80:D1:59:64:C5:A6:35:8D:80:54:AE:EB:04:D7:FB:C8:BA:48:16:9A:E8:1D:9E:58:92:01:E3:3A:39` |
| 证书 SHA-256 指纹（小写无冒号） | `9b23d580d15964c5a6358d8054aeeb04d7fbc8ba48169ae81d9e589201e33a39` |

### 防误提交保护

- 整个 `.secrets/` 目录与 `keystore.properties` 均已写入根目录 `.gitignore`。
- 同时 `.gitignore` 单独忽略 `*.keystore`、`signing.properties` 等做双重防护。
- 仓库的 `ci.yml` 初始门禁只编译 `assembleDebug`（使用 debug 签名），不读取正式密钥；只有打 tag 的 `release.yml` 才使用 Secrets 中的正式密钥。

### 备份（重要）

GitHub Actions Secrets **只能写入、不能读取回原值**。`.secrets/signing/` 里的 `mina-release.keystore` 和 `signing.properties` 是原始凭证：

- 密钥一旦丢失，后续版本将无法覆盖安装在你手机上，自更新也会失效，只能换包名或手动卸载重装。
- 建议把 `.secrets/signing/` 整个目录复制一份到 U 盘、网盘或密码管理器附件中妥善保存。

## 2. GitHub Actions Secrets

已写入公开仓库 `Jerry2262/mina` 的 Actions Secrets：

- `ANDROID_KEYSTORE_BASE64`：`mina-release.keystore` 的 base64 编码
- `ANDROID_KEYSTORE_PASSWORD`：keystore 密码
- `ANDROID_KEY_ALIAS`：`mina`
- `ANDROID_KEY_PASSWORD`：key 密码（与 store 密码一致）

`release.yml` 会把它们解码到 GitHub 托管 runner 的临时目录（`$RUNNER_TEMP`）并生成 `android/keystore.properties`，任务结束即随 runner 销毁，且 Secret 值在日志中自动脱敏。

## 3. 本地工具链位置（全部在工作区内）

- Android SDK：`.android-sdk/`
  - 平台：`platforms/android-35`、`platforms/android-36`
  - 构建工具：`build-tools/35.0.0`、`build-tools/36.0.0`（含 `apksigner`、`aapt`）
  - NDK：`ndk/30.0.16248370`（r30）
- Java：系统 JDK 17（`/usr/lib/jvm/java-17-openjdk-amd64`）
- Rust：机器 rustup `stable` 工具链（1.96.0）+ `aarch64-linux-android` 目标；本地编译时把 `CARGO_HOME` 与 `GRADLE_USER_HOME` 指到工作区内目录，缓存不写到仓库外。
- Python：`>= 3.11`（CI 固定 `3.12`；仅用标准库运行 `scripts/release-metadata.py` 与 `server/receiver.py`）；本地设备验收使用 `uv` 托管 `uiautomator2==3.15.4`。

## 4. 版本、应用内更新与发布流程

- 包名（`applicationId`）：`com.jerry.mina`（固定不变）
- ABI：`arm64-v8a`；`minSdk = 26`；`compileSdk = 35`；`targetSdk = 34`；锁定竖屏。
- 必需权限：`android.permission.INTERNET`、`android.permission.REQUEST_INSTALL_PACKAGES`（用于应用内更新确认安装）。
- 版本规则：唯一来源是 `Cargo.toml` 的 `package.version`（当前 `0.1.1` → `101`）；`versionCode = major*10000 + minor*100 + patch`（`minor`/`patch` 范围 `0..99`）。Gradle、静态校验与 GitHub 发布共用 `scripts/release-metadata.py`。
- 发布步骤：
  1. 递增 `Cargo.toml` 的 `version`（严格高于已发布的正式版本），在本地运行 `bash scripts/check.sh device` 复用模拟器完成冷启、交互、杀进程恢复和返回验收，然后提交并 push 到 `main`，等 `CI` 编译门禁通过。
  2. 打匹配版本的 tag 并推送，如 `git tag v0.1.1 && git push origin v0.1.1`。
  3. `Release` 工作流只跑可缓存步骤：校验 tag 与已发布版本顺序 → 跑 `cargo test --locked` → 解码签名密钥并执行一次 `testReleaseUnitTest assembleRelease` → 删除签名输入 → 调用 `scripts/release-metadata.py package` 冻结 APK、`SHA256SUMS` 和 `update.json` → 跑 `scripts/verify-apk.sh`（签名指纹、元数据、权限、入口、ABI 与 5 项导出符号）→ 复核 `sha256sum --check SHA256SUMS` → 发布到 GitHub Releases（不覆写旧版本）。不在 CI 下载模拟器镜像。
  4. 产物：`mina-<version>.apk`、`SHA256SUMS` 和 `update.json`。
- 下载地址：<https://github.com/Jerry2262/mina/releases>

### 应用内更新

- 首个包含更新入口的版本需要手动下载安装一次；后续在 mina「更新与诊断 → 检查更新」检查 GitHub Releases 的最新稳定版。
- 客户端只接受 HTTPS（443 端口、无 userInfo）的 `github.com/Jerry2262/mina/releases/` 路径及其附件域名（`release-assets.githubusercontent.com`、`objects.githubusercontent.com`）跳转，校验包名、严格递增的 `versionCode`、APK 大小上限（128 MiB）、`SHA-256` 与当前已安装应用一致的签名证书；全部通过后才请求安装权限并交给 Android 系统确认安装，不静默安装。

### 本地校验候选包与生成发布元数据

```bash
source scripts/env.sh
bash scripts/check.sh apk              # 构建、JVM 测试、冻结并校验
# 或对已有 APK 单独校验：
bash scripts/verify-apk.sh <path-to.apk>
# 生成独立发布目录（包含 mina-<version>.apk、SHA256SUMS、update.json）：
python3 scripts/release-metadata.py package <path-to.apk> <new-output-dir>
```
