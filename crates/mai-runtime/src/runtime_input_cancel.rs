//! 产品取消身份映射：已执行的 Turn 与尚未执行的受理输入有不同的 PL 生命周期。
//!
//! 只有 SDK 自己形成的事实才算取消成功。Turn 的用户停止续跑点由
//! [`any_agent::AgentHost::interrupt_execution`] 按真实 execution 身份形成
//! （`ThreadHandle::interrupt_turn` 只暂停执行、`cancel_running_turn` 还要求活跃 run，
//! 两者都不落 `UserStop` 事实），未消费输入由 `discard_input` 形成 `Discarded`。
//! 所以本模块先把产品目标映射成可核对的 SDK 动作，再执行并检查回执，不用“看起来停了”
//! 冒充取消，也不回退成停止当前轮。

use any_agent::{
    AgentHost, ThreadError, TurnState, thread::{ThreadSnapshot, input::InputState},
};

use crate::{Result, RuntimeError};

/// 一次产品取消目标在 SDK 控制面上可表达的动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CancelPlan {
    /// 按真实 execution 身份中断该 Turn，并丢弃它尚未消费的输入。
    StopExecution {
        execution_id: String,
        input_id: Option<String>,
    },
    /// 目标只是尚未被消费的受理输入。
    DiscardInput { input_id: String },
    /// Turn 仍在运行，但会话没有可核对的 execution 身份。
    Unaddressable { turn_id: String },
    /// 目标已完成或不属于该会话：幂等结束，不取消其他 Turn。
    Finished,
}

/// 只读地把 `target`（`TurnId` 或 `InputId`）映射成 SDK 动作。
///
/// 冷会话可以先按它判断是否需要打开写端，从而在没有任何事实可表达时不触碰会话。
pub(crate) fn plan(state: &ThreadSnapshot, target: &str) -> CancelPlan {
    if let Some(turn) = running_turn(state, target) {
        return match state
            .execution
            .as_ref()
            .filter(|execution| execution.turn_id.as_deref() == Some(turn.turn_id.as_str()))
        {
            Some(execution) => CancelPlan::StopExecution {
                execution_id: execution.id.clone(),
                input_id: turn.input_id.clone(),
            },
            None => CancelPlan::Unaddressable {
                turn_id: turn.turn_id.clone(),
            },
        };
    }
    match pending_input(state, target) {
        Some(input_id) => CancelPlan::DiscardInput { input_id },
        None => CancelPlan::Finished,
    }
}

/// 执行计划：每个分支都只经 SDK 控制面表达，失败原样传播。
pub(crate) async fn apply(handle: &AgentHost, plan: CancelPlan) -> Result<()> {
    match plan {
        CancelPlan::StopExecution {
            execution_id,
            input_id,
        } => {
            match handle.interrupt_execution(execution_id).await {
                Ok(_) => {}
                // 身份已失效时 SDK 没有形成任何事实，不能当作取消成功。
                Err(ThreadError::InvalidIdentity) => {
                    return Err(RuntimeError::InvalidInput(
                        "取消时 SDK execution 身份已失效，未形成用户停止事实".into(),
                    ));
                }
                Err(error) => return Err(error.into()),
            }
            // 被中断 Turn 若仍有未消费的输入，一并丢弃，避免续跑再次选中。
            if let Some(input_id) = input_id {
                discard_if_pending(handle, &input_id).await?;
            }
            Ok(())
        }
        CancelPlan::DiscardInput { input_id } => {
            handle.discard_input(input_id).await?;
            Ok(())
        }
        CancelPlan::Unaddressable { turn_id } => Err(RuntimeError::InvalidInput(format!(
            "Turn `{turn_id}` 没有可核对的 SDK execution 身份，无法表达用户停止"
        ))),
        CancelPlan::Finished => Ok(()),
    }
}

/// 常驻 owner 的公共取消入口：按当前快照计划并执行。
pub(crate) async fn cancel(handle: &AgentHost, target: &str) -> Result<()> {
    let plan = plan(&handle.snapshot(), target);
    apply(handle, plan).await
}

fn running_turn<'a>(
    state: &'a ThreadSnapshot,
    target: &str,
) -> Option<&'a any_agent::thread::TurnRecord> {
    state.turns.iter().rev().find(|turn| {
        turn.state == TurnState::Running
            && (turn.turn_id == target || turn.input_id.as_deref() == Some(target))
    })
}

fn pending_input(state: &ThreadSnapshot, target: &str) -> Option<String> {
    state
        .inputs
        .iter()
        .find(|record| record.input.id == target && record.state == InputState::Pending)
        .map(|record| record.input.id.clone())
}

async fn discard_if_pending(handle: &AgentHost, input_id: &str) -> Result<()> {
    if pending_input(&handle.snapshot(), input_id).is_some() {
        handle.discard_input(input_id.to_owned()).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use any_agent::{
        context::OpaquePayload,
        thread::input::{InputState, ThreadInput},
    };
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn cancellation_of_an_accepted_input_without_a_turn_discards_that_input() {
        let owner = AgentHost::start_current("cancel-input".into(), None).unwrap();
        owner
            .submit_input(
                ThreadInput {
                    id: "queued".into(),
                    purpose: any_agent::thread::input::InputPurpose::Queued,
                    payload: OpaquePayload::new("text/plain", 1, "queued").unwrap(),
                    context: vec![],
                },
                None,
            )
            .await
            .unwrap();
        owner
            .submit_input(
                ThreadInput {
                    id: "keep".into(),
                    purpose: any_agent::thread::input::InputPurpose::Queued,
                    payload: OpaquePayload::new("text/plain", 1, "keep").unwrap(),
                    context: vec![],
                },
                None,
            )
            .await
            .unwrap();
        cancel(&owner, "queued").await.unwrap();
        let snapshot = owner.snapshot();
        assert_eq!(
            (
                snapshot
                    .inputs
                    .iter()
                    .map(|input| (input.input.id.as_str(), input.state.clone()))
                    .collect::<Vec<_>>(),
                snapshot
                    .terminal_inputs
                    .iter()
                    .map(|input| (input.id.as_str(), input.state.clone()))
                    .collect::<Vec<_>>()
            ),
            (
                vec![("keep", InputState::Pending)],
                vec![("queued", InputState::Discarded)]
            )
        );
    }
}
