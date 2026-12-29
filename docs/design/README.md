# 设计先行规范

产品行为、界面、数据、接口或架构变更的设计产物必须入库，并经设计 PR 批准并合并后才能开发与测试；开发与测试以 `main` 上已批准的现行设计文档和视图为准。

## 文件与命名

- 主设计文档：`docs/design/issue-<N>-<slug>.md`
- 视图与资产：`docs/design/assets/issue-<N>-<slug>/`
- 结构化图优先使用 Mermaid；线框图、高保真稿使用 PNG 或 SVG，可编辑源文件随导出图一并入库。设计文档与资产随设计 PR 一起入库；外部参考须注明来源和授权，无授权素材不入库。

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
approved_by: []
approved_at: ""
---
```

- `issue`：对应 Issue 编号。
- `status`：`draft`（草稿）/ `in-review`（设计 PR 评审中）/ `approved`（批准结论已记录，合并后生效）/ `changed`（已批准设计的变更评审中）。
- `design_pr`：使当前设计生效的设计 PR 编号或链接；在生效 PR 中填写该 PR，尚未建立时留空。历史设计 PR 记入设计变更记录。
- `approved_by`：YAML 列表，使用稳定角色标识 `maintainer`（主负责人）与 `user`（用户），如 `[maintainer]` 或 `[maintainer, user]`；至少包含 `maintainer`，涉及用户可见方向、界面/交互或产品取舍时同时包含 `user`。不写临时会话内的 Agent 名称。
- `approved_at`：批准时间，ISO 8601 含时区（如 `2026-12-29T18:00:00+08:00`）；多项批准取最后一项确认时间。

## 批准与变更

- 新设计：主负责人批准并在设计 PR 记录批准结论（涉及用户可见方向、界面/交互或产品取舍时还须用户确认）；设计者在同一 PR 内将 `status` 更新为 `approved`，填写 `approved_by` 与 `approved_at`；主负责人合并后设计生效。合并前未生效的设计不得用于实现。
- 设计 PR 使用 `Refs #N` 关联 Issue，不关闭 Issue。
- 设计需要变更时，先在文档记录变更，将 `status` 置为 `changed`，并将 `design_pr` 指向本次变更 PR；经新的设计 PR 记录批准结论后，在同一 PR 内恢复 `approved`、更新 `approved_by` 与 `approved_at`，主负责人合并后生效。评审与合并前，`main` 上已批准的上一版设计仍是现行依据，受影响实现先停；历史 PR 与批准信息保留在设计变更记录中。
- 设计阶段不写产品代码。发现设计缺陷或实现冲突时停止实现变更，先更新设计文档与视图并重新获批。不改变产品行为的纯文档、治理或 CI 维护按维护 PR 例外处理。
