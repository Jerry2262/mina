# mina 开发约束

先读 [原则.md](原则.md) 与本页，再按任务进入 [README.md](README.md) 与 `docs/`。产品、架构与验收边界以 `docs/` 为准；本页只列接手与交付时的操作约束。

- `原则.md` 只读。
- 本地工具链、AVD、候选包、证据与密钥只留在工作区忽略目录；本地入口见 README。
- 本地验收命令：`bash scripts/check.sh` 的 `fast`（主机 Rust）、`apk`（冻结发布候选）、`device`（发布候选宿主验收）、`chat`（调试包 + 本地 HTTPS 假服务聊天验收）、`run`（人工 AVD 可见窗口）；各层要求见 [docs/testing.md](docs/testing.md)。
- 聊天验收的测试材料用 `bash tests/device/setup_test_chat.sh` 生成或校验；测试 CA 私钥、服务器私钥与服务器证书只留在 `.local/test-chat/`，公开 CA 证书随调试源集入库、不进发布包；自动化不得使用真实 API Key。
- 自动化 AVD 与人工 AVD 必须隔离（默认 `mina_api34`/`emulator-5554` 与 `mina_manual`/`emulator-5556`）；只对专用自动化 AVD 执行自动化、卸载重装或 root，人工 AVD 只供可见窗口人工操作。
- 生成代码（含 wry 生成的 Kotlin）不手改。
- 签名密钥、私有配置、日志与构建产物不入库；签名密钥需在仓库外备份，丢失或更换将失去覆盖升级能力。
- 可维护性优先；不因演示或短期便利破坏架构边界与真实发布行为。
- 未经明确授权不推送、不打 tag、不公开发布。
