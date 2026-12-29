# mina 开发约束

先读 [原则.md](原则.md) 与本页，再按任务进入 [README.md](README.md)、[CONTRIBUTING.md](CONTRIBUTING.md) 与 `docs/`。产品、架构与验收边界以 `docs/` 为准；本页只列接手与交付时的操作约束。

- `原则.md` 只读。
- 本地工具链、AVD、候选包、证据与密钥只留在工作区忽略目录；本地入口见 README。
- 本地验收命令：`bash scripts/check.sh` 的 `fast`（主机 Rust）、`apk`（冻结发布候选）、`device`（发布候选宿主验收）、`chat`（调试包 + 本地 HTTPS 假服务聊天验收）、`run`（人工 AVD 可见窗口）；各层要求见 [docs/testing.md](docs/testing.md)。
- 聊天验收的测试材料用 `bash tests/device/setup_test_chat.sh` 生成或校验；测试 CA 私钥、服务器私钥与服务器证书只留在 `.local/test-chat/`，公开 CA 证书随调试源集入库、不进发布包；自动化不得使用真实 API Key。
- 自动化 AVD 与人工 AVD 必须隔离（默认 `mina_api34`/`emulator-5554` 与 `mina_manual`/`emulator-5556`）；只对专用自动化 AVD 执行自动化、卸载重装或 root，人工 AVD 只供可见窗口人工操作。
- 生成代码（含 wry 生成的 Kotlin）不手改。
- 签名密钥、私有配置、日志与构建产物不入库；签名密钥需在仓库外备份，丢失或更换将失去覆盖升级能力。
- 可维护性优先；不因演示或短期便利破坏架构边界与真实发布行为。
- 协作按 [CONTRIBUTING.md](CONTRIBUTING.md)：Issue 先查重、一事一单并使用 [Issue 模板](.github/ISSUE_TEMPLATE/issue.md)，从最新 `main` 起独立分支或并行 worktree；提交用 Conventional Commits 并写 `Refs #N`，PR 正文写 `Closes #N`（治理或发布维护 PR 无对应 Issue 时说明原因）。
- 测试与未覆盖、风险写 PR；需求变化写回 Issue；临时调试和未推送提交哈希不贴 Issue。合并前确认 PR CI 与独立复核；单账号不自批、不冒充独立 GitHub 审批；Squash 合并自动关单；完成与 Release 分开。
- 验证按风险与实际变化安排：开发做受影响测试，PR 以 CI 编译与独立复核为主并复用已有证据；相同源码或产物的已验证证据不因流程节点重复测试，合并只确认代码一致，仅代码变化、失败、构建环境差异或明确风险才追加针对性检查。
- 发版前按风险做必要升级验证；发布后按 [docs/testing.md](docs/testing.md) 轻量核对，有可信工作流验签证据时无需重复下载安装或设备验收，异常再定向追加并如实记录未验证项。
- Agent 按实现、独立复核、集成/发布分工，只改授权范围内的文件；未验证事项不得写成通过；Issue、PR 与证据不得含密钥、私人对话或未脱敏数据。
- 未经明确授权不推送、不打 tag、不公开发布。
