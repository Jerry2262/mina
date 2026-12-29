# 设计先行规范

产品行为、界面、数据、接口或架构变更的设计产物必须入库，并经设计 PR 批准后才能开发与测试；开发与测试以已批准的设计文档和视图为准。

## 文件与命名

- 主设计文档：`docs/design/issue-<N>-<slug>.md`
- 视图与资产：`docs/design/assets/issue-<N>-<slug>/`
- 结构化图优先使用 Mermaid；线框图、高保真稿使用 PNG 或 SVG，并保留可编辑源文件。设计文档与资产随设计 PR 一起入库。

## 文档结构

1. Issue 链接
2. 目标与非目标
3. 场景、信息架构与交互流程
4. 界面或结构视图
5. 关键状态与边界：失败、空、加载、无障碍、小屏、键盘
6. 与现有架构的一致性与影响
7. 验收到设计的映射
8. 设计变更记录

## Front matter

每份设计文档顶部 front matter 至少包含：

```yaml
---
issue: 42
status: draft
design_pr: ""
approved_by: ""
approved_at: ""
---
```

- `issue`：对应 Issue 编号。
- `status`：`draft` / `in-review` / `approved` / `changed`。
- `design_pr`：设计 PR 编号或链接；尚未建立时留空。
- `approved_by`、`approved_at`：批准人与批准时间；批准后填写。

## 批准与变更

- 设计 PR 合并并记录批准结论后，设计才视为已批准并进入开发与测试；未批准的设计不得开发或测试。此时填写 `approved_by`、`approved_at`，并将状态置为 `approved`。
- 设计 PR 使用 `Refs #N` 关联 Issue，不关闭 Issue。
- 设计需要变更时，先在文档记录变更并将状态置为 `changed`，经新的设计 PR 重新获批后才能改实现或测试；批准后恢复 `approved`，历史保留在设计变更记录中。
- 设计阶段不写产品代码。发现设计缺陷或实现冲突时停止实现变更，先更新设计文档与视图并重新获批。不改变产品行为的纯文档、治理或 CI 维护按维护 PR 例外处理。
