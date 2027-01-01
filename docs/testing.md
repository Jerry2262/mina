# 验证与验收

模拟器端到端验收受单台自动化 AVD、构建、启机与 UI 自动化等待的约束，重复整套回归成本高，因此集中在正式发版候选阶段统一安排，不在每个特性开发时运行完整设备套件。开发阶段以主机 Rust、JVM 单元、契约等快速测试和独立复核为主；新增核心不变量必须有快速自动化覆盖；只有风险确实只能在 Android 环境验证时才保留最小定向设备检查。

发版候选阶段对同一冻结 APK 集中执行涵盖基线与本次变更的必要发布包端到端，调试包验收同阶段按需单列；修复后只重跑受影响路径。未执行或未覆盖不得写成通过，关键验收未齐保持 Issue 开放并可用 `Refs #N` 分步合入；相同源码或产物的证据可复用；未获发版授权时不为测试启动发布流程。端到端或设备验证发现的问题应优先补到能稳定复现的最低成本层（单元、集成、契约等）；确实只能稳定在设备层复现时保留最小设备回归，避免只保留高成本回归。

下图按改动风险给出验收分层；图示表示覆盖关系，不代表各层已有通过记录。

```mermaid
flowchart LR
    risk{"改动风险"} -->|"对话规则、存档、协议、控制器"| host["主机 Rust 测试：check.sh fast"]
    risk -->|"纯 Kotlin 规则、加密封装、传输辅助"| unit["JVM 单元测试：随构建执行"]
    risk -->|"对话主界面、角色、JNI、Keystore、TLS、生命周期"| chat["调试包 + 本地 HTTPS 假服务：roles_29.py"]
    risk -->|"对话主界面、更多菜单、维护、导出、安装与系统返回"| device["发布候选宿主验收：check.sh device"]
    risk -->|"覆盖安装与旧数据保留"| overwrite["覆盖升级验证：overwrite_check.py"]
    risk -->|"更新检查、下载进度与确认交互"| update["更新交互验收：update_ui.py"]
    risk -->|"请求回看、档案、记忆、转交与清除"| features["context_26.py / memory_transfer.py / clear_history.py"]
    host -.->|"不替代"| chat
    unit -.->|"不替代"| chat
    ci["CI：可缓存编译门禁，不跑设备"] -.->|"不替代"| device
    chat --> final["真机 + 真实模型：用户最终确认"]
    device --> final
    overwrite --> final
    update --> final
    features --> final
```

## v0.1.7 冻结产物的设备入口

在专用 `mina_api34` / `emulator-5554` 串行执行。先核对设备身份、ABI、锁和产物摘要；只使用冻结包，不在各专项之间重建。下列变量分别指向 v0.1.7 发布候选、上一正式版 v0.1.6、同签降版测试包 v0.1.5、可信 v0.1.6 清单和同源码调试包。调试验收需要本地测试材料（可设 `MINA_TEST_CHAT`）和 Node.js 22+ 的原生 WebSocket，供调试 WebView 的 CDP 读取或操作。升级脚本需要允许 `adb root` 的专用镜像，结束后核对实际 UID 和设备状态。调试包故障条件只在 `run-as` 可访问的测试目录内设置。

```bash
source scripts/env.sh
mina_require_avd_isolation
: "${ANDROID_AVD_HOME:?需要共享 AVD 锁目录}"
device_case() { uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python "tests/device/$1.py" "${@:2}"; }
device_case smoke "${RELEASE_APK:?}" --expected-version 0.1.7/107
device_case overwrite_check "${OLD_APK:?}" "$RELEASE_APK"
device_case update_ui "${LOW_APK:?}" --expected-manifest "${TARGET_MANIFEST:?}"
out=.local/artifacts/device-017
device_case roles_29 "${DEBUG_APK:?}" --out "$out/roles_29"
device_case context_26 "$DEBUG_APK" --out "$out/context_26"
device_case memory_transfer "$DEBUG_APK" --out "$out/memory_transfer"
device_case clear_history "$DEBUG_APK" --out "$out/clear_history"
```

按项核对退出码和证据，再执行下一项。发布包脚本在 `MINA_ARTIFACTS`（默认 `.local/artifacts`）下建唯一子目录；调试脚本可用 `--out` 指定证据根目录，使用假数据、本地 HTTPS 假服务与 `adb reverse`。证据留在忽略目录，失败截图、层级树和日志不得直接公开。实际结果以对应 APK 摘要、运行证据和 PR 为准；下表只列检查范围。

| 入口 | 检查范围与边界 |
| --- | --- |
| `smoke.py` | 核对安装版本与候选一致，可选 `--expected-version` 限定版本。冷启、默认角色、“更多”菜单顺序（设置、个人档案、角色记忆、最近请求、更新与诊断、清除本机历史…）、维护与导出。不配置模型、不聊天、不点检查更新，不测网络请求次数。 |
| `overwrite_check.py` | v0.1.6 → v0.1.7 同签带数据升级；禁止用同版本回归代替。 |
| `update_ui.py` | 真实发布源检查与下载；离线网络失败说明持续可见，唯一主按钮为“重新检查”。恢复联网后先观察页面是否自动重试，再手动重新检查。只核对安装确认并取消。观察窗口不证明网络请求次数，未到该阶段需单列。 |
| `roles_29.py`（调试基线） | 冷启、未配置默认角色、独立服务与凭据、编辑和切换、非空草稿与全局单在途、迟返归属、失败与重启中断重试、双向回看对照实收、旧存档和隐私。检查全局流式开关、非目标服务思考档位、异常设置保留、320dp 设置滚动与返回焦点。 |
| `context_26.py` | 同服务双角色、共享档案、整理记忆、六类来源与预算排除、失败重试和重启，逐条对照回看与实收。CDP 激活控件不证明触控可达；形成时间只核非空、回看一致和重启稳定。 |
| `memory_transfer.py` | 四角色共用回环服务，关闭外网。检查整理、提案选择、纠正与移除、多跳转交和跨路径去重、独立副本、重启、目标请求与回看、单点清除。 |
| `clear_history.py` | 单角色与多角色两层确认、取消和焦点；清当前或全部、整理提案和逐跳副本、整包／流式／整理迟返、重启后实收与回看。用 `run-as` 临时改权限检查未开始、未完成、待核实与恢复。320dp／200% 字体只检查 DOM 尺寸和滚动，不能证明实际触控或读屏效果。 |

记忆转交专项使用原生触控。记忆与回看断言通过 Node.js 22+ 的原生 WebSocket 只读已渲染的 `.memory-root` 和 `.request-root` DOM 文本，逐字比对展开后唯一的 `#request-memory-body` 与实收请求体。该读取通道不点击或填写控件、不读取应用内部状态，也不验证读屏效果。只读 DOM 通道与实收脱敏摘要不落盘正文；本地失败截图和 XML 可能含虚构内容。

清除专项在两层对话框分别验证取消、系统返回、点遮罩和 Escape，共 2×4 组。仅该矩阵的“更多”和“清除本机历史…”入口使用原生触控，继续、取消、遮罩等页面控件通过 DOM 激活。系统返回、Tab 和 Escape 使用原生按键；Tab 检查第二层焦点循环，Escape 检查可信按键事件与焦点回到“更多”。

清除专项在 `--out` 下的 `clear-*` 目录记录摘要、已完成场景、两路脱敏请求和窄屏截图。它不验证短暂的清除中状态、在途或待核实的转交、目录同步与掉电、原生写出竞争，也未单独构造已纠正、已移除及二层明细的清除样例。

### 与旧版调试验收的对应关系

旧 `chat.py` 的 16 个单角色场景和 `streaming.py`、`reasoning.py`、`role.py` 未适配新版表单，不再从通用入口调用，本轮不执行。这些脚本保留给对应旧版本；新版按风险分项验证：

- `roles_29.py` 用系统剪贴板粘贴长假 Key，核对整串、剪贴板清理和保存后的鉴权。将设置目录临时设为只读，核对保存失败保留新输入和旧文件，放弃更改后草稿及原凭据仍可用；同一角色在 A 失败后切 B 重试，再切回 A，按服务核对鉴权、流式与非流式参数、历史和次数。另查保存后不回显、私有文件无明文 Key、进程日志和诊断无抽查标记。
- 宿主返回与维护由 `smoke.py` 验收；失败残文与请求选取、清除后不可恢复分别由 `context_26.py` 和 `clear_history.py` 核对。设置保存故障不代表发送前写入失败；跨角色迟返不代表网络超时。
- 本轮设备范围未含 401 后换 Key、发送前写入失败、超时后迟返、长对话阅读位置、完整流式异常与目标思考档位矩阵、角色设定长度和非法字符全套边界。更新的下载中断、空间不足、HTTP 错误、校验与安装准备失败另看 JVM 证据。人工 AVD、真实手机、真实模型、系统授权安装、实际备份恢复均不在本轮自动化范围内。

## 分层与入口

单独跑专项时，在已配置环境的工作树依次执行 `source scripts/env.sh`、`bash scripts/emulator.sh start`，确认自动化 AVD 身份与 ABI。`adb devices` 超时不足以判定设备不可用，启动脚本已有服务探测超时的回退路径。`check.sh chat` 和 `check.sh device` 会自行启动或复用模拟器。

交互测试按可操作控件定位，样例可让消息包含按钮同名文字。一次操作后核对结果和副作用次数；超时先查点击命中、应用是否受理、服务是否收到，避免重复点击掩盖误触或重发。基线中途失败时标出停止位置，后续场景按未运行处理，单列专项结果。

- **主机 Rust**：`bash scripts/check.sh fast` 运行 `cargo test --locked`，覆盖对话规则、上下文选择、协议、存档与控制器等纯逻辑。
- **JVM 单元测试**：release 构建（`apk`/`device`/`run`）执行 `testReleaseUnitTest`，调试构建（`chat`）执行 `testDebugUnitTest`；覆盖 Kotlin 侧 URL/源规则、设置加密封装与传输辅助逻辑，不替代真实 Android Keystore 与 TLS 的设备验收。
- **调试包 + 本地 HTTPS 假服务**：`bash scripts/check.sh chat` 构建调试包（`testDebugUnitTest assembleDebug`）并运行 `tests/device/roles_29.py`。已有冻结调试包时按上表直接运行脚本。
- **发布候选宿主验收**：`bash scripts/check.sh device` 构建、校验并冻结 release 候选，在专用自动化 AVD 上运行 `tests/device/smoke.py`，覆盖冷启动直达对话主界面（角色按钮与“更多”菜单）、根页返回后台、杀进程重启、从“更多”进入维护页、维护页“返回对话”、页面内导出反馈（含取消与保存）及系统返回，并断言无旧首页/演示入口、发布包不含测试 CA。`bash scripts/check.sh apk` 只构建并冻结候选；`bash scripts/check.sh run` 把同一份冻结候选装到人工 AVD 的可见窗口供人工操作。
- **覆盖升级验证**：`overwrite_check.py` 只接受 v0.1.6 单角色旧包到同签、严格增版的多角色新包。旧版通过设置页保存假 Key 和不可达的回环服务；用 `adb root` 播种完成轮、失败轮、旧 2048 存档和诊断记录。覆盖安装期间不卸载或清数据，核对版本和新旧已安装包哈希、诊断与旧存档、默认角色承接配置和历史、失败轮可重试、新角色隔离、密钥不回显和测试 CA 排除。备份只核 manifest 的 `allowBackup=true` 和 `no_backup` 路径，不能外推整个应用禁备份。
- **更新交互验收**：维护页从对话主界面“更多”菜单进入；专用自动化 AVD 启动后，运行 `uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python tests/device/update_ui.py <旧版本同签名测试包> --expected-manifest <可信 update.json>`。被测包由当前源码的隔离副本仅降低版本并沿用正式发布签名构建；预期清单必须来自可信的目标正式 Release `update.json`（字段恰为 `versionName`、`versionCode`、`size`、`sha256`），脚本校验被测包版本严格低于目标、清单字段及版本/大小/摘要格式、被测包签名，并要求 GitHub latest 的 `update.json` 与预期清单完全一致。只允许专用自动化 AVD，拒绝人工 AVD，不启动或关闭 AVD。验收从真实发布源检查并下载真实安装包：检查阶段立即持续显示状态、确认前不自动下载；正常网络下下载真实安装包并记录真实字节进度的采样值，未采样到的瞬间阶段单独记入未观察项，不写成已验证；覆盖离线失败与重试、离开返回无过期状态；验证通过后只断言确认界面并取消，不点击“安装/去设置”、不打开系统安装器。系统设置授权、拒绝授权或取消系统安装器后的重试流程另行人工复验。最终安装与系统安装流程、真实蜂窝弱网、校验失败等分支不在该自动化覆盖范围，由 JVM/主机测试或真机确认；失败、超时不算通过，真实观察与未覆盖项写入验收摘要。
- **旧单角色专项（仅适用对应旧版本）**：`tests/device/streaming.py`、`tests/device/reasoning.py`、`tests/device/role.py` 是独立设备入口，不由 `check.sh` 子命令触发；使用调试包、专用自动化 AVD 与 `tests/device/setup_test_chat.sh` 的测试材料。运行方式为先启动 AVD，再按 `check.sh chat` 的环境执行 `uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python tests/device/<脚本>.py <调试包 APK>`。
  - `tests/device/streaming.py`：覆盖流式增量显示与完成保存、流式开关和非流式兼容、残文、流内错误、截断/过滤、EOF 与严格 400 不自动回退；`--scenarios all` 追加限额、超时、长会话与上滚场景。失败、超时不算通过。
  - `tests/device/reasoning.py`（可选 `--old-apk <旧调试包>`）：设备关闭外网；目标配置仅做离线设置 UI、选择/回读、换源换模型回默认、流式开关保持与旧配置升级；非目标配置连接本地 HTTPS 假服务验证请求矩阵、400/422 单请求、超限与思考内容不展示。目标配置请求矩阵由 Rust/JVM 测试分层覆盖，不在设备执行。
  - `tests/device/role.py`（可选 `--old-apk <旧调试包>`）：设备关闭外网；目标配置仅做离线设置 UI（角色保存/回读/修改/清空、全空白保存后清空、2000 字边界可保存、超长/非法控制字符时显示错误并保留输入与旧设置文件、与流式/思考强度同页原子保存、换模型为非目标后角色保留）；`--old-apk` 仅验证旧配置覆盖升级后基础地址/模型/密钥保留、角色为空且无模型请求。非目标配置连接本地 HTTPS 假服务验证角色作为 messages 首位 system、空角色省略 system、与流式组合；发送失败后不自动重试，手动重试使用当前角色且不重复用户消息。隐私检查实际覆盖设置文件、对话文件、诊断事件文件（若存在）、应用私有文件、当前聊天界面与日志中的角色标记和假 Key；设备脚本不验证换源保留角色（由实现侧 Rust/Kotlin 测试覆盖），诊断事件标记检查不等同于诊断导出，诊断导出与系统备份/迁移未执行，按未覆盖列出。目标配置请求矩阵由 Rust/JVM 测试分层覆盖，不在设备执行。
- [最近请求（#26）](design/issue-26-request-context.md)：用本地假服务实收的消息顺序、正文和参数逐项核对展开详情，包括改角色后重试；查看前后核对请求次数。保留失败轮杀进程，重启后历史和重试入口仍在，旧详情为空。小屏触控需另用 320dp、200% 字体和足够滚动的多行轮次，实际点选中间一轮，核对选中轮、正文和返回焦点；仅检查按钮最小高度无法发现文字重叠和错选。多角色与清除入口随 #29、#27 验收。
- `tests/device/test_fake_chat_server.py`、`tests/device/test_reasoning_server.py`、`tests/device/test_role_server.py`：在主机上以 `uv run --no-project --python 3.12 python tests/device/<脚本>.py` 运行（测试材料同上），只验证本地假服务与场景构造器，不依赖 AVD 或产品实现，不替代设备验收。
- **发版升级边界**：发版必须递增版本号，保持包名、应用 ID 与签名不变，并按风险做必要升级验证（常规为一次同签名候选构建和一次上一正式版带数据覆盖升级），不重复与当前改动无关的设备验收。发布后轻量核对版本、标签提交、正式 Release、构建工作流的签名证据，以及资产 SHA-256/大小与 `SHA256SUMS`、`update.json` 一致。GitHub Actions 重新构建可能产生与本地候选不同的摘要；SHA-256 相同说明内容一致、可复用验收，签名相同只证明签名身份和覆盖升级兼容，不能证明字节一致。有可信工作流验签证据时无需重复下载安装或设备验收；发现异常再定向追加检查，并如实记录未验证项。
- **真实手机与真实模型**：发布包、真实手机与用户自己的模型 API Key 由用户最终确认，包括从已发布版本覆盖升级、启动直达对话主界面与顶栏“更多”菜单、设置与维护“返回对话”、新建角色时选择新服务，确认预填 `https://api.deepseek.com` 与 `deepseek-flash` 且 API Key 为空、可改其他 OpenAI 兼容服务、真实发送与失败重试、换服务/模型/密钥后本机历史连续、密钥不回显、更新与诊断可用，以及流式输出、思考强度档位与角色设定在真实模型服务上的兼容性与体验。假服务只能证明协议、系统 TLS、Keystore、JNI、界面与恢复语义，不能写成真实模型已验证。

## 测试材料与设备隔离

- 测试 CA 与服务器证书由 `bash tests/device/setup_test_chat.sh` 生成或校验：公开 CA 证书同步到调试资源 `android/app/src/debug/res/raw/mina_test_ca.pem`，CA 私钥、服务器证书与服务器私钥只保存在本地忽略目录（默认 `.local/test-chat/`），不入库、不进发布包。发布候选不含测试 CA，也不跑假服务验收。
- 自动化 AVD 与人工 AVD 隔离：默认自动化 AVD/序列号为 `mina_api34`/`emulator-5554`，人工 AVD/序列号为 `mina_manual`/`emulator-5556`（可用 `MINA_AVD`/`ANDROID_SERIAL` 与 `MINA_MANUAL_AVD`/`MINA_MANUAL_SERIAL` 覆盖）；验收入口拒绝两者相同的配置。自动化、卸载重装与 root 只允许作用于专用自动化 AVD；人工 AVD 只用于可见窗口的人工操作。
- 调试包验收入口（`chat`、`streaming.py`、`reasoning.py`、`role.py` 等）使用调试签名包，`apk`/`device`/`run` 使用发布签名包，两者不能互相覆盖；在专用自动化 AVD 上切换时显式卸载，不触碰人工 AVD。
- 自动化不使用真实 API Key；假服务使用随机生成的假 Key 与测试模型。验收以状态断言和真实交互结果为准，截图只用于取证；失败、超时、跳过都不算通过。自动化只提供证据，未验证或待确认的事项不得写成已通过。相同源码或产物的已通过自动化证据可复用，不因流程节点重复执行；代码变化、失败、构建环境差异或明确风险时再追加针对性检查。
- 界面适配检查方法：在专用自动化 AVD 上按需调整到窄屏（320dp 宽）、系统字体放大 200% 和软键盘弹出/收起，检查对话主界面、设置页与维护页的内容不截断、操作可达、不被键盘遮挡，并按设计 token/计算或界面采样核对可读标签、触控目标与对比度；实际覆盖与未覆盖项写入验收记录。
