use std::time::Duration;

use any_agent::{
    AgentHost, ThreadError, TurnState,
    thread::{ContinuationDisposition, ExecutionPhase, input::InputState},
};
use mai_protocol::AgentId;
use tokio_util::sync::CancellationToken;

use crate::{
    AgentRuntime, Result, RuntimeError, projects::review::ReviewTurnIdentity,
    runtime_agent_api::ThreadWaitOutcome,
};

mod storage;
#[cfg(test)]
mod tests;

const REVIEW_TURN_DRAIN_TIMEOUT: Duration = Duration::from_secs(60);

impl AgentRuntime {
    /// Review 独占该轮的生命周期；观测者取消时仍须等真实轮次和工具排空。
    pub(crate) async fn wait_review_turn(
        self: &std::sync::Arc<Self>,
        reviewer_id: AgentId,
        identity: &ReviewTurnIdentity,
        cancel: &CancellationToken,
    ) -> Result<ThreadWaitOutcome> {
        let storage = async {
            match self.resident_thread(reviewer_id) {
                Some(resident) => storage::monitor(resident.handle).await,
                None => std::future::pending().await,
            }
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(RuntimeError::TurnCancelled),
            result = self.wait_agent_turn(reviewer_id, identity, cancel) => result,
            failure = storage => {
                self.cancel_and_drain_review_turn(reviewer_id, identity).await?;
                failure?;
                return Err(RuntimeError::TurnCancelled);
            },
        };
        if cancel.is_cancelled() {
            self.cancel_and_drain_review_turn(reviewer_id, identity)
                .await?;
            return Err(RuntimeError::TurnCancelled);
        }
        result
    }

    pub(crate) async fn cancel_and_drain_review_turn(
        self: &std::sync::Arc<Self>,
        reviewer_id: AgentId,
        identity: &ReviewTurnIdentity,
    ) -> Result<()> {
        let drain = async {
            let resident = self.resident_thread(reviewer_id);
            if let Some(resident) = &resident {
                request_review_stop(&resident.handle, identity).await?;
                resident.handle.flush().await?;
            } else {
                // 冷会话只走已存在的控制面；无目标不创建完整 Reviewer 运行代。
                self.cancel_agent_turn(reviewer_id, identity.key().to_owned())
                    .await?;
            }

            let turn = match self
                .wait_agent_turn(reviewer_id, identity, &CancellationToken::new())
                .await
            {
                Ok(outcome) => outcome
                    .last_turn
                    .ok_or_else(|| RuntimeError::InvalidInput("审查轮没有持久 SDK 终态".into()))?,
                // 不为未启动输入伪造 Turn。必须核对持久化的 SDK Discarded。
                Err(RuntimeError::TurnCancelled)
                    if matches!(identity, ReviewTurnIdentity::Input(_)) =>
                {
                    if crate::runtime_agent_api::durable_input_discarded(
                        self,
                        reviewer_id,
                        identity.key(),
                    )
                    .await?
                    {
                        return Ok(());
                    }
                    return Err(RuntimeError::InvalidInput(
                        "未确认审查输入已持久丢弃".into(),
                    ));
                }
                Err(error) => return Err(error),
            };
            if let Some(resident) = resident {
                wait_review_tool_cleanup(&resident.handle, &turn.id).await?;
            }
            Ok(())
        };
        let failure = match tokio::time::timeout(REVIEW_TURN_DRAIN_TIMEOUT, drain).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => error.to_string(),
            Err(_) => format!(
                "{} 秒内未确认 SDK 终态和工具收尾",
                REVIEW_TURN_DRAIN_TIMEOUT.as_secs()
            ),
        };
        Err(RuntimeError::ProjectReviewTurnDrain {
            reviewer_id,
            identity: identity.key().to_owned(),
            failure,
        })
    }
}

async fn request_review_stop(handle: &AgentHost, identity: &ReviewTurnIdentity) -> Result<()> {
    let mut snapshots = handle.subscribe();
    while let Some(snapshot) = snapshots.next().await {
        // 只匹配绑定的类型。在 input 执行前允许丢弃，在 SDK 启动后只取消真实 execution。
        let running = snapshot.turns.iter().find(|turn| {
            turn.state == TurnState::Running
                && match identity {
                    ReviewTurnIdentity::Input(id) => turn.input_id.as_ref() == Some(id),
                    ReviewTurnIdentity::Turn(id) => turn.turn_id == *id,
                }
        });
        // 续跑已受理但尚未进入 Running 时，只有同一 Turn 的 SDK 回执能证明 execution 归属。
        let scheduled = match identity {
            ReviewTurnIdentity::Turn(id) => snapshot.continuation_operations.iter().find(|op| {
                op.turn_id == *id && op.disposition == ContinuationDisposition::Scheduled
            }),
            ReviewTurnIdentity::Input(_) => None,
        };
        if let Some(execution) = snapshot.execution.as_ref().filter(|execution| {
            running.is_some_and(|turn| execution.turn_id.as_deref() == Some(&turn.turn_id))
                || scheduled.is_some_and(|op| op.execution_id == execution.id)
        }) {
            if execution.phase == ExecutionPhase::Stopping {
                return Ok(());
            }
            match handle.interrupt_execution(execution.id.clone()).await {
                Ok(_) => return Ok(()),
                // 目标在 actor 处理命令前退出：重读，但不回退为取消当前轮。
                Err(ThreadError::InvalidIdentity) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        if running.is_some() || scheduled.is_some() {
            // 该轮仍在等待自己的 execution；前序或其他 execution 不属于该回执。
            continue;
        }
        if let ReviewTurnIdentity::Input(id) = identity
            && snapshot
                .inputs
                .iter()
                .any(|entry| entry.input.id == *id && entry.state == InputState::Pending)
        {
            match handle.discard_input(id.clone()).await {
                Ok(_) => return Ok(()),
                Err(
                    ThreadError::InvalidIdentity
                    | ThreadError::InputConsumed
                    | ThreadError::InputInUse,
                ) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        // 目标可能已结束；调用者仍须从 SQLite 查证真实终态。
        return Ok(());
    }
    Err(ThreadError::Closed.into())
}

async fn wait_review_tool_cleanup(handle: &AgentHost, turn_id: &str) -> Result<()> {
    // Turn 可以先发布终态、随后等待被取消的托管任务退出。
    let mut snapshots = handle.subscribe();
    let pending: Vec<_> = handle
        .snapshot()
        .tasks
        .values()
        .filter(|task| {
            task.turn_id == turn_id && !task.status.is_terminal() && !task.cancel_requested
        })
        .map(|task| task.id.clone())
        .collect();
    // 处理自然结束与停止交错时仍由本轮拥有的后台任务；不碰其他轮次。
    for task_id in pending {
        handle.cancel_task(task_id).await?;
    }
    while let Some(snapshot) = snapshots.next().await {
        if let Some(failure) = snapshot.tool_cleanup.failures.first() {
            return Err(RuntimeError::InvalidInput(format!(
                "审查工具 {} 清理失败：{}",
                failure.tool_id, failure.error
            )));
        }
        let execution = snapshot
            .execution
            .as_ref()
            .is_some_and(|execution| execution.turn_id.as_deref() == Some(turn_id));
        let running_tool = snapshot
            .tasks
            .values()
            .any(|task| task.turn_id == turn_id && !task.status.is_terminal());
        if !execution && !running_tool && snapshot.tool_cleanup.pending == 0 {
            // 已收到任务终态；刷新最后的 SDK effect，不让 Job 先于其工具历史交出所有权。
            handle.flush().await?;
            return Ok(());
        }
    }
    Err(ThreadError::Closed.into())
}
