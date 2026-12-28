# 架构与维护边界

箭头表示依赖方向。规则与存档属于具体功能边界，当前只在演示内；宿主不承载它们。

```mermaid
flowchart TB
    subgraph removable["工程演示：可整体移除"]
        demo_ui["演示界面：意图与状态投影"]
        demo_rules["演示规则：纯逻辑"]
        demo_store["演示存档"]
    end
    host["产品宿主：外壳、导航、维护入口"]
    bridge["平台桥接：目录、返回、事件"]
    native["Android 宿主与原生维护页"]
    private_store[("应用私有存储")]
    external["发布源 / 系统安装器"]
    chooser["系统文件选择"]
    demo_ui --> demo_rules
    demo_ui --> demo_store
    demo_store --> demo_rules
    demo_store --> private_store
    host -.->|"启用演示时挂载"| demo_ui
    host --> bridge
    demo_ui --> bridge
    bridge --> native
    native --> private_store
    native -->|"用户主动检查更新；完整校验后交系统确认"| external
    native -->|"用户手动导出"| chooser
    style removable stroke-dasharray: 5 5
```

- 规则不依赖界面、平台或文件 IO；平台桥接不含产品与演示概念；状态真源归规则与存档，界面只渲染投影并发出意图。
- 个人数据保存在应用私有目录，升级必须保留。诊断只记录白名单事件，仅存本机，由用户在维护页手动导出。
- 更新只在用户主动操作时访问发布源；来源、版本严格递增、包名、签名与当前安装一致、大小与 SHA-256 全部校验通过后，交 Android 系统确认安装。
- 包名与签名长期固定，升级沿用同一签名。
