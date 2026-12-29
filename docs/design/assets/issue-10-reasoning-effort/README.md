# #10 设计资产说明

本目录是 `docs/design/issue-10-reasoning-effort.md` 的视图与资产。所有画面为本轮原创，沿用 #13「暖纸·克制」的色彩、字体、间距、圆角与组件基线，不引入外部图片、图标或字体；#13 文档与资产保持不变。

| 资产 | 用途 | 可编辑源文件 |
| --- | --- | --- |
| `settings-reasoning-effort.png` | 设置页思考强度三态：目标配置默认、目标配置最高、非目标配置（仅官方 Flash 支持） | `settings-reasoning-effort.svg` |
| `reasoning-effort-control.png` | 思考强度控件元素三态，供 design-lead 在 #11 最终设计 PR 的完整设置页组合预览中复用 | `reasoning-effort-control.svg` |

- SVG 为可编辑矢量源文件；PNG 由 SVG 以 2x 比例渲染导出，便于评审和嵌入文档。修改时先改 SVG，再重新导出 PNG。
- 画面中的基础地址、模型名、已保存标记、状态与按钮均为示意数据；不使用真实 API Key、私人对话或本机路径。角色设定区域为 #11 同页顺序的占位，具体控件与文案由 #11 设计定义。
- 文案按 lead 体验意见统一：档位为“默认/低/高/最高”；目标配置 Helper 仅为“默认由模型决定，当前为高。”；正常可用态不显示绿色可用状态、不重复基础地址/模型名、不常驻拒绝说明；非目标配置只提示“仅 DeepSeek 官方 Flash 支持此设置”；变化提示为“基础地址或模型名已变化：思考强度已回到默认。”。按需拒绝指引（仅目标配置、非默认档位且最新失败轮次为既有 `rejected` 时显示）不在本资产常驻展示，规则见设计文档 §3.4、§4.1、§5.4。
- 本资产不重复定义 #8 流式输出开关与 #11 角色设定控件；完整设置页组合预览、滚动与保存可达性由 design-lead 在 #11 最终整合设计 PR 中按各单设计图稿元素组合定义，真实顺序为 基础地址→模型名→API Key→思考强度→流式输出（#8）→角色设定。
- 最高档（max）与 #8 流式限额/超时的交互见设计文档 §5.7；lead 已决定接受现有上限并在文档/必要提示记录，不新增最高档常驻提示；128K 为可能上限、非每次请求必达；不改 #8/#11/共享文档。
- 画面字体使用渲染环境的 Noto Sans CJK SC；应用实现使用 Android 系统无衬线字体，不引入网络或第三方字体。
- #13 token：`paper #FAF8EF`、`surface #FFFDF8`、`ink #3E352D`、`muted #6E6257`、`primary #6B513C`、`on-primary #FFF9F2`、`primary-container #EFE3D6`、`on-primary-container #3D2E22`、`outline-strong #9E8A77`、`warning #8A5A1F`、`warning-container #FBF0DD`、禁用背景 `#E8DFD3` / 文字 `#9A8C7E`；板面底色 `#E7DFD3` 仅用于展示。
- 设计阶段资产，不宣称已实现或已通过设备验收；最终视觉与文案由用户确认后随设计 PR 批准生效。
