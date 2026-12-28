# 签名、密钥保管与发版说明

## 1. 固定签名密钥

所有 mina 版本的 release APK 都使用同一把 keystore 签名。Android 系统要求**包名相同且签名证书相同**才允许覆盖安装；未来的 App 内自更新同样依赖这两点。

| 项 | 值 |
|---|---|
| Keystore 路径 | `<仓库根目录>/.secrets/signing/mina-release.keystore` |
| 密码与别名文件 | `<仓库根目录>/.secrets/signing/signing.properties`（权限 `600`） |
| 别名（alias） | `mina` |
| 算法 / 长度 | RSA 4096 |
| 有效期 | 2026-12-28 至 2056-12-20（30 年） |
| 证书 SHA-256 指纹 | `9B:23:D5:80:D1:59:64:C5:A6:35:8D:80:54:AE:EB:04:D7:FB:C8:BA:48:16:9A:E8:1D:9E:58:92:01:E3:3A:39` |

### 防误提交保护

- 整个 `.secrets/` 目录已写入根目录 `.gitignore`。
- 同时 `.gitignore` 单独忽略了 `*.keystore`、`signing.properties` 等，做双重防护。
- 提交代码前可用 `git ls-files | grep -E '\.secrets|keystore'` 检查（应无任何输出）。

### 备份（重要）

GitHub Actions Secrets **只能写入、不能读取回原值**。本机 `.secrets/signing/` 里的 `mina-release.keystore` 和 `signing.properties` 是唯一原始凭证：

- 密钥文件一旦丢失，后续版本将无法覆盖安装在你手机上，自更新也会失效，只能换包名或手动卸载重装。
- 建议你自己把 `.secrets/signing/` 整个目录复制一份到 U 盘、网盘或密码管理器的附件中妥善保存。

## 2. GitHub Actions Secrets

已写入公开仓库 `Jerry2262/mina` 的 Secrets（Actions 可用）：

- `ANDROID_KEYSTORE_BASE64`：`mina-release.keystore` 的 base64 编码
- `ANDROID_KEYSTORE_PASSWORD`：keystore 密码
- `ANDROID_KEY_ALIAS`：`mina`
- `ANDROID_KEY_PASSWORD`：key 密码（PKCS12 keystore 与 store 密码一致）

## 3. 本地工具链位置（全部在工作区内）

- Android SDK：`.android-sdk/`
  - 平台：`platforms/android-36`
  - 构建工具：`build-tools/36.0.0`（含 `apksigner`、`aapt`）
  - NDK：`ndk/30.0.16248370`（r30）
  - CMake：`cmake/3.22.1`
  - ADB：`.android-sdk/platform-tools/adb`
- Rust 目标：`aarch64-linux-android`（已安装到机器 rustup 工具链）
- 环境变量一键加载：`source scripts/env.sh`

## 4. 版本与发布流程（规划）

- 包名（`applicationId`）：`com.jerry.mina`（固定不变）
- 首版 `versionName = "0.1.0"`，`versionCode = 1`；每次发版 `versionCode` 递增。
- 发布方式：更新版本号并提交 → 打 tag `v0.1.0` 并推送 → GitHub Actions `release.yml` 自动跑测试、构建签名 APK、上传到 GitHub Release（产物 `mina-0.1.0.apk` 与 `SHA256SUMS`）。
- 用户从 <https://github.com/Jerry2262/mina/releases> 手动下载 APK 到手机安装。
- 本地校验命令（CI 产物下载后同样适用）：

```bash
source scripts/env.sh
$ANDROID_HOME/build-tools/36.0.0/apksigner verify --print-certs mina-0.1.0.apk
# 输出的 Signer #1 certificate SHA-256 digest 应与上面证书 SHA-256 指纹一致（去掉冒号小写形式）
```
