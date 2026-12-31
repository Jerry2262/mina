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
- 协作按 [CONTRIBUTING.md](CONTRIBUTING.md)：Issue 先查重、一事一单并使用 [Issue 模板](.github/ISSUE_TEMPLATE/issue.md)，从最新 `main` 起独立分支或并行 worktree；提交用 Conventional Commits 并写 `Refs #N`，最终交付 PR 正文写 `Closes #N`，设计 PR 用 `Refs #N` 且不关闭 Issue；治理、发布或不改变产品行为的维护 PR 无对应 Issue 时说明原因。
- 测试与未覆盖、风险写 PR；需求变化写回 Issue；临时调试和未推送提交哈希不贴 Issue。合并前确认 PR CI 与独立复核；单账号不自批、不冒充独立 GitHub 审批；Squash 合并，最终交付 PR 按 `Closes #N` 自动关单；完成与 Release 分开。
- 验证按风险与实际变化安排：开发阶段用主机、JVM 单元、契约等快速测试与独立复核，不在每个特性开发时跑完整模拟器设备套件；新增核心不变量必须有快速自动化覆盖；只有风险确实只能在 Android 环境验证时才保留最小定向设备检查。PR 以 CI 编译与独立复核为主并复用已有证据；相同源码或产物的已验证证据不因流程节点重复测试，合并只确认代码一致，仅代码变化、失败、构建环境差异或明确风险才追加针对性检查。
- 模拟器端到端集中在正式发版候选阶段统一执行：发布候选对同一冻结 APK 集中执行涵盖基线与本次变更的必要端到端，修复后只重跑受影响路径；未执行或未覆盖不得写成通过，关键验收未齐保持 Issue 开放并可用 `Refs #N` 分步合入；未获发版授权时不为测试启动发布流程。
- 发版前按风险做必要升级验证；发布后按 [docs/testing.md](docs/testing.md) 轻量核对，有可信工作流验签证据时无需重复下载安装或设备验收，异常再定向追加并如实记录未验证项。
- 设计先行硬门禁见 [CONTRIBUTING.md](CONTRIBUTING.md) 与 [docs/design/README.md](docs/design/README.md)：产品行为、界面、数据、接口或架构变更须先将设计文档与视图入库 `docs/design/`，设计 PR 记录批准结论并更新为 `approved`、由主负责人合并后生效，开发与测试才可据此改实现；合并前未生效的设计不得用于实现；设计阶段不写产品代码，禁止实现先行再补设计；发现设计缺陷或实现冲突先停止受影响实现、更新设计并重新获批。
- 交付 SE 统筹拆分、排序、下发设计/开发/测试任务并维护依赖与门禁（不代替设计、开发或测试）；设计、开发、测试/复核角色分离，主负责人把控方向、批准并合并设计、确认整体质量，用户确认用户可见方向。纯文档/治理/CI 维护例外不得用于改变产品行为。
- Agent 按 [CONTRIBUTING.md](CONTRIBUTING.md) 的角色分工，只改授权范围内的文件；未验证事项不得写成通过；Issue、PR 与证据不得含密钥、私人对话或未脱敏数据。
- 未经明确授权不推送、不打 tag、不公开发布。
