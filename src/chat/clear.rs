//! 清除本机历史的跨层契约：快照状态、进程内代次与命令结果。
//! 文件操作在 `store`，顺序与内存失效在 `controller`；本模块不做 IO、不碰界面。

/// 进程内清除代次初始值；每次接受新的清除或确认到已提交的标记时递增。
pub const CLEAR_GENERATION_INITIAL: u64 = 1;
/// 原生撤销写出与释放旧槽的等待上限（毫秒）。
pub const CLEAR_REVOKE_TIMEOUT_MS: u64 = 5_000;

/// 清除状态；非 `Ready` 时对话被遮蔽并暂停发送、重试、回看与设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearState {
    Ready,
    Clearing,
    Incomplete,
    PendingVerification,
}

impl ClearState {
    pub fn locks_chat(self) -> bool {
        self != ClearState::Ready
    }
}

/// 清除入口被禁用的原因；不含删除范围或正文。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearBlockReason {
    Loading,
    UnsupportedVersion,
    Storage,
    InProgress,
}

/// 清除命令类型：新清除、继续未完成清除、重新检查待核实状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearAction {
    Start,
    Retry,
    Recheck,
}

/// 清除命令的处理结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearResult {
    /// 清除完成：历史已删除，状态 Ready 且对话为空。
    Cleared,
    /// 确知清除意图未写入：恢复原对话；新代次仍已生效以丢弃旧命令。
    NotStarted,
    /// 待核实查清且没有已提交的清除：加载现状，不播报成功。
    Restored,
    /// 已提交但清理、撤销或释放未完成；标记保留，可重试清除。
    Incomplete,
    /// 无法确认标记或目录持久性；仅可重新检查。
    PendingVerification,
    /// 命令代次已过期；忽略并刷新快照。
    Stale,
    /// 代次匹配但前置条件或当前状态不允许该命令；无变化。
    Blocked,
}

/// 清除命令结果，带回控制器处理后的当前代次。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearOutcome {
    pub clear_generation: u64,
    pub result: ClearResult,
}

/// 控制器分两步处理清除：先进入 Clearing 并发布快照，再执行阻塞工作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearStep {
    Started,
    Finished(ClearOutcome),
}
