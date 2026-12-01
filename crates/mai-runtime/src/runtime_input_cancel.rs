//! 产品取消身份映射：已执行的 Turn 与尚未执行的受理输入有不同的 PL 生命周期。

use crate::Result;
use pl_core::thread::{ThreadError, ThreadHandle, TurnState, input::InputState};

pub(crate) async fn cancel(handle: &ThreadHandle, target: &str) -> Result<()> {
    let mut updates = handle.subscribe();
    let mut input = target.to_owned();
    let mut stopped_turn = None;
    while let Some(state) = updates.next().await {
        let active = state.turns.iter().rev().find(|turn| {
            turn.state == TurnState::Running
                && (turn.turn_id == target || turn.input_id.as_deref() == Some(target))
        });
        if let Some(active) = active {
            if let Some(input_id) = &active.input_id {
                input.clone_from(input_id);
            }
            if stopped_turn.as_deref() != Some(active.turn_id.as_str()) {
                match handle.interrupt_turn(Some(active.turn_id.clone())).await {
                    Ok(_) => stopped_turn = Some(active.turn_id.clone()),
                    Err(ThreadError::InvalidIdentity) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if state
            .inputs
            .iter()
            .any(|record| record.input.id == input && record.state == InputState::Pending)
        {
            // 输入可能刚被原生驱动取走。等待新的快照，再只中断与目标关联的轮次。
            match handle.discard_input(input.clone()).await {
                Ok(_) if active.is_none() => return Ok(()),
                Ok(_) => continue,
                Err(
                    ThreadError::InputInUse
                    | ThreadError::InputConsumed
                    | ThreadError::InvalidIdentity,
                ) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        if active.is_none() {
            return Ok(());
        }
    }
    Err(ThreadError::Closed.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pl_core::{
        context::OpaquePayload,
        thread::input::{InputPurpose, InputState, ThreadInput},
    };
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn cancellation_of_an_accepted_input_without_a_turn_discards_that_input() {
        let owner = ThreadHandle::start_current("cancel-input".into(), None).unwrap();
        owner
            .submit_input(
                ThreadInput {
                    id: "queued".into(),
                    purpose: InputPurpose::Message,
                    payload: OpaquePayload::text("queued"),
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
                    purpose: InputPurpose::Message,
                    payload: OpaquePayload::text("keep"),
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
