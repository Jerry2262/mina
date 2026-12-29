# 协作与贡献

本仓库采用轻量 GitHub Flow：Issue 记录需求与验收，PR 记录实现、验证与风险，合并后按授权流程发布。人和 Agent 使用同一套规则。

## Issue 先行

- 动手前先搜索已有 Issue 和 PR 查重；一事一单，按 [Issue 模板](.github/ISSUE_TEMPLATE/issue.md) 登记，写清场景、期望行为与可勾选验收标准。
- 需求或验收标准变化时更新 Issue；测试结果、未覆盖项与风险写入 PR，不再在 Issue 重复回填。
- Issue 不放临时调试信息、本机路径或未推送的提交哈希。
- Issue、PR 和证据中不得出现 API Key、其他密钥、私人对话、未脱敏日志或个人信息。

## 分支与 PR

- 从最新 `main` 创建独立分支后再修改；并行任务使用独立 worktree，写范围互不重叠。不直接向 `main` 提交，改动通过 PR 集成。
- 提交使用 Conventional Commits（如 `fix(update): ...`），并用 `Refs #N` 关联 Issue；提交不写关闭关键词。
- PR 正文用 `Closes #N` 关联 Issue，合并使用 Squash，PR 合并后自动关闭 Issue。一个 PR 对应一个主题；治理或发布维护 PR 无对应 Issue 时，在正文说明原因并省略关联。
- PR 模板见 [.github/PULL_REQUEST_TEMPLATE.md](.github/PULL_REQUEST_TEMPLATE.md)，测试与未覆盖项、风险写在本 PR。

## 验证与复核

- 按风险执行 [docs/testing.md](docs/testing.md) 中的真实验收，并核对 Issue 验收标准；失败、超时、跳过都不算通过，未覆盖和未验证项如实写入 PR。CI 只做编译门禁，不替代设备与真机验收；假服务通过不能写成真实模型已验证。
- PR 合并前需要 CI 通过（仅文档等未触发 CI 时在 PR 说明）与独立复核；复核者检查差异、验证结果、未覆盖项和隐私，并在 PR 记录结论。
- 仓库只有单一 GitHub 账号时，不自批、不伪造或冒充独立 GitHub 审批；独立复核由不同 Agent 或人完成，结论记录在 PR 中。
- 合并代表完成，不代表已发布。正式发布由 Release 流程单独执行，以 GitHub 正式 Release 为准；未发布不得写成已发布。

## 角色与授权

- 实现者：确认或登记 Issue，建独立分支/worktree，实现、测试并开 PR。
- 独立复核者：由不同 Agent 或人承担，复核改动与证据并在 PR 记录结果。
- 集成/发布者：确认 CI、独立复核与授权后合并；发布、推送、打 tag 和签名等操作按明确授权执行。
- Agent 只改授权范围内的文件；并行工作先协调共享文件。要求或范围变化先更新 Issue。
