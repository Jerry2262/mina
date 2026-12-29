# #13 设计资产说明

本目录是 `docs/design/issue-13-ui-renewal.md` 的视图与资产。所有画面为本轮原创，不复制外部品牌资产；参考来源与授权边界见设计文档 2.5。

| 资产 | 用途 | 可编辑源文件 |
| --- | --- | --- |
| `design-system.png` | 色彩、字体、间距、组件、图标与应用自有对话框基线 | `design-system.svg` |
| `screens-chat.png` | 冷启动已配置、未配置与“更多”菜单打开 | `screens-chat.svg` |
| `screens-states.png` | 加载、空、等待、失败状态 | `screens-states.svg` |
| `screens-secondary.png` | 设置与更新诊断（原生维护页样式目标） | `screens-secondary.svg` |
| `before-after.png` | 改动前后对比；现状按 v0.1.4 源码重绘 | `before-after.svg` |

- SVG 为可编辑矢量源文件；PNG 由 SVG 以 2x 比例渲染导出，便于评审和嵌入文档。修改时先改 SVG，再重新导出 PNG。
- 画面中的对话、版本号、更新状态和导出提示均为虚构 / 示意数据；不包含真实密钥、私人对话或本机路径。
- 画面字体使用渲染环境的 Noto Sans CJK SC；应用实现使用 Android 系统无衬线字体，不引入网络或第三方字体。
- 板面底色、板面卡片边框、注释文字、手机外框、系统手势条与“现状”示意色只用于展示或前后对比，不属于应用 token；应用内颜色、字号与尺寸以设计文档 4.1–4.3 为准。
- 高保真稿为设计阶段目标；最终视觉已由用户确认、主负责人（`maintainer`）已批准，本设计 PR 合并后生效；真实截图与设备交互记录在实现验收阶段补充。
