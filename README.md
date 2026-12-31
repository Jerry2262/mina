# mina

mina 是作者个人自用、长期使用的 Android 生活伴侣 AI Agent，独立于严肃工作。

当前源码已实现多角色与对话主界面：启动后进入上次选中的角色（首次为「mina」）；顶栏左侧显示并切换当前角色，右侧“更多”菜单提供“设置”“个人档案”“最近请求”“更新与诊断”和“清除本机历史…”入口。每个角色拥有独立时间线、名称、头像、角色设定、模型与思考强度，并引用本机保存的模型服务；服务地址与 API Key 可在角色间共享，更新已有服务的 Key 会影响引用它的角色，流式输出为全局开关。新建模型服务时默认预填 DeepSeek 官方 Flash 的基础地址 `https://api.deepseek.com` 和模型名 `deepseek-flash`，API Key 由用户填写；API Key 由 Android Keystore 内的密钥加密保存。全局同一时刻只处理一轮发送或重试，等待中可切换查看其他角色，回复、失败残文与重试仍归发起角色。旧版单角色对话与设置升级后由默认角色「mina」整体承接。“个人档案”由用户手填、所有角色共用（最多 1000 字），保存后重启可回读，保存或留空清空都不发请求；新发送或重试按角色设定→共享档案（system）→历史→输入的顺序带入并计入上下文预算，若会挤掉最近一轮完整对话则本次不带入；清空档案不删除聊天，清除本机历史保留个人档案。“最近请求”可查看当前角色本次运行中最近 10 次尝试的请求组成、来源、未选入原因、发送阶段与回复结果；详情只保存在进程内存，应用进程结束后失效，不改变聊天历史或触发请求。“清除本机历史…”默认仅清除当前角色，有多个角色时可另选全部角色并确认；清除所选角色的聊天历史、最近请求及历史衍生数据，保留未选角色的历史以及所有角色、服务、个人档案和 API Key 等主动设置；清除仅限 mina 可管理的本机数据，无法撤回已发往服务的数据。设置或角色数据无法核实、存档版本过新时，不展示私聊并提示重新检查或更新。对话历史与模型配置只保存在应用私有存储、不进系统备份。正式发布与下载以 [GitHub 最新正式 Release](https://github.com/Jerry2262/mina/releases/latest) 为准；源码中的能力与修复在通过发布流程后随正式版本提供。

## 入口

- Rust：使用 rustup 和 Python 3.11+，在仓库根目录执行 `source scripts/env.sh`，再运行 `rustup toolchain install "$RUSTUP_TOOLCHAIN" --no-self-update --profile minimal --target aarch64-linux-android -c rustfmt,clippy` 安装项目工具链和 Android 目标。升级时只改 [rust-toolchain.toml](rust-toolchain.toml) 的 `channel` 为完整版本号，重新加载环境、安装并验证主机测试与 Android 构建；CI 和发布共用此配置。
- 本地检查与 Android 验证：在仓库根目录运行 `bash scripts/check.sh`（无参数显示用法）：
  - `fast`：主机 Rust 测试；
  - `apk`：构建、校验并冻结 release 候选；
  - `device`：在专用自动化 AVD 上对 release 候选做宿主验收；
  - `chat`：构建调试包，在专用自动化 AVD 上配合本地 HTTPS 假服务做聊天验收；
  - `run`：将同一份冻结签名包装入 PC 可见窗口的人工 AVD，供人工操作。
- 文档：[产品边界](docs/product.md) · [架构与维护边界](docs/architecture.md) · [设计先行规范](docs/design/README.md) · [验证与验收](docs/testing.md) · [开发约束](AGENTS.md) · [文档原则](原则.md)
