---
issue: 8
status: approved
design_pr: "#43"
approved_by: [maintainer, user]
approved_at: "2026-12-31T10:44:06+08:00"
---

# #8 流式输出设计：临时投影、完整落盘与可关闭流式

## 1. Issue 链接

- 对应 Issue：[#8 [需求] 支持模型回复流式输出](https://github.com/Jerry2262/mina/issues/8)
- 本文定义模型回复的流式接收、临时显示、完成保存、失败残文、手动重试、重启恢复、非流式兼容、设置开关、限额与无障碍边界。
- 用户已确认方向见 §2.3；其余 SSE 边界、限额、字段/状态实现、视图与文档等属于 §2.4 团队设计选择。
- 本设计以已批准 #13 UI 设计为视觉、组件、无障碍与导航基线，作为独立设计扩展新增 Streaming 状态、未保存流式临时投影与“流式输出”设置；不修改 #13 文档/资产，不预写 #10/#11 的界面。

## 2. 目标与非目标

### 2.1 目标

- 模型服务支持流式输出时，回复内容随接收逐步显示，而不是等完整响应后才出现。
- 等待、流式、完成与失败状态明确；流式期间仍只有一个进行中的请求，输入/发送/设置禁用，离开页面不取消请求。
- 只有正常完成的完整回复才保存为一条助手消息；保存成功后才成为已保存历史；无重复、无截断；截断、内容过滤或异常终止不保存。
- 流式失败/中断时显示明确失败与手动重试；已到达的残文只在进程内临时显示为“未完成/未保存”，不落盘、不进上下文，重试/新消息/进程结束即清除。
- 不支持流式或严格拒绝 `stream:true` 的服务仍可通过关闭流式使用现有非流式方式；不产生自动二次请求。
- 新增“流式输出”设置（默认开启、可关闭）；保存设置不发起请求、不自动重试；不新增权限、后台、通知、自动发送或新网络目的地。
- 无障碍：流式正文不逐字播报；粗粒度状态可读屏感知；无持续动画；#13 的输入禁用、返回层级、更多菜单、设置禁用与手动重试规则保持。

### 2.2 非目标

- 不做“停止生成/取消”按钮或接口；不改 Issue 范围，不另开 Issue。
- 不自动重发、不自动回退、不做预检请求、不因流式失败自动重发非流式请求。
- 不展示或保存 `reasoning_content`（思考强度按 #10 另行设计；思考内容展示不在本单范围）；不加入角色设定（#11）；不并入多会话、长期记忆、工具调用。
- 不改 #13 的视觉体系、token、组件、设置页/顶栏布局基线；不改 #13 文档或资产。
- 不改密钥/源绑定、历史保留、手动重试同一轮、不自动重发的基本规则；不改 README、产品代码、测试、构建与发布。
- 不新增权限、前台服务、后台任务、通知、自动发送或新的网络目的地。

### 2.3 用户已确认方向

用户确认的是方向与范围，不包含具体数值、字段、状态实现或视图细节：

- 中断残文采用进程内临时保留（方案 B）：仅内存“未完成/未保存”投影，不写对话文件、不进上下文；重试/新消息/进程结束即清除；重启只保留已保存消息与 interrupted。
- 默认流式开启，设置中可关闭；保存设置不发起请求。
- 不自动重发、不自动回退、不预检、不二次请求；仅完整回复落盘成功后才进入已保存历史；保存失败沿用现有规则。
- 非流式兼容：`stream:true` 的 HTTP 200 JSON 在同一次请求内按完整回复处理；严格拒绝流式的服务由用户关闭流式后手动重试。
- 排除停止生成/取消；不新增权限、后台、通知、自动发送或新网络目的地；不改密钥/源绑定、历史保留、手动重试基本规则。

### 2.4 团队设计选择（已确认）

以下为本稿提出的技术/界面设计选择，不属于用户确认方向；已随本设计批准，不再作为待选项：

| 事项 | 本稿选择 |
| --- | --- |
| 与 #13 | 以已批准 #13 设计为视觉、组件、无障碍与导航基线；#8 作为独立设计扩展，不修改 #13 文档/资产 |
| SSE 边界 | Kotlin 负责 HTTP/TLS、SSE 帧解析与流式读取；Rust 负责事件 JSON、delta 内容语义、终止与错误分类；新增流式数据回调与终态 |
| 状态与投影 | 新增 `ChatPhase::Streaming`；仅内存临时投影（Streaming/FailedPartial）；不落盘、不进上下文；首段前为 Waiting |
| 完成语义 | 仅正常完成（`finish_reason=stop` 或兼容的完整响应）保存；`length` 为截断失败，`content_filter`/`refusal` 为过滤失败，其余非正常 finish、错误或异常终止失败；`[DONE]` 不覆盖错误；新增固定聊天错误码 `truncated`/`filtered` |
| 限额 | 连接 10s、无数据 90s、总 300s；请求 64 KiB、单帧 64 KiB、最大 data 事件 65,600、累计原始 SSE 20 MiB、最终内容 256 KiB；非流式保持现有 90s/256 KiB |
| 设置字段 | 版本 1 可选字段 `stream_enabled`（设置文件）/`streamEnabled`（桥摘要与保存请求）；默认 true；缺省保留/显式覆盖；沿用现有错误码 |
| 设置页位置 | 基础地址→模型名→API Key→思考强度→流式输出→角色设定（角色保持最后）；#8 只定义流式开关；单页原子保存、不请求、不自动重试 |
| 请求构造 | 统一 Rust 构造：`model`、`messages`（#11 可含首条 system）、`stream`、可选顶层 `reasoning_effort`（#10）；未启用字段省略；流式请求 `Accept: text/event-stream, application/json` |
| 呈现 | 50ms 节流并立即刷新首段/终态；仅当用户位于底部时自动跟随；流式正文不设 live region，单个状态 live region + `aria-busy`；无持续动画 |
| 文档/视图 | 更新产品/架构不变量与进程视图说明；#13 文档/资产不改；不新增视觉体系 |

## 3. 场景、信息架构与交互流程

### 3.1 发送、流式、完成与失败

1. 用户发送或手动重试：控制器先保存用户消息与等待状态（`pending`），再发出一次请求；不新增重复用户消息。
2. `Waiting`：请求进行中；输入、发送、设置入口禁用；“更多”菜单仍可用，“更新与诊断”可达；离开页面请求继续。
3. 首段内容到达：进入 `Streaming`，在内存临时投影中显示未保存的助手内容；后续增量只更新投影，不写对话文件、不作为上下文。
4. 正常完成（`finish_reason=stop` 或兼容的完整响应）：完整内容一次性作为唯一助手消息追加并原子保存；保存成功后才显示为已保存回复并回到 `Ready`；保存失败按 `storage` 失败，不把内容伪装成已保存。
5. 失败/中断（含截断、内容过滤、流内错误、资源不足、异常终止）：保留用户消息；截断/网络等失败下已到达的残文进入内存“未完成/未保存”状态（无残文则只有失败）；内容过滤不展示残文；显示失败与“重试”；不自动重发。
6. 手动重试：清除残文，复用同一用户消息，写入新的 `pending` 与尝试编号，使用当前配置与当前流式设置；旧尝试的迟到事件/结果仍被丢弃。
7. 新消息：清除残文，替换旧失败轮次；旧失败用户消息保留在本机历史，但不进入后续上下文。
8. 进程结束/重启：残文丢失；`pending` 转为 `failed + interrupted`；已保存消息保留；显示“上次发送未完成”与手动重试；不自动发送。

### 3.2 设置页“流式输出”开关

- 位置：设置页“基础地址 → 模型名 → API Key → 思考强度 → 流式输出 → 角色设定”（角色设定保持最后）；本单只定义“流式输出”，不定义思考强度/角色设定控件。
- 默认开启；已有配置缺少字段时按开启处理；关闭后新发送和手动重试使用 `stream:false`，其余请求结构保持不变。
- 辅助说明统一为“开启后逐步显示回复，关闭后一次显示完整回复。”，不使用“SSE/非流式/请求”等技术术语。
- 保存与三项配置一起单页原子保存；保存不发起模型请求、不自动重发/重试；保存失败保留旧值。
- 流式失败后用户可关闭开关并手动重试同一轮；这是用户显式操作，不产生自动二次请求。
- 设置页使用 #13 的输入/开关/按钮/提示组件与 token；API Key 仍不回显，其他设置规则不变。

### 3.3 离开页面、后台与进程结束

- 离开对话页只隐藏页面；请求与流式接收继续；返回时按真实状态显示等待、流式、完成或失败。
- 切后台且进程存活时继续；没有通知或前台服务；系统回收进程按进程结束处理。
- 进程结束/重启后不自动重发；已保存消息、失败轮次与重试入口保留；流式残文不保留。

### 3.4 非流式兼容

- 流式开启时发送 `stream:true`。若服务返回 HTTP 200 且正文是完整 JSON chat completion（忽略 `stream` 或不支持 SSE），同一次请求按现有完整响应解析并保存；不进入 `Streaming`，不重发。
- 若服务返回 HTTP 200 SSE，按 SSE 处理。
- 若服务严格拒绝 `stream:true`（4xx/5xx、非 JSON、无法识别等），显示固定失败；不做自动回退或二次请求。用户关闭“流式输出”后手动重试同一轮，使用 `stream:false` 与现有非流式路径。
- `stream:false` 请求按现有规则只接受完整 JSON；不自动探测服务能力、不预检。

## 4. 界面或结构视图

### 4.1 流式生命周期与临时投影

![流式生命周期：等待、流式、失败残文与完成保存](assets/issue-8-streaming-output/lifecycle.png)

*可编辑源：[lifecycle.svg](assets/issue-8-streaming-output/lifecycle.svg)。*

```mermaid
flowchart TD
    A["发送 / 手动重试"] --> B["保存用户消息与等待状态"]
    B --> C["Waiting：请求中，输入与设置禁用"]
    C --> Q{"响应结果"}
    Q -->|"首段"| D["Streaming：未保存临时投影"]
    Q -->|"完整响应"| E["完整回复保存成功"]
    Q -->|"失败 / 中断"| G["Failed：已保存用户消息 + 重试"]
    D -->|"完整终止"| E
    D -->|"失败 / 中断"| F["Failed：未保存残文仅内存 + 重试"]
    F -->|"重试，清残文"| B
    G -->|"重试"| B
    F -->|"新消息，清残文"| A
    G -->|"新消息"| A
    D -.->|"进程结束"| H["重启：只保留已保存消息 + interrupted"]
    C -.->|"进程结束"| H
    F -.->|"进程结束"| H
    H -->|"手动重试"| B
    E --> I["Ready：完整助手消息进入本机历史"]
```

### 4.2 请求、SSE 与状态真源边界

![请求与 SSE 边界：Kotlin 传输、Rust 语义、临时投影与已保存历史](assets/issue-8-streaming-output/boundary.png)

*可编辑源：[boundary.svg](assets/issue-8-streaming-output/boundary.svg)。*

```mermaid
sequenceDiagram
    participant UI as 对话页
    participant C as 控制器（临时投影）
    participant R as Rust 协议
    participant K as Kotlin 传输
    participant M as 模型服务
    UI->>C: 发送 / 重试
    C->>C: 先保存用户消息与 pending
    C->>K: send(attemptId, endpoint, body)
    K->>M: HTTPS POST（stream:true）
    M-->>K: HTTP 200 SSE 或 JSON
    alt SSE
        M-->>K: data: {...}
        K->>R: nativeOnStreamData(attemptId, data)
        R->>C: 累积临时投影
        C-->>UI: 节流快照（Streaming）
        M-->>K: data: [DONE] / 关闭
        K->>R: nativeOnResult(attemptId, ok)
        R->>C: 完整内容
        C->>C: 保存完整助手消息（成功后才入历史）
        C-->>UI: Ready
    else 200 JSON（非流式兼容）
        K->>R: nativeOnResult(attemptId, body)
        R->>C: 完整内容
        C->>C: 保存完整助手消息
        C-->>UI: Ready
    else 失败 / 断连 / 超时
        K->>R: nativeOnResult(attemptId, error)
        R->>C: 失败（残文仅内存）
        C-->>UI: Failed + 重试
    end
```

### 4.3 流式/残文界面高保真与无障碍

![流式与残文状态：正在回复、中断有残文/未保存](assets/issue-8-streaming-output/screens-streaming-partial.png)

*可编辑源：[screens-streaming-partial.svg](assets/issue-8-streaming-output/screens-streaming-partial.svg)。复用 #13 的顶栏、气泡、输入区、状态块、按钮与 token；不修改 #13 资产。*

| 状态 | 界面 | 输入 / 设置 | 读屏与动效 |
| --- | --- | --- | --- |
| Waiting | 已保存消息 + “正在等待回复…” | 输入、发送、设置禁用；“更多”可用 | 单个状态 live region 播报等待；消息区 `aria-busy=true` |
| Streaming | 已保存消息 + 未保存助手气泡 + 静态“正在回复…” | 输入、发送、设置禁用；“更多”可用 | 流式正文不设为 live region；仅进入流式时播报粗粒度状态；`aria-busy=true`；无持续动画、不抢焦点 |
| Failed（有残文） | 已保存消息 + “未完成/未保存”残文 + 失败面板 + “重试”（内容过滤不显示残文） | 输入恢复；设置可用；无等待请求 | 失败状态播报；残文不播报；`aria-busy=false` |
| Failed（无残文） | 已保存消息 + 失败面板 + “重试” | 输入恢复；设置可用 | 失败状态播报；`aria-busy=false` |
| Ready | 已保存消息；流式临时投影已转为正式消息 | 输入、设置可用 | `aria-busy=false`；完成状态可播报 |

- 流式正文不做 live region，避免逐字/逐块轰炸；单个状态 live region 只播报“等待→正在回复→完成/失败”等粗粒度状态。消息区用 `aria-busy` 表示处理中，完成后解除；不抢焦点。
- 无持续动画；等待/流式使用静态文字，不用动画或闪烁传达状态；遵循系统“移除动画”偏好。
- 长消息、200% 系统字体、320dp 小屏、IME 与小键盘行为沿用 #13；气泡可滚动、不截断；残文与失败面板不遮挡输入区。
- 滚动：沿用 #13 的消息列表；流式期间仅当用户位于底部时跟随最新内容，用户上滚后不强制拉回；完成后不强制跳回；不新增“回到底部”控件。
- 残文用文字标明“未完成/未保存”，不只靠颜色；它与已保存助手气泡在语义上分开（未保存投影不进入对话历史/读屏日志）。
- 残文样式：气泡使用 #13 `outline-strong`（#9E8A77，surface 上约 3.25:1）虚线描边；未保存徽标使用 #13 `warning-container`（#FBF0DD）与 `warning`（#8A5A1F，约 5.22:1）文字“未完成 · 未保存”。虚线、徽标与文字共同表达未保存/中断，不只靠颜色；不新增未定义色值或 token。

### 4.4 设置页扩展

![流式输出设置项：开启（默认）与关闭状态](assets/issue-8-streaming-output/settings-streaming-toggle.png)

*可编辑源：[settings-streaming-toggle.svg](assets/issue-8-streaming-output/settings-streaming-toggle.svg)。该元素使用 #13 语义 token；供 #11 设计整合完整设置页时复用，不重复定义规范。*

- 在 #13 设置页的三项字段之后，按共享顺序加入“思考强度”（#10）、“流式输出”（#8）、“角色设定”（#11）；#8 只定义“流式输出”开关及其说明，不定义其他两单控件。
- “流式输出”默认开启；关闭时后续请求使用 `stream:false`；辅助说明统一为“开启后逐步显示回复，关闭后一次显示完整回复。”；保存不发起请求、不自动重发/重试。控件使用 #13 的开关/输入与提示组件、token 与无障碍标签；API Key 仍不回显。

## 5. 关键状态与边界

### 5.1 数据与状态真源

- 已保存消息与 `turn` 仍以 `conversation.v1.json` 为唯一真源；流式临时内容只存在控制器内存投影中，不写入对话文件、不进入 `messages`、不参与上下文选择。
- 完成保存：仅当正常完成（`finish_reason=stop` 或兼容的完整响应）且无流内/协议/传输错误时，控制器将完整拼接内容作为唯一助手消息追加、清除 `turn`、原子保存；保存成功后才把临时投影转为已保存消息。重复终态、旧尝试事件与重复回调都按尝试编号丢弃。
- 失败保存：流式失败先保留已保存的用户消息，`turn` 记为 `failed + 固定错误码`；残文留在内存，不改变对话文件；失败状态写回失败时沿用现有“界面按失败显示、下次读取纠正”规则。
- 最终保存失败：沿用现有规则，不把回复显示为已保存；流式临时投影清除，`turn` 记为 `storage`；重试会重新请求。
- 重启：读取到 `pending` 转为 `failed + interrupted`，已保存消息保留，流式残文不存在；不自动发送；手动重试复用同一用户消息。

### 5.2 流式投影、残文与重试

- 临时投影字段（概念）：`attempt_id`、累计文本、状态（Streaming/FailedPartial）；只在控制器与快照中存在，不序列化到对话文件。
- 失败/中断且已有内容：投影转为 FailedPartial，界面标“未完成/未保存”，保留失败原因与“重试”；不保存、不进入上下文。内容过滤（`content_filter`/`refusal`）不展示残文；失败/中断且无内容：只有失败面板。
- 重试：清空投影；复用同一用户消息；新的 `attempt_id`；写入 `pending` 后使用当前配置与当前流式设置再发；旧尝试迟到事件/结果丢弃；不重复用户消息、不重复请求。
- 新消息：清空投影；写入新用户消息与 `pending`；旧失败用户消息留在本机，但不进入后续上下文。
- 进程结束：投影消失；重启只显示已保存消息与 interrupted；用户可手动重试。
- 离开页面/切后台：进程存活时请求与投影继续；返回显示真实状态；没有通知。
- 设置变更：保存设置不触发请求、不清空残文；重试使用当前配置/当前流式设置；不自动重发。
- 增量渲染：控制器按事件顺序累积全部内容；快照以不超过约 50ms 的间隔合并刷新，首段与终态立即刷新；节流只影响显示频率，不丢失最终内容。

### 5.3 SSE 协议与错误边界

**请求**

- 流式开启：`stream:true`；流式关闭：`stream:false`。只访问已保存的基础地址追加 `/chat/completions`，HTTPS，不新增目的地。
- 请求体统一由 Rust 构造：`model`、`messages`（#11 可含首条 system）、`stream`、可选顶层 `reasoning_effort`（#10）；不发送 `stream_options`、工具、系统提示（#11 角色除外）、`temperature`、`max_tokens`、元数据或额外应用字段。所有可选字段未启用时保持现有请求结构。
- 流式请求 `Accept: text/event-stream, application/json`；非流式 `Accept: application/json`；`Authorization` 由 Kotlin 在核对目标地址后添加；请求体上限 64 KiB 不变。

**响应识别与帧解析**

- HTTP 非 200：沿用现有状态映射与固定错误码；不读取错误正文、不产生残文、不自动回退。
- HTTP 200 JSON（即使请求了 `stream:true`）：同一次请求按同一完成分类解析；不进入 Streaming；不产生第二请求；`finish_reason`/`refusal`/顶层 `error` 按本节完成表处理，`length` 内容仅作未保存残文，`content_filter`/`refusal` 不展示。
- HTTP 200 SSE：Kotlin 传输负责帧解析与增量读取；Rust 负责事件 JSON 与内容语义。
- SSE 帧：支持 LF/CRLF；空行分隔事件；`data:` 行累积（多行以换行连接）；`:` 注释/keep-alive 忽略；`event:`/`id:`/`retry:` 等字段不改变内容语义；`[DONE]` 为终止；UTF-8 使用增量读取；`[DONE]` 后停止读取并关闭连接；无 `[DONE]` 时读到干净 EOF。Kotlin 不解析事件 JSON、不显示/保存内容、不写日志。
- Rust 事件 JSON：只取 `choices[0].delta.content`（字符串，可缺省/为空）；按到达顺序拼接；`finish_reason` 记录为终止信息；`usage`、未知字段、`role`-only、usage-only、reasoning-only 空内容增量忽略；`reasoning_content`/`message.reasoning_content` 忽略，不当作 content、不显示、不保存、不写日志；`delta`/`message` 的非空 `refusal` 记录为内容过滤；content 非字符串/事件 JSON 非法 → `invalid_response`；流内 `error` 对象 → `server`（固定文案，不显示原文）；不支持 content 数组、工具调用或旧式 `text`。
- 终止信号：SSE 为 `[DONE]`，或收到 `finish_reason` 后干净 EOF；200 JSON 以完整读取响应体为终止。SSE 干净 EOF 前既无 `[DONE]` 又无 `finish_reason` → `network` 失败、不保存。
- 任何已发生的流内/协议/传输错误优先于后续 `[DONE]`、`finish_reason` 或更多内容；`[DONE]` 不得把错误、截断或过滤变成成功。流内错误/异常终止均不自动重试；错误码写入 `turn`，界面只显示固定文案。

**完成、截断、过滤与错误优先级**

SSE、`stream:true` 的 200 JSON 与 `stream:false` 的 JSON 共用同一完成分类；只有“正常完成”才保存为已保存历史：

| 结果 | 判定 | 保存/展示 | 固定错误码与文案 |
| --- | --- | --- | --- |
| 正常完成 | 无流内/协议/传输错误；`finish_reason=stop`，或兼容情况：无 `finish_reason` 且 SSE 收到 `[DONE]`/完整 200 JSON；最终 content 非空 | 保存唯一助手消息，清除临时投影 | — |
| 截断 | `finish_reason=length` | 不保存；已有 content 仅作未保存残文（内存），不进入上下文 | `truncated`：回复达到长度上限，未保存，请重试 |
| 内容过滤 | `finish_reason=content_filter`，或 `delta`/`message` 出现非空 `refusal` | 不保存；不展示 content（残文丢弃） | `filtered`：回复被内容过滤拦截，未保存 |
| 资源不足/中断 | `finish_reason=insufficient_system_resource`/`aborted` | 不保存；已有 content 可作未保存残文 | `server`（沿用固定文案） |
| 工具调用/未知 finish | `finish_reason=tool_calls` 或未知/冲突值 | 不保存；已有 content 可作未保存残文 | `invalid_response` |
| 流内/协议错误 | 流内 `error` 对象、事件 JSON 非法、content 非字符串、`finish_reason` 后出现非空 content | 不保存；已有 content 可作未保存残文（内容过滤除外） | `server`/`invalid_response` |
| 传输/超时/未正常终止 | 网络/超时；SSE 无终止；200 JSON 解析失败或 content 空/全空白 | 不保存；已有 content 可作未保存残文 | `network`/`timeout`/`invalid_response` |

- 正常完成但最终 content 为空/全空白 → `invalid_response`，不保存。
- `finish_reason=stop` 后出现非空 content、重复/冲突 finish_reason 或后续错误 → `invalid_response`/对应错误，不保存。
- 内容过滤（`content_filter`/`refusal`）不展示残文；200 JSON 顶层 `error` 也不展示其响应内容；其他失败/截断按 §5.2 保留未保存残文。
- 200 JSON 顶层 `error` 对象 → `server`，不保存、不展示；200 JSON 的 `finish_reason`/`refusal` 与 SSE 同表处理；`length` 的内容也仅作未保存残文展示。
- `truncated`、`filtered` 为新增的固定聊天错误码（不属于设置共享错误码）；界面使用固定文案，不显示服务端正文。

**非流式兼容与避免重复请求**

- `stream:true` 的 200 JSON 在同一请求内接受；不重发。
- 严格拒绝 `stream:true` 的服务显示失败；用户关闭“流式输出”后手动重试使用 `stream:false`；不做自动回退、预检、探测或二次请求。
- `stream:false` 时若收到 SSE，按 `invalid_response` 处理；不自动改发流式。

**传输/JNI 契约**

- Kotlin `ChatBridge.send(attemptId, endpointUrl, requestBody)` 仍是唯一发送入口；传输层按响应决定走完整 JSON 或 SSE。非 SSE 200 JSON 继续用现有 `nativeOnResult(attemptId, {ok:true,body})`；SSE 的每个 data 负载经新增 `nativeOnStreamData(attemptId, data)` 转发，终止/错误经 `nativeOnResult(attemptId, resultJson)` 恰好一次回调。
- Rust 侧只接受当前等待尝试的流式数据/终态；旧尝试、重复终态与终止后的数据丢弃；回调只入队，不阻塞、不碰界面、不回调 Kotlin。流式与非流式都只传 JSON 字符串与尝试编号，已保存密钥不进入 Rust。
- 设置摘要与保存请求增加 `streamEnabled`（见 §5.5）；`saveSettings` 不读取/修改对话、不触发发送；请求体仍由 Rust 统一构造。

### 5.4 流式响应流量、缓存与超时

**量化依据**（[DeepSeek 官方 Chat Completions API 文档](https://api-docs.deepseek.com/api/create-chat-completion)，2026-12-29 访问）：

- 官方流式示例的 SSE 内容帧（含 `data: ` 与空行）约 290 B，role-only 帧约 304 B，最终 usage 帧约 444 B，`[DONE]` 14 B；每帧重复 `id`、`object`、`created`、`model`、`system_fingerprint`、`choices`、`logprobs`、`usage` 等字段，按示例计算固定元数据约 283 B/帧。
- 文档默认 `max_tokens`：非思考 8K、思考 64K、`reasoning_effort=max` 128K；`thinking` 省略时默认开启；当前请求未设置 `thinking`，官方 Flash 默认可能先产生 `reasoning_content`。`reasoning_content` 被忽略且不存储，但其字节仍计入网络流量。
- 示例按一 token/词一个 data 帧发送。按最坏“一 token 一帧”估算：64K token = 65,536 帧 × 约 304 B ≈ 19.0 MiB（加最终 usage/控制帧仍约 19.0 MiB），取 20 MiB 为累计原始 SSE 字节上限；典型短回复（11 个内容帧 + role/final/[DONE]）约 3.9 KiB。128K token（max effort）按同口径约 38 MiB/131,072 帧，超出本设计预算；#10 若启用更高 effort 需重新评估。

| 项 | 值 | 依据 |
| --- | --- | --- |
| 连接超时 | 10 秒 | 沿用现有非流式连接超时 |
| 无数据 idle | 90 秒 | 沿用现有 90 秒等待上限，作为流式无数据/无事件超时；收到数据只重置 idle，不重置总时限 |
| 流式总时限 | 300 秒 | 长回复硬上限；与 20 MiB 原始流量上限、90 秒 idle 同时生效；超时按失败、不保存截断内容 |
| 非流式总时限 | 90 秒 | 不变 |
| 请求体 | 64 KiB | 不变 |
| 单帧/单事件 | 64 KiB（UTF-8 字节） | 官方典型帧约 290–444 B 的约 200 倍；限制单次 JSON 解析/行缓冲；超限按 `too_large` 失败，不保存 |
| 最大 data 事件数 | 65,600/流 | 按官方默认思考 64K token 最坏一 token 一帧 + 角色/终止/usage 控制帧推导；超限按 `too_large` 失败 |
| 累计原始 SSE 字节 | 20 MiB | 按官方默认思考 64K token 最坏一 token 一帧、约 304 B/帧推导（约 19.0 MiB + 余量）；包含元数据、`reasoning_content`、usage、注释等所有响应体字节；超限按 `too_large` 失败 |
| 最终助手内容 | 256 KiB（UTF-8 字节） | 沿用现有响应体上限；只累计并保存 content；`reasoning_content` 忽略且不存储；超限按 `too_large` 失败 |
| 非流式响应体 | 256 KiB | 不变；包含整个 JSON（含 reasoning_content/元数据），长思考可能先于流式失败 |

- **内存/缓存边界**：Kotlin 不整段缓存原始 SSE；单行/单事件缓冲不超过 64 KiB，按字节与事件计数；Rust 只累计最终 content（≤256 KiB），`reasoning_content`、usage、元数据与未知字段丢弃且不写日志。20 MiB 是网络/解析预算，不是内存缓存；不存在无界缓存。
- **与 64 KiB/256 KiB 的关系**：请求体 64 KiB 不变；非流式 256 KiB 响应体不变；流式将“网络原始流量”和“最终保存内容”分开约束——原始流量含逐帧元数据与思考内容，故上限为 20 MiB；最终内容仍为 256 KiB，与非流式保存内容上限一致。
- 超时/超限：关闭/断开连接，按固定错误失败，不自动重发、不保存截断内容；若已有残文，按 §5.2 作为未保存残文显示（内存）；内容过滤仍不展示残文。
- 验收：主机/Kotlin 测试覆盖单帧 >64 KiB、事件数 >65,600、累计原始字节 >20 MiB、内容 >256 KiB 的失败与不保存；假服务覆盖官方典型帧、长 `reasoning_content` 先于短 content（预算内成功，且 reasoning 不展示/不保存/不记日志）、超限失败；非流式 256 KiB 边界保持；128K max effort 超出本预算作为已知边界记录，由 #10 重新评估。

### 5.5 设置字段、摘要与保存契约

- 设置文件（版本 1，可选字段）：明文增加 `stream_enabled`（布尔）；缺字段默认 `true`；不升版本、不改信封版本/加密/AAD。现有配置可读并默认开启。
- 桥摘要 `settingsSummary`：`state=ok` 时增加 `streamEnabled`；`missing`/`unreadable` 只含 `state`；不新增密钥/尾号。
- `saveSettings` 请求：增加可选 `streamEnabled`；缺省时已有可读配置保留当前值，新配置/缺失/不可读取默认 `true`；显式布尔覆盖保存；类型非法返回 `invalid`。错误码沿用 `invalid`/`key_required`/`storage`，不新增共享错误码。
- 单页原子保存；保存不发起请求、不自动重发/重试；保存失败保留旧值；开关只影响后续发送和手动重试。
- 与 #10/#11：共享设置页顺序为 基础地址→模型名→API Key→思考强度→流式输出→角色设定；`reasoning_effort`、角色字段按各自设计作为版本 1 可选字段；三者未启用时保持现有请求结构；流式、非流式与手动重试都使用当前角色/思考字段，角色/思考不写入对话历史。

### 5.6 无障碍与呈现边界

- 流式正文不做 live region；单个状态 live region 仅播报粗粒度状态（等待、正在回复、完成、失败可重试）；消息区 `aria-busy` 在等待/流式期间为真、终止后解除；不抢焦点。
- 无持续动画；静态状态文字；残文以文字标“未完成/未保存”并使用 #13 `outline-strong` 虚线与 `warning` 文字徽标；不只靠颜色；读屏可手动阅读正文。
- 长消息、小屏、字体放大、IME、软键盘沿用 #13；设置开关有可读标签与状态；不新增权限、后台、通知或自动发送。

## 6. 与现有架构的一致性与影响

### 6.1 不变量与产品边界更新

- `docs/architecture.md`：把“回复保存成功后才显示”改为“等待/流式期间只显示未保存临时投影；正常完成且保存成功后才成为已保存历史；截断、内容过滤、工具调用、资源不足、流内错误或异常终止不保存，不自动重发”；补充“流式默认开启、可关闭；不自动回退/预检/二次请求；流式响应按单帧、事件数、累计流量与最终内容分别限额，原始流与思考内容不落盘；超时/超限按失败，不保存截断内容”。
- `docs/product.md`：将流式输出从“首版范围之外”的未设计项移出，增加“流式输出（首版之后的独立增强，设计见 #8）”说明：默认开启、可关闭、残文临时、不自动重发/回退、不含停止生成；只有正常完成的回复保存为历史，截断/过滤/异常终止不保存，被过滤内容不展示；首版范围其余不变。
- `docs/architecture/process.drawio.png`：更新进程视图的说明与流式扩展注记，保留非流式主流程并标明临时投影/保存成功才入历史；逻辑/开发视图的组件边界不变（Kotlin 传输与 Rust 协议内部增加流式职责），不重写 #13 资产。

### 6.2 实现影响面（供后续实现 PR）

- Rust：`protocol` 增加流式事件 JSON 解析、内容拼接与 256 KiB 内容上限、完成/截断/过滤分类与错误优先级、`refusal`/finish_reason 处理；`controller`/`ChatSnapshot` 增加 Streaming 与临时投影、残文/重试/重启规则；`conversation`/`store` 不增加残文持久化字段；请求构造增加 `stream` 与 #10/#11 可选字段。
- Kotlin：`ChatTransport` 增加 SSE 帧解析、JSON/SSE 检测、流式读取、idle/总时限、64 KiB 单帧、65,600 事件、20 MiB 原始字节上限、单终态；`ChatBridge`/JNI 增加流式数据回调与终态；`ChatSettingsStore` 增加 `stream_enabled` 可选字段与摘要/保存契约；密钥、源校验、授权头与日志边界不变。
- UI：在 #13 的对话页与设置页上扩展 Streaming/Failed 残文状态与“流式输出”开关；输入/设置禁用、更多菜单、返回层级、草稿、IME、无障碍原则保持；不改 #13 文档/资产，不新增视觉体系。
- 不新增权限、Activity、服务、通知、网络目的地或自动发送；不改变密钥/源绑定、历史保留、手动重试基本规则。

### 6.3 风险与未覆盖

- 真实服务 SSE 差异：`event:`、keep-alive、多行 data、无 `[DONE]`、finish_reason 后是否关闭、usage-only、流内 error、非 SSE 200 JSON、严格拒绝 `stream` 的 4xx；`finish_reason` 可能为 `length`/`content_filter`/`tool_calls`/`insufficient_system_resource`/`aborted`，`refusal` 字段可能伴随内容返回；真实模型兼容性与体验由用户另行确认。
- 长流式回复与 90s/256KiB 的旧边界、流式 300s/20MiB/65,600 事件/64KiB 单帧/256KiB 内容的新边界；官方默认思考模式 64K token 最坏一 token/帧约 19.0 MiB，128K max effort 约 38 MiB 超出本预算（#10 需重评）；非流式 256KiB 响应体仍包含 reasoning_content/元数据，长思考可能先失败；`HttpsURLConnection` 增量读取/断开、JNI 回调顺序/背压/单终态、WebView 高频重渲染/滚动/IME/读屏性能。
- 进程结束丢失残文（设计边界）；截断/过滤/异常终止的保存与残文规则；最终保存失败与残文清除；#10 高思考强度长响应与 #8 限额的相互作用；#10/#11 共享设置字段/请求体的并行实现协调。
- 不含停止生成；严格非流式服务需要用户关闭流式后手动重试；不自动探测/回退。

## 7. 验收到设计的映射

### 7.1 映射表

| Issue #8 验收 | 设计落点 | 验证落点 |
| --- | --- | --- |
| 支持流式时逐步显示，不整段一次出现 | §3.1、§4.1、§4.2、§5.2、§5.3；首段进入 Streaming，增量投影节流 | 假服务延迟分块 + 设备自动化在终态前观察到首段/增量；Rust/Kotlin 状态测试 |
| 最终保存完整、无重复/截断；离开或重开仍可见 | §3.1、§5.1、§5.3、§5.4；仅正常完成单条保存，重复/旧事件丢弃，截断/过滤/异常/超时/超限不保存 | 主机测试、设备自动化核对对话文件恰好一条助手消息与完整内容、离开/返回/重启可见 |
| 只有正常完成入历史；截断/过滤/异常终止不保存，被过滤内容不展示 | §5.3 完成分类表；`length`→`truncated`、`content_filter`/`refusal`→`filtered`、其他非 stop/错误→失败；`[DONE]` 不覆盖错误；SSE 与 200 JSON 同分类 | 主机/JVM 覆盖 finish_reason/refusal/流内 error 后 `[DONE]`/无终止/200 JSON 兼容路径；假服务与设备断言不保存、不展示过滤内容、残文规则 |
| 流式失败/中断显示明确状态，可手动重试，不自动重发 | §3.1、§4.3、§5.2；Failed + 残文/重试；不自动重试/回退 | 假服务中途断连/流内错误/超时；设备自动化确认失败状态、重试复用用户消息、请求计数不自动增加 |
| 不支持流式的服务仍可正常对话 | §3.2、§3.4、§5.3；200 JSON 同请求兼容；关闭流式后 `stream:false` 手动重试 | 假服务 200 JSON 与严格 4xx 场景；设备自动化关闭开关后重试；请求计数断言无自动二次请求 |
| 假服务与设备自动化复验增量/保存/失败重试；真实模型另行确认 | §7.2、§7.3 | 本地 HTTPS 假服务 SSE + 专用 AVD；真实 DeepSeek/其他服务由用户确认 |
| 设置开关、无障碍、无新权限/后台/通知/自动发送 | §3.2、§4.3、§4.4、§5.5、§5.6、§6.2 | 设置保存/回读、开关关闭请求、读屏 live region/aria-busy、Manifest/网络配置核对 |
| 流式/残文界面与设置控件（用户最终确认） | §4.3 高保真、§4.4 控件元素、§3.2 统一文案 | 用户确认“正在回复”“中断有残文/未保存”与设置控件；#11 组合预览复用 |
| 流式响应有界、不缓存原始流/思考内容 | §5.4 量化与限额、§6.2 | 主机/JVM 注入限额测试；假服务典型帧/长 reasoning_content/单帧/事件/流量/内容超限；非流式 256 KiB 边界保持 |

### 7.2 主机与 JVM 验证要点

- Rust 主机：SSE 事件 JSON、delta 拼接、空 content 增量、`reasoning_content` 忽略、finish_reason/usage/未知事件、`refusal`、`length`/`content_filter`/`tool_calls`/`insufficient_system_resource`/`aborted`、流内 error 后 `[DONE]` 不覆盖、`[DONE]`/EOF/异常终止、非 SSE JSON、HTTP 错误映射、请求体组合（stream、#10/#11 可选字段）、控制器 Waiting/Streaming/Ready/Failed、临时投影/残文/重试/新消息/重启、单终态与旧 attempt 丢弃、正常完成才入历史、截断/过滤/错误不保存、保存失败不显示。
- Kotlin JVM：SSE 帧（CRLF/LF、注释、多行 data、`[DONE]`、UTF-8 跨块）、JSON/SSE 检测、增量读取、超时/单帧 64 KiB/事件数 65,600/累计 20 MiB/内容 256 KiB/单终态/断连、无日志/密钥、设置字段与摘要契约。

### 7.3 设备与真实模型验证

- 本地 HTTPS 假服务新增 SSE：延迟分块（先出首段后完成）、role-only/usage-only/reasoning-only/未知/注释事件、UTF-8 跨块、无 `[DONE]`/finish_reason、流内错误、中途断连、4xx/5xx、200 JSON 兼容、关闭流式后的 `stream:false`；完成语义覆盖 `length`/`content_filter`/`refusal`/`tool_calls`/`insufficient_system_resource`/`aborted`、流内 error 后 `[DONE]`、200 JSON 的 finish_reason/refusal/顶层 error、无终止；流量边界覆盖官方典型帧、长 `reasoning_content` 先于短 content、单帧 >64 KiB、事件数 >65,600、累计 >20 MiB、内容 >256 KiB；断言请求次数（无自动二次请求）、`Authorization`/model/消息、最终内容完整无重复/截断、截断/过滤/错误不保存、过滤内容不展示。
- 专用自动化 AVD（debug 包 + 假服务）：首段早于终态、完成落盘/离开返回/重开可见、杀进程后 interrupted 不自动重发、失败后手动重试不重复用户消息、配置切换后重试使用当前模型/Key/流式设置、关闭流式后非流式重试、无障碍 live region/`aria-busy`/无逐字播报、滚动/IME、无新权限/后台/通知；核对“正在回复”“中断有残文/未保存”高保真与设置控件；旧 2048 存档不变。
- 真实 DeepSeek 或其他供应商的流式兼容性、`reasoning_content` 行为与长响应体验由用户另行确认；最终视觉、交互与设置开关已由用户确认；假服务通过不得写成真实模型已验证。

## 8. 设计变更记录

| 日期 | 设计 PR | 变更 | 批准 / 说明 |
| --- | --- | --- | --- |
| 2026-12-29 | #18 | 初稿：按 §2.3 用户确认方向与 §2.4 团队设计选择形成；扩展 #13 状态基线；同步产品/架构边界与进程视图说明 | 用户已确认方向；团队设计选择经独立复核、lead 批准与用户最终确认；本 PR 合并后生效 |
| 2026-12-29 | #18 | 按 lead 合并前意见修订：区分正常完成/截断/过滤/异常终止与 `[DONE]` 错误优先级，SSE 与 200 JSON 同分类；基于官方 Flash 流式帧与默认思考上限量化单帧/事件数/累计流量/内容边界；新增“正在回复”“中断有残文/未保存”高保真与统一设置文案“开启后逐步显示回复，关闭后一次显示完整回复。”；同步验收与共享文档 | chat-review 按最新 head 复核通过（无阻断项）；后续批准与最终确认见批准行 |
| 2026-12-29 | #18 | 按 chat-review 非阻断建议：残文气泡描边改用 #13 `outline-strong` 虚线，未保存徽标使用 #13 `warning-container`/`warning` 文字；不新增色值/token；同步高保真与资产说明 | chat-review 增量确认通过；后续批准与最终确认见批准行 |
| 2026-12-29 | #18 | 用户确认最终视觉、交互与设置开关；主负责人（maintainer）批准设计；front matter 更新为 approved | 用户（user）与主负责人（maintainer）于 2026-12-29T20:42:47+08:00 完成最终确认/批准；本 PR 合并后生效 |
| 2026-12-31 | #43 | [#29](issue-29-roles.md) §3–6 拟更新 §3、§4.4、§5 的页面与设置契约：流式为应用级开关，随设置迁移到 v2；等待与残文归原角色。 | 评审中，合并前沿用 #18。 |
| 2026-12-31 | #43 | 批准记录：用户已确认默认角色承接旧单线、等待中切换与原角色归属、单次发送及分级清除方向，日常交互与工程细节授权主负责人决策；独立 Agent memory-review 复核无阻断（非 GitHub 审批）；[主负责人批准 983dbfd 设计](https://github.com/Jerry2262/mina/pull/43#issuecomment-8242142928)。 | 设计 PR #43 记录批准结论，front matter 恢复为 `approved`、`design_pr: "#43"`、`approved_by: [maintainer, user]`、`approved_at: "2026-12-31T10:44:06+08:00"`；待 #27 实现完成集成后合并生效。 |
