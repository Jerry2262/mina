# 验证与验收

模拟器端到端验收受单台自动化 AVD、构建、启机与 UI 自动化等待的约束，重复整套回归成本高，因此集中在正式发版候选阶段统一安排，不在每个特性开发时运行完整设备套件。开发阶段以主机 Rust、JVM 单元、契约等快速测试和独立复核为主；新增核心不变量必须有快速自动化覆盖；只有风险确实只能在 Android 环境验证时才保留最小定向设备检查。

发版候选阶段对同一冻结 APK 集中执行涵盖基线与本次变更的必要发布包端到端，调试包验收同阶段按需单列；修复后只重跑受影响路径。未执行或未覆盖不得写成通过，关键验收未齐保持 Issue 开放并可用 `Refs #N` 分步合入；相同源码或产物的证据可复用；未获发版授权时不为测试启动发布流程。端到端或设备验证发现的问题应优先补到能稳定复现的最低成本层（单元、集成、契约等）；确实只能稳定在设备层复现时保留最小设备回归，避免只保留高成本回归。

下图按改动风险给出验收分层；图示表示覆盖关系，不代表各层已有通过记录。

```mermaid
flowchart LR
    risk{"改动风险"} -->|"对话规则、存档、协议、控制器"| host["主机 Rust 测试：check.sh fast"]
    risk -->|"纯 Kotlin 规则、加密封装、传输辅助"| unit["JVM 单元测试：随构建执行"]
    risk -->|"对话主界面、菜单与返回、JNI、Keystore、TLS、生命周期"| chat["调试包 + 本地 HTTPS 假服务：check.sh chat"]
    risk -->|"对话主界面、更多菜单、维护、导出、安装与系统返回"| device["发布候选宿主验收：check.sh device"]
    risk -->|"覆盖安装与旧数据保留"| overwrite["覆盖升级验证：overwrite_check.py"]
    risk -->|"更新检查、下载进度与确认交互"| update["更新交互验收：update_ui.py"]
    risk -->|"流式、思考强度、角色设定设备路径"| features["调试包专项验收：streaming.py / reasoning.py / role.py"]
    host -.->|"不替代"| chat
    unit -.->|"不替代"| chat
    ci["CI：可缓存编译门禁，不跑设备"] -.->|"不替代"| device
    chat --> final["真机 + 真实模型：用户最终确认"]
    device --> final
    overwrite --> final
    update --> final
    features --> final
```

## 分层与入口

单独跑专项时，在已配置环境的工作树依次执行 `source scripts/env.sh`、`bash scripts/emulator.sh start`，确认自动化 AVD 身份与 ABI。`adb devices` 超时不足以判定设备不可用，启动脚本已有服务探测超时的回退路径。`check.sh chat` 和 `check.sh device` 会自行启动或复用模拟器。

交互测试按可操作控件定位，样例可让消息包含按钮同名文字。一次操作后核对结果和副作用次数；超时先查点击命中、应用是否受理、服务是否收到，避免重复点击掩盖误触或重发。基线中途失败时标出停止位置，后续场景按未运行处理，单列专项结果。

- **主机 Rust**：`bash scripts/check.sh fast` 运行 `cargo test --locked`，覆盖对话规则、上下文选择、协议、存档与控制器等纯逻辑。
- **JVM 单元测试**：release 构建（`apk`/`device`/`run`）执行 `testReleaseUnitTest`，调试构建（`chat`）执行 `testDebugUnitTest`；覆盖 Kotlin 侧 URL/源规则、设置加密封装与传输辅助逻辑，不替代真实 Android Keystore 与 TLS 的设备验收。
- **调试包 + 本地 HTTPS 假服务**：`bash scripts/check.sh chat` 构建调试包（`testDebugUnitTest assembleDebug`），在专用自动化 AVD 上运行 `tests/device/chat.py`。本机两个 HTTPS 假服务经 `adb reverse` 暴露到设备 `127.0.0.1`，覆盖冷启动直达对话主界面与顶栏“更多”菜单（设置/更新与诊断）、未配置引导、设置与维护“返回对话”、默认预填与保存、发送、离开与返回、失败重试、密钥替换、服务切换与切回、重启中断、隐私断言及旧 2048 存档不变；API Key 新输入为非密码掩码的可见文本，通过真实 Android 系统剪贴板粘贴较长的测试密钥并核对整串内容，设备阶段复核保存的测试密钥可见截图，保存成功后清空且不回显，设置保存失败时保留新输入。不使用真实 API Key，不冻结发布候选。
- **发布候选宿主验收**：`bash scripts/check.sh device` 构建、校验并冻结 release 候选，在专用自动化 AVD 上运行 `tests/device/smoke.py`，覆盖冷启动直达对话主界面（mina 词标与“更多”菜单）、根页返回后台、杀进程重启、从“更多”进入维护页、维护页“返回对话”、页面内导出反馈（含取消与保存）及系统返回，并断言无旧首页/演示入口、发布包不含测试 CA。`bash scripts/check.sh apk` 只构建并冻结候选；`bash scripts/check.sh run` 把同一份冻结候选装到人工 AVD 的可见窗口供人工操作。
- **覆盖升级验证**：`tests/device/overwrite_check.py` 用已发布版本的 APK 与同签名新候选做覆盖安装；脚本从两个 APK 读取版本，核对安装后的版本名/versionCode 与已安装包哈希、旧 2048 存档与诊断文件保留、对话主界面经“更多”可达设置/更新与诊断且无旧首页/演示/2048、聊天配置为未配置，并复用发布包测试 CA 排除检查。脚本用 `adb root` 读取发布包私有文件，只在专用自动化 AVD 执行，不由 `check.sh device` 自动触发；若该 AVD 不允许 root，私有文件断言未完成，数据保留不得写成已通过。
- **更新交互验收**：维护页从对话主界面“更多”菜单进入；专用自动化 AVD 启动后，运行 `uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python tests/device/update_ui.py <旧版本同签名测试包> --expected-manifest <可信 update.json>`。被测包由当前源码的隔离副本仅降低版本并沿用正式发布签名构建；预期清单必须来自可信的目标正式 Release `update.json`（字段恰为 `versionName`、`versionCode`、`size`、`sha256`），脚本校验被测包版本严格低于目标、清单字段及版本/大小/摘要格式、被测包签名，并要求 GitHub latest 的 `update.json` 与预期清单完全一致。只允许专用自动化 AVD，拒绝人工 AVD，不启动或关闭 AVD。验收从真实发布源检查并下载真实安装包：检查阶段立即持续显示状态、确认前不自动下载；正常网络下下载真实安装包并记录真实字节进度的采样值，未采样到的瞬间阶段单独记入未观察项，不写成已验证；覆盖离线失败与重试、离开返回无过期状态；验证通过后只断言确认界面并取消，不点击“安装/去设置”、不打开系统安装器。系统设置授权、拒绝授权或取消系统安装器后的重试流程另行人工复验。最终安装与系统安装流程、真实蜂窝弱网、校验失败等分支不在该自动化覆盖范围，由 JVM/主机测试或真机确认；失败、超时不算通过，真实观察与未覆盖项写入验收摘要。
- **新增功能专项设备验收**：`tests/device/streaming.py`、`tests/device/reasoning.py`、`tests/device/role.py` 是独立设备入口，不由 `check.sh` 子命令触发；使用调试包、专用自动化 AVD 与 `tests/device/setup_test_chat.sh` 的测试材料。运行方式为先启动 AVD，再按 `check.sh chat` 的环境执行 `uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python tests/device/<脚本>.py <调试包 APK>`。
  - `tests/device/streaming.py`：覆盖流式增量显示与完成保存、流式开关和非流式兼容、残文、流内错误、截断/过滤、EOF 与严格 400 不自动回退；`--scenarios all` 追加限额、超时、长会话与上滚场景。失败、超时不算通过。
  - `tests/device/reasoning.py`（可选 `--old-apk <旧调试包>`）：设备关闭外网；目标配置仅做离线设置 UI、选择/回读、换源换模型回默认、流式开关保持与旧配置升级；非目标配置连接本地 HTTPS 假服务验证请求矩阵、400/422 单请求、超限与思考内容不展示。目标配置请求矩阵由 Rust/JVM 测试分层覆盖，不在设备执行。
  - `tests/device/role.py`（可选 `--old-apk <旧调试包>`）：设备关闭外网；目标配置仅做离线设置 UI（角色保存/回读/修改/清空、全空白保存后清空、2000 字边界可保存、超长/非法控制字符时显示错误并保留输入与旧设置文件、与流式/思考强度同页原子保存、换模型为非目标后角色保留）；`--old-apk` 仅验证旧配置覆盖升级后基础地址/模型/密钥保留、角色为空且无模型请求。非目标配置连接本地 HTTPS 假服务验证角色作为 messages 首位 system、空角色省略 system、与流式组合；发送失败后不自动重试，手动重试使用当前角色且不重复用户消息。隐私检查实际覆盖设置文件、对话文件、诊断事件文件（若存在）、应用私有文件、当前聊天界面与日志中的角色标记和假 Key；设备脚本不验证换源保留角色（由实现侧 Rust/Kotlin 测试覆盖），诊断事件标记检查不等同于诊断导出，诊断导出与系统备份/迁移未执行，按未覆盖列出。目标配置请求矩阵由 Rust/JVM 测试分层覆盖，不在设备执行。
  - [最近请求（#26）](design/issue-26-request-context.md)：用本地假服务实收的消息顺序、正文和参数逐项核对展开详情，包括改角色后重试；查看前后核对请求次数。保留失败轮杀进程，重启后历史和重试入口仍在，旧详情为空。小屏回归用 320dp、200% 字体和足够滚动的多行轮次，实际点选中间一轮，核对选中轮、正文和返回焦点；仅检查按钮最小高度无法发现文字重叠和错选。多角色与清除入口随 #29、#27 验收。
  - `tests/device/test_fake_chat_server.py`、`tests/device/test_reasoning_server.py`、`tests/device/test_role_server.py`：在主机上以 `uv run --no-project --python 3.12 python tests/device/<脚本>.py` 运行（测试材料同上），只验证本地假服务与场景构造器，不依赖 AVD 或产品实现，不替代设备验收。
- **发版升级边界**：发版必须递增版本号，保持包名、应用 ID 与签名不变，并按风险做必要升级验证（常规为一次同签名候选构建和一次上一正式版带数据覆盖升级），不重复与当前改动无关的设备验收。发布后轻量核对版本、标签提交、正式 Release、构建工作流的签名证据，以及资产 SHA-256/大小与 `SHA256SUMS`、`update.json` 一致。GitHub Actions 重新构建可能产生与本地候选不同的摘要；SHA-256 相同说明内容一致、可复用验收，签名相同只证明签名身份和覆盖升级兼容，不能证明字节一致。有可信工作流验签证据时无需重复下载安装或设备验收；发现异常再定向追加检查，并如实记录未验证项。
- **真实手机与真实模型**：发布包、真实手机与用户自己的模型 API Key 由用户最终确认，包括从已发布版本覆盖升级、启动直达对话主界面与顶栏“更多”菜单、设置与维护“返回对话”、首次设置页预填 `https://api.deepseek.com` 与 `deepseek-flash` 且 API Key 为空、可改其他 OpenAI 兼容服务、真实发送与失败重试、换服务/模型/密钥后本机历史连续、密钥不回显、更新与诊断可用，以及流式输出、思考强度档位与角色设定在真实模型服务上的兼容性与体验。假服务只能证明协议、系统 TLS、Keystore、JNI、界面与恢复语义，不能写成真实模型已验证。

## 测试材料与设备隔离

- 测试 CA 与服务器证书由 `bash tests/device/setup_test_chat.sh` 生成或校验：公开 CA 证书同步到调试资源 `android/app/src/debug/res/raw/mina_test_ca.pem`，CA 私钥、服务器证书与服务器私钥只保存在本地忽略目录（默认 `.local/test-chat/`），不入库、不进发布包。发布候选不含测试 CA，也不跑假服务验收。
- 自动化 AVD 与人工 AVD 隔离：默认自动化 AVD/序列号为 `mina_api34`/`emulator-5554`，人工 AVD/序列号为 `mina_manual`/`emulator-5556`（可用 `MINA_AVD`/`ANDROID_SERIAL` 与 `MINA_MANUAL_AVD`/`MINA_MANUAL_SERIAL` 覆盖）；验收入口拒绝两者相同的配置。自动化、卸载重装与 root 只允许作用于专用自动化 AVD；人工 AVD 只用于可见窗口的人工操作。
- 调试包验收入口（`chat`、`streaming.py`、`reasoning.py`、`role.py` 等）使用调试签名包，`apk`/`device`/`run` 使用发布签名包，两者不能互相覆盖；在专用自动化 AVD 上切换时显式卸载，不触碰人工 AVD。
- 自动化不使用真实 API Key；假服务使用随机生成的假 Key 与测试模型。验收以状态断言和真实交互结果为准，截图只用于取证；失败、超时、跳过都不算通过。自动化只提供证据，未验证或待确认的事项不得写成已通过。相同源码或产物的已通过自动化证据可复用，不因流程节点重复执行；代码变化、失败、构建环境差异或明确风险时再追加针对性检查。
- 界面适配检查方法：在专用自动化 AVD 上按需调整到窄屏（320dp 宽）、系统字体放大 200% 和软键盘弹出/收起，检查对话主界面、设置页与维护页的内容不截断、操作可达、不被键盘遮挡，并按设计 token/计算或界面采样核对可读标签、触控目标与对比度；实际覆盖与未覆盖项写入验收记录。
