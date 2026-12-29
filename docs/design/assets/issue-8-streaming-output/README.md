# #8 设计资产说明

本目录是 `docs/design/issue-8-streaming-output.md` 的结构视图。视觉体系、token、组件、无障碍与导航基线见已批准 #13 设计；本设计不新增视觉体系，也不修改 #13 文档/资产。

| 资产 | 用途 | 可编辑源文件 |
| --- | --- | --- |
| `lifecycle.png` | 流式生命周期：Waiting→Streaming→完成/失败；残文仅内存；重试/新消息/进程结束语义 | `lifecycle.svg` |
| `boundary.png` | 请求与 SSE 边界：Kotlin 帧解析、Rust 内容语义、临时投影与已保存历史 | `boundary.svg` |
| `screens-streaming-partial.png` | 对话主界面高保真对照：“正在回复”与“中断有残文/未保存”，含失败反馈、重试入口、输入区禁用/恢复；最终视觉已由用户确认 | `screens-streaming-partial.svg` |
| `settings-streaming-toggle.png` | “流式输出”设置项元素：开启（默认）/关闭状态、标签与统一辅助说明“开启后逐步显示回复，关闭后一次显示完整回复。”；供 #11 整合设置页复用 | `settings-streaming-toggle.svg` |

- SVG 为 draw.io 导出的可编辑矢量源文件（内嵌 diagram XML）；PNG 由同一源导出，便于评审和嵌入文档。修改时先改 SVG，再重新导出 PNG。
- 图中的状态、流程与文字是设计目标，不代表已实现；不包含真实密钥、私人对话或本机路径。
- 对话页与设置页的 Streaming/Failed 残文状态及“流式输出”开关沿用 #13 的组件、token 与无障碍原则；用户已确认最终视觉、交互与设置开关，主负责人（maintainer）已批准，本 PR 合并后生效。设置说明统一为“开启后逐步显示回复，关闭后一次显示完整回复。”，不引入技术术语。
- 残文气泡使用 #13 `outline-strong`（#9E8A77）虚线描边；未保存徽标使用 #13 `warning-container`（#FBF0DD）与 `warning`（#8A5A1F）文字“未完成 · 未保存”。虚线、徽标与文字共同表达未保存/中断，不只靠颜色；不新增未定义色值或 token。
