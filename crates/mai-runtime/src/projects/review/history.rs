//! 从短期会话租约读取 Review 输入、完整轮次与累计用量。

use any_agent::thread::{
    TurnState,
    input::{InputChange, InputState},
};
use mai_protocol::ProjectReviewHistoryStatus;
use mai_sessions::{HistoryEffect, HistoryQuery, SessionReadLease, SessionStoreError};

use super::{
    identity::{ReviewTurnIdentity, archived_turn_matches},
    runs::ReviewRunSnapshot,
};
use crate::{
    Result,
    session_history::{EffectWindow, effects_before},
    thread_projection::{project_completed_turn, project_usage_snapshot},
};

pub(crate) async fn snapshot(
    reader: &SessionReadLease,
    identity: Option<&ReviewTurnIdentity>,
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
        effects.extend(page.effects);
        // Input 身份回到受理输入所在页；Turn 身份回到该 turn 的首帧（Running）。
        // 只看最新一页会让长轮次被截断、也会漏掉不在最新页的终态。
        let reached_identity = match identity {
            Some(ReviewTurnIdentity::Input(id)) => effects.iter().any(|event| {
                event.effect.inputs.iter().any(|change| {
                    matches!(change, InputChange::Accepted(record) if record.input.id == *id)
                })
            }),
            Some(ReviewTurnIdentity::Turn(id)) => {
                effects.iter().any(|event| {
                    event.effect.turn.as_ref().is_some_and(|turn| {
                        turn.turn_id == *id && turn.state == TurnState::Running
                    })
                }) || page.next_before_sequence.is_none()
            }
            None => false,
        };
        // 先用 Run 已绑定的 input 找到确切终态轮次，不为每一页重复解码所有候选轮次。
        let terminal = effects.iter().find_map(|event| {
            event.effect.turn.as_ref().filter(|turn| {
                turn.state != TurnState::Running
                    && identity.is_some_and(|identity| {
                        archived_turn_matches(
                            identity,
                            &turn.turn_id,
                            turn.input_id.as_deref(),
                        )
                    })
            })
        });
        if let Some(record) = terminal
            && (reached_identity
                || page.next_before_sequence.is_none()
                || effects.iter().any(|event| {
                    event.effect.turn.as_ref().is_some_and(|turn| {
                        turn.turn_id == record.turn_id && turn.state == TurnState::Running
                    })
                }))
        {
            break project_completed_turn(&thread, &effects, &record.turn_id)
                .map_err(|error| SessionStoreError::Invalid(error.to_string()))?;
        }
        match page.next_before_sequence {
            Some(next) if identity.is_some() && !reached_identity => before_sequence = Some(next),
            _ => break None,
        }
    };
    let history_status = if matches!(identity, Some(ReviewTurnIdentity::Input(id)) if accepted_without_turn(&effects, id)) {
        ProjectReviewHistoryStatus::NotStarted
    } else {
        ProjectReviewHistoryStatus::Available
    };
    let usage = match effects.first() {
        Some(latest) => {
            // 用首批最新 effect 的游标固定用量来源，后续提交不会改变本次窗口。
            let page = reader
                .history(HistoryQuery {
                    after: latest.cursor - 1,
                    through: Some(latest.cursor),
                    limit: 1,
                })
                .await?;
            let event = page.events.first().ok_or_else(|| {
                SessionStoreError::Invalid("Review 历史窗口缺少已提交的用量快照".into())
            })?;
            project_usage_snapshot(
                &event.export.state.usage_summary,
                latest.effect.committed_at,
            )
        }
        None => Default::default(),
    };
    Ok(ReviewRunSnapshot {
        usage,
        history,
        history_status,
    })
}

fn accepted_without_turn(effects: &[HistoryEffect], input: &str) -> bool {
    let mut accepted = false;
    for event in effects {
        let effect = &event.effect;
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
    use crate::RuntimeError;
    use any_agent::{
        context::OpaquePayload,
        thread::{
            ThreadEffectBatch, ThreadSnapshot, TurnRecord,
            current::RuntimeEpoch,
            input::{InputPurpose, InputRecord, ThreadInput},
        },
    };
    use mai_sessions::SessionStores;
    use pretty_assertions::assert_eq;
    use rusqlite::{Connection, params};
    use std::sync::Arc;

    #[tokio::test]
    async fn review_history_spans_pages_without_reading_older_views() {
        let directory = tempfile::tempdir().unwrap();
        let stores = SessionStores::new(directory.path().to_owned());
        let id = mai_protocol::AgentId::new_v4();
        stores.open(id).await.unwrap().close().await.unwrap();
        let thread = id.to_string();
        let epoch = RuntimeEpoch::new().to_string();
        let archive_path = directory
            .path()
            .join("any-agent-v1")
            .join("agents")
            .join(&thread)
            .join("archive-v2.sqlite3");
        let mut db = Connection::open(archive_path).unwrap();
        let tx = db.transaction().unwrap();
        // 起始 effect 在第二页，终态后的提交携带本次窗口的累计用量。
        let latest = 201_i64;
        for cursor in 1..=latest {
            let sequence = u64::try_from(cursor).unwrap();
            let effect = ThreadEffectBatch {
                thread_id: thread.clone(),
                sequence,
                committed_at: 1_760_000_000 + cursor,
                turn: match sequence {
                    1 => Some((TurnState::Running, None)),
                    200 => Some((TurnState::Cancelled, Some(42))),
                    _ => None,
                }
                .map(|(state, elapsed_ms)| TurnRecord {
                    state,
                    elapsed_ms,
                    input_id: Some("review-input".into()),
                    turn_id: "review-turn".into(),
                    model_steps: 0,
                }),
                ..Default::default()
            };
            let mut view = ThreadSnapshot {
                commit_sequence: sequence,
                ..Default::default()
            };
            view.usage_summary.totals.prompt_tokens = sequence * 10;
            tx.execute(
                "INSERT INTO events (cursor, runtime_epoch, sequence, effect, view)
                VALUES (?1, ?2, ?1, ?3, ?4)",
                params![
                    cursor,
                    epoch,
                    serde_json::to_vec(&effect).unwrap(),
                    serde_json::to_vec(&view).unwrap(),
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let reader = stores.read(id).await.unwrap();
        let query = HistoryQuery {
            limit: latest as usize,
            ..HistoryQuery::default()
        };
        let mut full = reader.history(query).await.unwrap().events;
        full.reverse();
        let head = &full[0].export;
        let expected_usage =
            project_usage_snapshot(&head.state.usage_summary, head.effect.committed_at);
        let canonical_effects = full
            .into_iter()
            .map(|event| HistoryEffect {
                cursor: event.cursor,
                runtime_epoch: event.runtime_epoch,
                effect: Arc::clone(&event.export.effect),
            })
            .collect::<Vec<_>>();
        let expected_history = project_completed_turn(&thread, &canonical_effects, "review-turn")
            .unwrap()
            .unwrap();
        db.execute("UPDATE events SET view = x'00' WHERE cursor < ?1", [latest])
            .unwrap();
        assert!(matches!(
            reader.history(query).await,
            Err(SessionStoreError::Json(_))
        ));
        let actual = snapshot(&reader, Some(&crate::projects::review::identity::ReviewTurnIdentity::Input("review-input".to_owned()))).await.unwrap();
        assert_eq!(
            (actual.usage, actual.history, actual.history_status),
            (
                expected_usage,
                Some(expected_history),
                ProjectReviewHistoryStatus::Available,
            ),
        );

        db.execute(
            "UPDATE events SET view = ?1 WHERE cursor = ?2",
            params![
                serde_json::to_vec(&ThreadSnapshot::default()).unwrap(),
                latest
            ],
        )
        .unwrap();
        assert!(matches!(
            snapshot(&reader, Some(&crate::projects::review::identity::ReviewTurnIdentity::Input("review-input".to_owned()))).await,
            Err(RuntimeError::SessionStore(SessionStoreError::Invalid(_)))
        ));
    }

    #[test]
    fn queued_input_differs_from_missing_and_from_its_started_turn() {
        let epoch = RuntimeEpoch::new();
        let event = |mut effect: ThreadEffectBatch, sequence: u64| {
            effect.sequence = sequence;
            HistoryEffect {
                cursor: sequence,
                runtime_epoch: epoch,
                effect: Arc::new(effect),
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
