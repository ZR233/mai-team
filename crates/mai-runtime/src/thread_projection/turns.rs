//! 活动 Turn 的实时阶段；完成轮次的状态直接读取 PL History 的 typed Turn。

use mai_protocol::{Turn, TurnPhase, TurnState};
use pl_core::thread::{
    AttemptStatus, ThreadSnapshot as CoreThreadSnapshot, TurnState as CoreTurnState,
    task::TaskStatus,
};
use pl_studio_runtime::RunningTurnState;

/// 只投影仍在原生 view 中运行的 Turn，不用当前快照重建已完成轮次。
pub(crate) fn project_active_turn(
    thread_id: &str,
    snapshot: &CoreThreadSnapshot,
    updated_at: i64,
) -> Option<Turn> {
    let record = snapshot
        .turns
        .iter()
        .rev()
        .find(|record| record.state == CoreTurnState::Running)?;
    Some(Turn {
        input_id: record.input_id.clone(),
        id: record.turn_id.clone(),
        thread_id: thread_id.into(),
        revision: snapshot.commit_sequence,
        state: TurnState::Running(RunningTurnState::new(
            updated_at,
            phase(snapshot, &record.turn_id),
        )),
        updated_at,
    })
}

fn phase(snapshot: &CoreThreadSnapshot, turn_id: &str) -> TurnPhase {
    if snapshot
        .tasks
        .values()
        .any(|task| task.turn_id == turn_id && task.status == TaskStatus::Running)
    {
        return TurnPhase::RunningTool;
    }
    match snapshot
        .attempts
        .iter()
        .rev()
        .find(|attempt| attempt.turn_id == turn_id)
        .map(|attempt| &attempt.status)
    {
        None => TurnPhase::Preparing,
        Some(AttemptStatus::Committed) => TurnPhase::Responding,
        Some(
            AttemptStatus::Running
            | AttemptStatus::Interrupted
            | AttemptStatus::Cancelled
            | AttemptStatus::Failed
            | AttemptStatus::Rejected { .. },
        ) => TurnPhase::Thinking,
    }
}
