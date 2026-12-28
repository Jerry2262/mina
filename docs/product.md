# 产品边界

长期做 mina，是为了在个人生活里持续陪伴，并把生活上下文与记忆积累在本机。严肃工作已有独立工具承担；将两者隔离，生活空间不被工作任务占据，私人数据也不进入工作流。

```mermaid
flowchart LR
    subgraph mine["mina：个人生活"]
        life["长期陪伴与生活上下文"]
        memory["本机个人数据与记忆"]
    end
    subgraph work["严肃工作：独立工具承担"]
        tasks["工作任务与工具"]
    end
    author(["作者"])
    api["模型 API（长期方向）"]
    author --> life
    author --> tasks
    life <--> memory
    api -.-> life
```

健身、饮食记录与规划、推荐只是生活场景的例子，不是功能清单。
