//! 保存态里的可续跑依据。
//!
//! 是否复活业务任务由运行层决定；这里只把 SDK 已记录的恢复事实翻译成宿主可调度的视图，
//! 不复制、不另存 token，也不推断 SDK 未给出的暂停原因。

use any_agent::{
    AgentState,
    thread::{
        ContinuationReason,
        current::{RuntimeEpoch, ThreadCurrent},
    },
};

/// 一次保存态恢复点：身份、运行代与原因都来自 SDK。
#[derive(Debug, Clone)]
pub struct SavedRecovery {
    /// 保存该快照时的运行代，SDK 用它把旧 token 认作同一次恢复。
    pub saved_epoch: RuntimeEpoch,
    /// 保存态恢复点身份，直接作为 `expected_continuation_token`。
    pub token: String,
    pub reason: ContinuationReason,
    /// 快照里有被中断的 execution 或模型调用：续跑要走 checkpoint 恢复，而不只是驱动输入。
    pub interrupted_execution: bool,
}

impl SavedRecovery {
    /// 从已解码的 `AgentState` 取恢复依据。
    ///
    /// SDK 的 `recovery_continuation` 会在快照存在未结算工作但未记录原因时合成
    /// `ProcessInterrupted`；原因缺失时保持暂停，不作为停服中断处理。
    pub fn from_state(state: &AgentState) -> Option<Self> {
        Self::from_current(&state.clone().into_current())
    }

    /// 从底层快照视图取恢复依据。
    pub fn from_current(current: &ThreadCurrent) -> Option<Self> {
        let point = current.recovery_continuation()?;
        let reason = point.reason?;
        Some(Self {
            saved_epoch: current.saved_runtime_epoch,
            token: point.id,
            reason,
            interrupted_execution: current.state.execution.is_some() || current.model_call.is_some(),
        })
    }
}
