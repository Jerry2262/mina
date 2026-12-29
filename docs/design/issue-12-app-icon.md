---
issue: 12
status: approved
design_pr: "#19"
approved_by: [maintainer, user]
approved_at: "2026-12-29T20:41:56+08:00"
---

# #12 应用图标设计：墨色原创 m

## 1. Issue 链接

- 对应 Issue：[#12 [需求] 更换应用图标（App Logo）](https://github.com/Jerry2262/mina/issues/12)
- 关联但不在本文范围：[#13 UI 全面更新设计](https://github.com/Jerry2262/mina/issues/13)（已批准、`docs/design/issue-13-ui-renewal.md`）。本文沿用 #13 的暖纸色板与词标气质，不改 #13 的文档、视图或资产。
- 方向 A 与最终视觉已由用户（user）确认；主负责人（maintainer）已批准，本 PR 合并后生效。独立复核已通过。本文中的具体几何、资源组织、预览方式和验证计划属于团队设计选择，不作为用户确认内容。

## 2. 目标、非目标与决策归属

### 2.1 目标

- 用「纸底 `#FAF8EF` + 墨色原创小写 m `#3E352D`」替换当前应用图标，让 mina 在桌面、应用列表和系统入口中保持安静、可辨认的暖纸气质。
- 提供自适应图标的前景/背景分层、单色 `monochrome` 层、共用同一套层的 `roundIcon`，并保留五密度 legacy PNG 作为兜底；在圆形、squircle、圆角方形、方形、full-bleed 及 48dp 小尺寸下可读。
- 保持现有的启动主题、包名、签名、权限、版本规则和产品功能不变；发布包不包含设计预览或测试资源。
- 设计阶段只提交设计文档、矢量源与预览，不改 `android/app/src/main/res/`、产品代码、构建、发布或 README；实现另开任务，获批合并后再进入。

### 2.2 现状

| 当前实现（设计前核实） | 对设计的影响 |
| --- | --- |
| `AndroidManifest.xml` 只引用 `android:icon="@mipmap/ic_launcher"`，没有 `roundIcon` | 实现阶段需要新增共用的圆形资源引用 |
| `res/mipmap-mdpi` 至 `res/mipmap-xxxhdpi` 只有五张 RGBA 单层 PNG：48/72/96/144/192 | 需要新增自适应背景/前景、单色层与 round 资源，并重做五张兜底 PNG |
| 没有 adaptive icon XML、前景/背景分层、`<monochrome>` 或 round 图标资源 | 需要建立完整的资源结构；设计阶段只出 SVG 源与预览 |
| 当前图标为透明底、米灰四瓣/四格形（含 `#BBADA0`、`#FAF8EF`），没有文字 | 新图标需要替换全部旧资源，不能留下旧入口图标 |
| `minSdk=26`、`targetSdk=34`、`compileSdk=35`；当前版本 0.1.4 | 所有支持的 Android 版本都支持自适应图标；legacy PNG 作为兼容兜底 |
| 仓库此前没有 #12 图标设计文档或资产；#13 明确排除 #12 | 本设计独立入库，不改 #13 的文档、视图或资产 |

### 2.3 非目标与反目标

**非目标**

- 不重新设计 #13 的界面、词标、色彩 token 或启动视觉；不为 #12 改 `windowBackground`、`windowSplashScreenAnimatedIcon` 或深色主题。
- 不引入外部字体、品牌标识、图标库、插画、渐变、阴影、纸纹或装饰效果；图标只使用纯几何路径与品牌色值。
- 不新增动效、动态配色规则、通知小图标、Google Play 商店图标或其他平台图标。
- 不保证所有 launcher 都读取 `roundIcon`、支持主题图标或提供相同裁切；未覆盖的 launcher/密度/裁切在实现验收中如实记录。
- 不把设计预览、测试图或临时素材放进 Android 资源。

**反目标**

- 直接描摹、复用或自动描边系统字体轮廓，把系统字形当作原创资产。
- 在背景层烘焙圆角、遮罩、边框或阴影，或让前景关键图形超出 66dp 安全区。
- 在单色层放入纸底、陶土棕或任何非 m 的颜色/图形；让主题图标依赖颜色才能辨认。
- 让旧图标、透明边或旧密度 PNG 继续作为应用入口出现。
- 为追求“更明显”而加入渐变、投影、纸纹、字标副标题或第二套图形；把图标做成小型界面插画。

### 2.4 决策归属

| 用户已确认的方向 / 任务给定边界 | 本稿的团队设计选择（不归为用户确认） |
| --- | --- |
| 方向 A「墨色原创 m」；纸底 `#FAF8EF` + 墨色原创小写 m `#3E352D`；原创几何，不描摹系统字体；无渐变/阴影/纸纹/装饰插画 | m 的具体几何：三段圆头竖笔、两段圆拱、边界约 50×50dp、笔画 12dp、坐标与 Bézier 控制点 |
| 纳入 `monochrome` 层，仅 m 轮廓成立；自适应图标；共用圆形资源；五密度兜底；出裁切与小尺寸预览；维持启动主题 | 108dp 层 / 66dp 安全区 / 四边 18dp 边距（Android 官方规范，由本稿采用）；背景满铺、前景透明、单色层黑/透明的实现方式 |
| 陶土棕小强调如保留须可移除且单色层不含；主方案以墨色 m + 纸底为准；最终视觉已由用户确认（2026-12-29） | 主方案不加入陶土棕小强调；本文将纸底 + 墨色 m 作为唯一主方案，理由见 4.1 |
| 保持启动主题；包名、签名、权限、版本规则不变；不改 #13；设计 PR 不进入实现 | SVG 文件拆分与组织、72dp 视口重排 legacy 的做法、遮罩预览的近似方式、验证分层与记录格式、未覆盖项的记录方式 |
| 设计资产独立，原创，不使用外部品牌资产 | 纸底/安全区的示意表达、预览板版式、参考来源选择、渲染字体（系统 Noto Sans CJK）与 PNG 导出比例 |

### 2.5 参考与授权

- [Android Adaptive icons](https://developer.android.com/develop/ui/compose/system/icon_design_adaptive)：108×108dp 层、66×66dp 安全区、48–66dp 标志、四边 18dp 遮罩/视差边距、背景/前景/单色层、`roundIcon` 可选、OEM 遮罩、Android 16 QPR 2 自动主题说明。
- [Android 13 themed app icons](https://developer.android.com/about/versions/13/features#themed-app-icons)：用户开启、launcher 支持、`monochrome` 层条件。
- [Create app icons / Image Asset Studio](https://developer.android.com/studio/write/create-app-icons)：圆形/squircle/圆角方形/方形/full-bleed 预览；legacy 图标定位为 Android 7.1（API 25）及以下。
- [Splash screens](https://developer.android.com/develop/ui/views/launch/splash-screen)：Android 12+ 默认 launcher 图标、背景对比、前景遮罩。
- 只借鉴平台规范与度量；m、纸底组合、预览板和文档均为本轮原创，不引用外部品牌图形或字体文件。预览板中的展示字体为渲染环境的系统 Noto Sans CJK SC，不随应用打包；图标本体不含文字。

## 3. 场景与呈现位置

图标没有应用内交互，呈现由 Android 系统和 launcher 决定。设计需覆盖以下路径：

```mermaid
flowchart LR
    install["安装 / 覆盖升级"] --> launcher["桌面与应用列表"]
    install --> system["设置 / 概览 / 分享等系统入口"]
    install --> splash["Android 12+ 启动画面"]
    launcher --> mask["设备遮罩：圆形 / squircle / 圆角方形 / 方形等"]
    launcher --> themed["用户开启主题图标 + launcher 支持"]
    launcher --> round["读取 roundIcon 的 launcher"]
    themed --> mono["单色层：仅 m 轮廓"]
    round --> shared["与主图标共用同一套前景/背景"]
```

- 安装或覆盖升级后，系统入口应使用新图标；launcher 缓存可能导致延迟，验证时需说明刷新方式并确认最终显示，不能把未刷新的旧图标当作通过。
- 启动器可能以不同遮罩显示图标；系统也可能在主题图标模式下去掉纸底、为 m 重新着色。图标需同时通过普通彩色、主题单色和不同遮罩。
- 图标不是页面组件：不改变启动路径、对话、设置、维护、更新、存储或权限；现有 `MainActivity` 行为保持不变。

## 4. 界面与结构视图

*本节 SVG/PNG 为已审视觉快照，批准后按任务要求保持冻结；板面页脚如仍保留评审时的“待确认”文字，属于视觉快照，当前批准状态以 front matter 与第 8 节为准。*

### 4.1 视觉方向与原创性

![主图标构造、安全区与层拆分](assets/issue-12-app-icon/icon-system.png)

*可编辑源：[icon-system.svg](assets/issue-12-app-icon/icon-system.svg)；图标母版：[icon-master.svg](assets/issue-12-app-icon/icon-master.svg)。*

- **主方案**：纸底 `#FAF8EF` 满铺，深胡桃墨 `#3E352D` 的原创小写 m 居中。m 由两段圆拱和三条圆头竖笔组成，视觉边界约 50×50dp；在 66dp 安全区内，圆形和方形遮罩都不裁切关键笔画。
- **与 #13 词标的关系**：同源但不等同。词标仍为系统无衬线的 `mina`（22/28/600，字距约 0.3）；图标 m 从同一词形比例出发，由独立几何路径绘制，不描摹系统字体，不将字体轮廓作为原创资产。图标内不放完整四字母，launcher 标签继续显示 `mina`。
- **陶土棕**：不进入本图标主方案。它是 #13 的 primary，继续承担界面按钮、用户气泡、进度指示等语义角色；图标只复用品牌色值 paper/ink。该决定由团队作出，理由是避免 48dp 出现额外小点，并让彩色与单色层的轮廓完全一致；最终视觉确认未加入可移除的小强调，若后续希望加入，需按变更流程处理，且单色层不得包含它。
- **克制边界**：无渐变、阴影、纸纹、装饰插画、字母副标题或外框；背景不预烘焙圆角；前景不加阴影或描边。m 的圆头收笔提供温度，图形本身承担识别。
- **对比**：墨色在纸底上的 sRGB 对比度约 11.27:1；陶土棕在纸底约 6.88:1（未用于主图标）。图标不使用细线，48dp 下三条竖笔与两个拱仍分离。

### 4.2 构造与安全区

- 层尺寸：背景与前景各 108×108dp；72×72dp 为 launcher 可见视口；中心 66×66dp 为安全区；四边各 18dp 仅用于遮罩与视差/脉冲效果。
- 本稿将 66dp 安全区按更严格的圆形范围校核：m 外接范围约 x=29–79、y=27–77（以 108dp 画布计）。完整描边的最远外沿为底部圆头：最远中心线端点为 `(35,71)` / `(73,71)`，距画布中心 `(54,54)` 为 `√(19²+17²)≈25.495dp`，加半笔宽 `6dp` 得约 `31.495dp`，小于安全区半径 `33dp`，余量约 `1.505dp`；拱顶外沿竖向距中心约 `27dp`，拱部外沿的径向最大距离约 `29.9dp`。实际路径见母版 SVG。
- 背景层：`rect 0 0 108 108` 纸色满铺，不留透明边，不烘焙圆角、边框、阴影。
- 前景层：透明底，只有墨色 m；无纸底、无文字、无其他图形。m 的笔画为 `stroke-width=12`、圆头、圆角连接；路径由 `M35 71 V48 C35 28 54 28 54 48 V71` 与 `M54 48 C54 28 73 28 73 48 V71` 两段自绘路径组成。
- 单色层：与 m 同几何，透明底，仅保留黑色 m 轮廓；不含纸底、陶土棕或其他颜色。Android 13+ 主题图标由此层提供形状，颜色由系统/壁纸决定。

### 4.3 层拆分与共用圆形

- 背景 / 前景 / 单色层的关系见 `icon-system.png`；设计源为 `icon-master.svg`（背景 + 前景）与 `icon-monochrome.svg`（仅单色 m）。
- `roundIcon` 与圆形资源共用同一套背景和前景，不另画 m，不为圆形裁切额外放大或改变安全区。圆形仅在 launcher 施加圆形遮罩时出现；不承诺所有 launcher 使用 `roundIcon`。
- 自适应图标 XML 在未来实现中同时声明背景、前景和单色层；`ic_launcher_round.xml` 复用同样的层。设计阶段不写 Android XML。
- `minSdk 26` 下无需为 `roundIcon` 单独准备 legacy 圆形 PNG；本稿不设置该资源。若实现为特定兼容目的额外添加，必须与主设计同源，且不得改变发布包或本设计验收结论。

### 4.4 裁切、小尺寸、主题图标

![裁切、48dp 小尺寸、共用圆形与主题图标](assets/issue-12-app-icon/icon-crops.png)

*可编辑源：[icon-crops.svg](assets/issue-12-app-icon/icon-crops.svg)。*

- 官方 Image Asset Studio 预览的圆形、squircle、圆角方形、方形及 full-bleed 均作为设计验收范围；预览板中的 squircle/圆角方形为近似示意，真实形状由 OEM/launcher 决定。水滴形未出现在官方预览列表中，不写成平台保证；若目标 launcher 提供该形状，实现验收时追加实测。
- 48dp 是 launcher 入口基准尺寸；预览板同时给出 1× 实际大小与 3× 放大检查。m 的笔画不依赖颜色或细线，纸底提供稳定轮廓。
- Android 13+ 主题图标：官方要求自适应图标 + `monochrome` 层，并由用户开启、launcher 支持；未提供单色层时，低于 Android 16 QPR 2 的设备不显示主题图标；Android 16 QPR 2 起系统会自动为未提供单色层的图标设主题。本稿提供单色 m，不把主题图标出现写成必然结果。
- 圆形、squircle、圆角方形、方形和 full-bleed 预览均为设计示意，不作为真机截图或 launcher 行为证据。

### 4.5 五密度 legacy 兜底

![五密度、启动画面与前后对比](assets/issue-12-app-icon/icon-rollout.png)

*可编辑源：[icon-rollout.svg](assets/issue-12-app-icon/icon-rollout.svg)；单张预览：[legacy-48.png](assets/issue-12-app-icon/legacy-48.png)、[legacy-72.png](assets/issue-12-app-icon/legacy-72.png)、[legacy-96.png](assets/issue-12-app-icon/legacy-96.png)、[legacy-144.png](assets/issue-12-app-icon/legacy-144.png)、[legacy-192.png](assets/issue-12-app-icon/legacy-192.png)。*

- 密度：mdpi 48、hdpi 72、xhdpi 96、xxhdpi 144、xxxhdpi 192；内容按 72dp 可见视口比例重排，使 legacy 与自适应图标在 launcher 中的视觉大小一致；纸底满铺，不出现透明边。
- 官方将 legacy 图标定位为 Android 7.1（API 25）及以下。当前 `minSdk=26`，自适应层是主路径；五密度 PNG 作为兼容兜底保留，不声称能修复所有不识别自适应图标的第三方 launcher。
- 设计资产中的 `legacy-*.png` 是尺寸与视觉参考，不是 Android 资源；实现时由同一母版生成对应 `mipmap-*` PNG，发布包不包含设计预览/测试资产。

### 4.6 启动画面

- Android 12+ 系统启动画面默认使用 launcher 图标；当前 `windowBackground` 为 `#FAF8EF`，本设计不修改启动主题或启动视觉。
- 纸底图标与纸色窗口可能同色，系统可能不显示图标背景；墨色 m 仍应可识别。该风险只列为真机/模拟器验证项，不在 #12 中静默改主题；若实际不可接受，另报 SE/lead 处理。
- 启动画面不是新增界面，不添加品牌图、动画或 `windowSplashScreenAnimatedIcon` 资源。

### 4.7 设计源到实现的资源映射

```mermaid
flowchart LR
    master["icon-master.svg"] --> bg["背景矢量"]
    master --> fg["前景矢量（m）"]
    mono["icon-monochrome.svg"] --> monochrome["monochrome 层"]
    bg --> adaptive["自适应图标 XML"]
    fg --> adaptive
    monochrome --> adaptive
    adaptive --> round["ic_launcher_round.xml（共用同层）"]
    master --> legacy["五密度 legacy PNG（72dp 视口重排）"]
    adaptive --> manifest["Manifest：android:icon / roundIcon"]
    legacy --> manifest
```

| 本 PR 设计源 | 内容 | 后续实现目标（不在本 PR） |
| --- | --- | --- |
| `icon-master.svg` | 108dp 纸底背景 + 墨色 m 前景路径 | 自适应背景/前景矢量资源 |
| `icon-monochrome.svg` | 透明底、仅 m 轮廓 | 单色/主题图标层 |
| `legacy-48/72/96/144/192.png` | 按 72dp 视口重排的五密度预览 | 五张 `mipmap-*` PNG |
| `icon-system.svg`、`icon-crops.svg`、`icon-rollout.svg` | 设计预览与验收说明 | 仅入库设计资产，不进入 APK |
| 设计文档与资产说明 | 规范、边界、验收映射 | 实现 PR 引用为设计依据 |

- 设计 SVG 是几何来源；实现应从同一路径生成 Android VectorDrawable 与 legacy PNG，并核对一致性，禁止为了“修得能显示”而手改到与设计源漂移。设计阶段不生成或提交 `android/app/src/main/res/` 资源。
- 实现时预计只改图标资源与 Manifest 的 `android:roundIcon` 引用；不改包名、签名、权限、版本规则、产品代码、更新或存储。若实现发现需要改共享文档或其他资源，先按流程报告。

**后续实现的目标资源结构（不在本 PR 创建）**

- `res/mipmap-anydpi-v26/ic_launcher.xml` 与 `ic_launcher_round.xml`：`<adaptive-icon>` 声明同一组 background / foreground / monochrome；round 不单独画图。
- `res/drawable/` 中的背景、前景、单色矢量：背景满铺 108dp、前景透明、单色仅 m；路径与 `icon-master.svg` / `icon-monochrome.svg` 一致。
- `res/mipmap-mdpi` 至 `res/mipmap-xxxhdpi` 的五张 `ic_launcher.png`：替换当前文件，48/72/96/144/192，纸底满铺。
- Manifest：保留 `android:icon`，新增 `android:roundIcon` 指向共用圆形自适应资源；不加权限、Activity 或其他属性。

## 5. 关键状态、边界与风险

| 情形 | 设计边界 / 处理 |
| --- | --- |
| 不同 launcher 的遮罩 | 通过 66dp 安全区与满铺背景适配；官方预览四种形状 + full bleed 为验收基线。实际遮罩由设备决定；未覆盖的 OEM/水滴形等如实记录。 |
| 主题图标 | 仅当用户开启“主题图标”且 launcher 支持时显示；单色 m 必须独立成立。Android 16 QPR 2+ 的自动主题行为不由本设计控制；不把“支持主题图标”写成所有设备必然显示。 |
| `roundIcon` | 可选属性，只有读取它的 launcher 才会使用；共用同一套层。多数 launcher 直接使用自适应遮罩；不承诺所有 launcher 显示圆形。 |
| Legacy | 官方定位为 API 25 及以下；minSdk 26 下作为兼容兜底。五张 PNG 必须重做，不能保留当前透明底旧图标。 |
| 启动器缓存 | 覆盖升级后旧图标可能短暂保留；验证需说明并尝试重启 launcher/重启设备等刷新方式，确认最终显示；不加入应用侧强制刷新逻辑。 |
| 启动画面同色 | 纸底与 `#FAF8EF` 窗口底可能融合；墨色 m 仍可见。保持启动主题；仅验证，若不可接受另报。 |
| 小尺寸 | 48dp 为基准；不宣称更小尺寸下所有细节仍可读。预览板给出 1× 与放大检查；真实密度效果以设备/截图为准。 |
| 已有数据与发布 | 不读写 2048 存档、聊天数据或密钥；不改权限、包名、签名、更新源；发布包不包含设计资产。 |
| 用户最终确认 | 用户（user）已确认最终视觉；主负责人（maintainer）已批准；本 PR 合并后生效。独立复核已通过。 |

**已知未覆盖/待实现验证**

- 尚无真机/模拟器的新图标安装截图、各 launcher 的实际遮罩和主题图标截图；这些属于实现验收，不由设计预览替代。
- 当前没有目标 OEM/水滴形 launcher 的可用证据；实现验收按实际环境记录。
- 启动画面同色风险的实际可接受度待实现时真机/模拟器观察。
- 设计板中的 Noto Sans CJK 标签字体只用于评审，不打包。

## 6. 与 #13、现有架构的一致性

- #13 已批准并合并（设计 PR #15）；本设计不修改其文档、视图、token 或资产。图标沿用 #13 的 paper/ink 色值与词标气质；词标仍是系统无衬线文字，图标 m 是独立原创品牌标记，二者同源不等同。
- 与 #13 的关键区别是承载面：图标由 Android 系统/launcher 渲染，不进入 WebView 界面；因此不新增界面、状态或交互，不改变“对话就是家”的导航与启动行为。
- 不改现有架构边界：Rust 界面、Kotlin 宿主、维护、更新、对话、存储、密钥、权限均不受设计阶段影响；实现阶段仅触及图标资源与 Manifest 图标引用。
- 不新增权限、Activity、依赖、网络目的地、备份规则或启动画面资源；不改变版本规则。无需更新 `docs/product.md`、`docs/architecture.md` 或 README；如实现阶段确有共享文档过时，另行按流程处理。
- 所有图形均为本轮原创。未使用外部品牌、图标库或字体文件；没有把 #13 的词标当作图标资产复用。

## 7. 验收到设计的映射

| Issue #12 验收项 | 设计对应 | 实现/验收落点 |
| --- | --- | --- |
| 新的自适应图标与各密度资源正确显示，常见裁切下无异常边缘/透明边/裁切缺失 | 4.1–4.5：纸底满铺、安全区、前景/背景/单色、五密度、遮罩预览 | 静态检查资源层与安全区；真机/模拟器安装后看桌面/应用列表；记录实际遮罩与密度；对比度与 alpha 检查 |
| 安装或覆盖升级后桌面与应用列表显示新图标；缓存延迟时说明刷新方式并确认最终可见 | 3、5：系统入口、缓存边界、验证方式 | 同签名候选包覆盖升级（保留数据）+ 干净安装；观察桌面/应用列表；必要时重启 launcher/设备并记录；截图 |
| 旧图标或默认图标不再作为入口图标出现 | 4.5：替换现有五张 PNG；4.7：不保留旧资源 | 检查 APK 资源与目录无旧图标；升级后刷新确认；旧图标只在设计文档“现状”对比中作为历史示意 |
| 包名、签名、权限、版本规则不变；发布包无测试/调试资源 | 2.1、4.7、6：实现范围限定 | 对比 Manifest/构建配置；检查发布 APK 不含设计预览、测试资产或测试信任锚；不做发布版本变更 |
| 真机/模拟器桌面/应用列表截图证据；未覆盖 launcher/密度/裁切如实记录；视觉经用户确认 | 3、4.4、5、7：证据边界 | 设计：独立复核已通过，用户最终视觉已确认，主负责人（maintainer）已批准；实现：留存设备、Android 版本、launcher、遮罩、密度、刷新方式与截图 |

### 7.1 实现阶段验证计划

- **静态与资源检查**：解析 adaptive XML；确认背景/前景/单色层均为 108dp；背景满铺、前景及单色层透明；m 在 48–66dp 且落在 66dp 安全区；五张 legacy PNG 尺寸为 48/72/96/144/192；不存在旧 `ic_launcher` 资源；Manifest 只增加共用 `roundIcon`；发布 APK 不含设计预览、测试资产、额外权限或包名/签名/版本规则变化。
- **视觉检查**：用 Android Studio 图标预览或有能力的渲染检查圆形、squircle、圆角方形、方形、full-bleed；检查 48dp 实际大小与放大；检查彩色、单色、round 和启动画面同色风险；与 `icon-system.png`、`icon-crops.png`、`icon-rollout.png` 逐项对照。
- **设备验收**：同签名 release 候选包对 v0.1.4 做覆盖升级（保留数据）并做干净安装；检查桌面、应用列表、设置/应用信息、概览和 Android 12+ 冷启动；在可用的 Android 8 / 12 / 13+ 上分别检查自适应、启动画面、主题图标（开启/关闭）；记录设备、Android 版本、launcher、密度、实际遮罩、刷新方式与截图。
- **缓存与未覆盖**：升级后若旧图标仍在，尝试并记录 launcher 重启、设备重启或清理 launcher 缓存等刷新方式，确认最终可见；无法覆盖的 OEM、水滴形遮罩、launcher 或设备版本如实记录，不用设计预览代替设备证据。
- **回归**：确认应用可构建、安装、启动；现有宿主 smoke 通过；不触碰聊天、维护、更新、存储、密钥、权限及 #13 设计资产。设计阶段没有设备验收记录，不宣称实现已验证。
- **几何核对（设计修订）**：母版中心 `(54,54)`；最远中心线端点为底部 `(35,71)` / `(73,71)`，到中心距离 `√(19²+17²)≈25.495dp`，加半笔宽 `6dp` 得 `31.495dp`，小于安全区半径 `33dp`；拱顶外沿竖向距中心约 `27dp`，拱部外沿的径向最大距离约 `29.9dp`。完整描边外轮廓按中心线遍历加圆头半径核对，均位于 66dp 安全区内。

**设计阶段自查**：文档结构、front matter、原创 SVG/PNG、文件范围、无外部素材、无实现代码、不改 #13；设计阶段不宣称设备验收已通过。

## 8. 设计变更记录

以下按时间记录；初稿与修订行中的“待确认/待批准”描述当时状态，当前批准结论以本表最后一条为准。

| 日期 | 设计 PR | 变更 | 批准 / 说明 |
| --- | --- | --- | --- |
| 2026-12-29 | #19 | 初稿：方向 A「墨色原创 m」；纸底 + 墨色 m；自适应层、单色层、共用圆形、五密度兜底、裁切与小尺寸预览、启动画面风险、验证映射 | 用户已确认方向 A 并授权完整设计；本稿为团队设计选择，最终视觉待用户确认；独立复核与批准尚未完成 |
| 2026-12-29 | #19 | 修订：m 几何从底部 `(33,72)`/`(75,72)` 调整为 `(35,71)`/`(73,71)`，外接范围约 50×50dp；完整描边最远外沿半径约 31.495dp；统一重导母版、单色层、三张视图、legacy 五密度与文档/资产说明 | 按 lead 复核意见修正安全区几何；用户确认方向与范围不变；待独立复核、用户最终视觉确认与 lead 批准 |
| 2026-12-29 | #19 | 记录批准结论：用户（user）确认最终视觉；主负责人（maintainer）批准本设计；独立复核已通过；本 PR 合并后生效 | 批准记录时间 2026-12-29T20:41:56+08:00；不改变几何、范围与资产内容 |
