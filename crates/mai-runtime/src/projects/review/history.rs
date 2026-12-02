//! 从短期会话租约读取 Review 输入、完整轮次与累计用量。

use any_agent::thread::{
    TurnState,
    input::{InputChange, InputState},
};
use mai_protocol::ProjectReviewHistoryStatus;
use mai_sessions::{HistoryEvent, SessionReadLease};

use super::runs::ReviewRunSnapshot;
use crate::{
    Result, RuntimeError,
    session_history::{EffectWindow, effects_before},
    thread_projection::{
        project_completed_turn, project_turn_history_from_effects, project_usage_snapshot,
    },
};

pub(crate) async fn snapshot(
    reader: &SessionReadLease,
    input: Option<&str>,
) -> Result<ReviewRunSnapshot> {
    let thread = reader.agent_id().to_string();
    let mut effects = Vec::new();
    let mut before_sequence = None;
    let history = loop {
        let page = effects_before(
            reader,
            EffectWindow {
                before_sequence,
                limit: 200,
            },
        )
        .await?;
        let reached_input = input.is_some_and(|id| page.effects.iter().any(|event| {
            event.export.effect.inputs.iter().any(|change| matches!(change, InputChange::Accepted(record) if record.input.id == id))
        }));
        effects.extend(page.effects);
        let mut found = project_turn_history_from_effects(&thread, &effects)
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
            .into_iter()
            .find(|history| input.is_none_or(|id| history.turn.input_id.as_deref() == Some(id)));
        if (reached_input || page.next_before_sequence.is_none())
            && let Some(record) = effects.iter().find_map(|event| {
                event.export.effect.turn.as_ref().filter(|turn| {
                    turn.state != TurnState::Running
                        && input.is_none_or(|id| turn.input_id.as_deref() == Some(id))
                })
            })
            && found
                .as_ref()
                .is_none_or(|history| history.turn.id != record.turn_id)
        {
            found = project_completed_turn(&thread, &effects, &record.turn_id)
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
        }
        match page.next_before_sequence {
            Some(next) if found.is_none() && !reached_input => before_sequence = Some(next),
            _ => break found,
        }
    };
    let history_status = if input.is_some_and(|id| accepted_without_turn(&effects, id)) {
        ProjectReviewHistoryStatus::NotStarted
    } else {
        ProjectReviewHistoryStatus::Available
    };
    let usage = effects
        .first()
        .map(|event| {
            project_usage_snapshot(
                &event.export.state.usage_summary,
                event.export.effect.committed_at,
            )
        })
        .unwrap_or_default();
    Ok(ReviewRunSnapshot {
        usage,
        history,
        history_status,
    })
}

fn accepted_without_turn(effects: &[HistoryEvent], input: &str) -> bool {
    let mut accepted = false;
    for event in effects {
        let effect = &event.export.effect;
        if effect
            .turn
            .as_ref()
            .is_some_and(|turn| turn.input_id.as_deref() == Some(input))
        {
            return false;
        }
        for change in effect.inputs.iter() {
            match change {
                InputChange::Accepted(record) if record.input.id == input => {
                    if matches!(record.state, InputState::Consumed { .. }) {
                        return false;
                    }
                    accepted = true;
                }
                InputChange::Transition {
                    id,
                    state: InputState::Consumed { .. },
                    ..
                } if id == input => return false,
                InputChange::Accepted(_) | InputChange::Transition { .. } => {}
            }
        }
    }
    accepted
}

#[cfg(test)]
mod tests {
    use super::*;
    use any_agent::{
        context::OpaquePayload,
        thread::{
            HistoryExport, ThreadEffectBatch, ThreadSnapshot, TurnRecord, TurnState,
            current::RuntimeEpoch,
            input::{InputPurpose, InputRecord, ThreadInput},
        },
    };
    use std::sync::Arc;

    #[test]
    fn queued_input_differs_from_missing_and_from_its_started_turn() {
        let epoch = RuntimeEpoch::new();
        let event = |mut effect: ThreadEffectBatch, sequence: u64| {
            effect.sequence = sequence;
            HistoryEvent {
                cursor: sequence,
                runtime_epoch: epoch,
                export: Arc::new(HistoryExport {
                    effect: Arc::new(effect),
                    state: ThreadSnapshot {
                        commit_sequence: sequence,
                        ..Default::default()
                    },
                    output_claim: None,
                }),
            }
        };
        let mut history = vec![event(
            ThreadEffectBatch {
                inputs: vec![InputChange::Accepted(InputRecord {
                    accepted_sequence: 1,
                    ordinal: 1,
                    revision: 1,
                    state: InputState::Pending,
                    input: ThreadInput {
                        id: "queued".into(),
                        purpose: InputPurpose::Queued,
                        payload: OpaquePayload::text("Review"),
                        context: vec![],
                    },
                })]
                .into(),
                ..Default::default()
            },
            1,
        )];
        assert!(accepted_without_turn(&history, "queued"));
        assert!(!accepted_without_turn(&history, "missing"));
        history.insert(
            0,
            event(
                ThreadEffectBatch {
                    turn: Some(TurnRecord {
                        turn_id: "opaque-turn".into(),
                        input_id: Some("queued".into()),
                        state: TurnState::Running,
                        elapsed_ms: None,
                        model_steps: 0,
                    }),
                    ..Default::default()
                },
                2,
            ),
        );
        assert!(!accepted_without_turn(&history, "queued"));
    }
}
