//! 保存态里的可续跑依据。
//!
//! 是否复活业务任务由运行层决定；这里只把 SDK 已记录的恢复事实带到宿主，不复制 token，
//! 也不推断 SDK 未给出的暂停原因。

use any_agent::{
    AgentState,
    thread::{
        ContinuationPoint,
        current::{RuntimeEpoch, ThreadCurrent},
    },
};

/// 装配前的恢复依据。
///
/// 恢复点与保存代直接持有 SDK 类型：身份、暂停原因、来源 turn 都由 SDK 定义，
/// 宿主只附加一项派生事实，用于选择接管方式。
#[derive(Debug, Clone)]
pub struct SavedRecovery {
    /// SDK 恢复点（`ContinuationPoint`）：`id` 即续跑 token，`reason` 即暂停原因。
    pub point: ContinuationPoint,
    /// 保存该快照时的运行代；SDK 用它把旧 token 认作同一次恢复。
    pub saved_epoch: RuntimeEpoch,
    /// 快照里仍有被中断的 execution 或模型调用；SDK 未单独暴露该区分，续跑需据此选择控制面。
    pub interrupted_execution: bool,
}

impl SavedRecovery {
    /// 从已解码的 `AgentState` 取恢复依据。
    pub fn from_state(state: &AgentState) -> Option<Self> {
        Self::from_current(&state.clone().into_current())
    }

    /// 从底层快照视图取恢复依据；SDK 没有恢复点时不构造。
    pub fn from_current(current: &ThreadCurrent) -> Option<Self> {
        let point = current.recovery_continuation()?;
        Some(Self {
            point,
            saved_epoch: current.saved_runtime_epoch,
            interrupted_execution: current.state.execution.is_some() || current.model_call.is_some(),
        })
    }
}
