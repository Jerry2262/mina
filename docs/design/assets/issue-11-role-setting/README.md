# #11 设计资产说明

本目录是 `docs/design/issue-11-role-setting.md` 的视图与资产。沿用 #13 已批准设计的方向、token、组件与无障碍规范；不修改 #13 文档或资产。

| 资产 | 用途 | 可编辑源文件 |
| --- | --- | --- |
| `screens-settings-role.png` | 设置页角色设定字段：已保存回读与空 / 默认两种状态 | `screens-settings-role.svg` |
| `screens-settings-role-states.png` | 角色字段状态：空 / 清空、校验失败、保存中、保存失败 | `screens-settings-role-states.svg` |
| `screens-settings-combined.png` | 共享设置页完整组合预览：顶部与向下滚动后，展示真实顺序与保存可达性；复用 #8/#10/#11 元素 | `screens-settings-combined.svg` |
| `screens-settings-combined-states.png` | 共享设置页组合状态：保存中、校验失败（组合页下半部） | `screens-settings-combined-states.svg` |

- SVG 为可编辑矢量源文件；PNG 由 SVG 以 2x 比例渲染导出。修改时先改 SVG，再重新导出 PNG。
- 画面中的角色文本、示例均为虚构；不含真实密钥、私人对话或本机路径。
- 共享设置页顺序：基础地址 → 模型名 → API Key → 思考强度（#10）→ 流式输出（#8）→ 角色设定（#11）；#8/#10 控件由各自设计定义，本目录只定义 #11 角色字段及其共享保存 / 错误 / 校验契约。
- 组合预览复用 #8 流式开关（52×30 轨道、22 滑块及标签/辅助文案）与 #10 思考强度单选组/可用性状态/Helper；控件规范仍以各自设计为准，本目录不重复定义。
- 板面底色、注释文字、手机外框与系统手势条只用于展示，不属于应用 token；应用内颜色、字号与尺寸以 #13 设计文档 4.1–4.3 为准。
- 设计阶段目标，最终视觉由用户确认后生效；真实截图与设备交互记录在实现验收阶段补充。
