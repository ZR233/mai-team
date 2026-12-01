//! Review Run 的终态来自 PL History 的轮次及输入事实。

use mai_protocol::{AgentId, ProjectReviewHistoryStatus};
use pl_studio_runtime::history::{
    HistoryBusinessRowHead, HistoryDemand, HistoryEventKind, HistoryEventsQuery, HistoryReader,
    HistorySource, HistoryTurnState,
};

use super::runs::ReviewRunSnapshot;
use crate::{Result, RuntimeError, thread_projection::read_turn};

/// 同一 Review 输入只允许一次正文修复；冷恢复可由原输入准确查回修复输入。
pub(crate) fn repair_input_id(original: &str) -> String {
    const NAMESPACE: uuid::Uuid = uuid::Uuid::from_u128(0x6d616900_00000000_00000000_00000002);
    uuid::Uuid::new_v5(&NAMESPACE, original.as_bytes()).to_string()
}

pub(crate) async fn snapshot(
    reader: &HistoryReader,
    agent: AgentId,
    input_id: &str,
) -> Result<ReviewRunSnapshot> {
    let cut = reader.capture().await?;
    let thread_id = agent.to_string();
    let mut cursor = None;
    loop {
        let page = reader
            .turns_page(Some(cut.clone()), cursor, HistoryDemand::default())
            .await?;
        for entry in page.entries {
            let HistoryBusinessRowHead::Turn(head) = entry.head else {
                return Err(RuntimeError::InvalidInput(
                    "PL history returned a non-turn row".into(),
                ));
            };
            if head.input_id.as_deref() != Some(input_id) {
                continue;
            }
            match head.state {
                HistoryTurnState::Completed
                | HistoryTurnState::Cancelled
                | HistoryTurnState::Failed
                | HistoryTurnState::BudgetLimited => {
                    return Ok(ReviewRunSnapshot {
                        input_accepted: true,
                        history: Some(
                            read_turn(reader, &thread_id, &head, &cut)
                                .await
                                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?,
                        ),
                        ..Default::default()
                    });
                }
                HistoryTurnState::Queued | HistoryTurnState::Running => {
                    return Ok(ReviewRunSnapshot {
                        input_accepted: true,
                        ..Default::default()
                    });
                }
                HistoryTurnState::Unknown => {
                    return Err(RuntimeError::InvalidInput(format!(
                        "unknown PL state for review turn `{}`",
                        head.turn_id
                    )));
                }
            }
        }
        let Some(next) = page.next else { break };
        cursor = Some(next);
    }
    // 受理、消费和丢弃共用原始输入来源。只有已经丢弃且没有轮次的输入可归档为未启动。
    let legacy = reader
        .legacy_input_head(input_id, Some(cut.clone()))
        .await?;
    let mut accepted = false;
    let mut discarded = false;
    if let Some(legacy) = legacy {
        use pl_core::thread::input::InputState;
        accepted = true;
        match legacy.state {
            InputState::Pending => {}
            InputState::Discarded => discarded = true,
            InputState::Consumed { .. } => {
                return Ok(ReviewRunSnapshot {
                    input_accepted: true,
                    ..Default::default()
                });
            }
        }
    }
    let mut cursor = None;
    loop {
        let page = reader
            .events_page(
                HistoryEventsQuery::Source {
                    source: HistorySource::Input {
                        input_id: input_id.to_owned(),
                    },
                },
                Some(cut.clone()),
                cursor,
                HistoryDemand::default(),
            )
            .await?;
        for event in page.entries {
            if event.kind == HistoryEventKind::InputAccepted {
                accepted = true;
            } else if event.kind == HistoryEventKind::InputDiscarded {
                discarded = true;
            } else if event.kind == HistoryEventKind::InputConsumed {
                return Ok(ReviewRunSnapshot {
                    input_accepted: true,
                    ..Default::default()
                });
            }
        }
        let Some(next) = page.next else { break };
        cursor = Some(next);
    }
    Ok(ReviewRunSnapshot {
        input_accepted: accepted,
        history_status: if accepted && discarded {
            ProjectReviewHistoryStatus::NotStarted
        } else {
            ProjectReviewHistoryStatus::Available
        },
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pl_studio_runtime::{
        NativeSessionHost, NativeSessionOptions, NativeSessionStart, native_text_input,
    };
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn only_the_durably_discarded_review_input_can_archive_without_a_turn() {
        let data = tempfile::tempdir().unwrap();
        let host = NativeSessionHost::open(&data.path().join("ledger"))
            .await
            .unwrap();
        let agent = AgentId::new_v4();
        let session = host
            .open_session(NativeSessionOptions {
                thread_id: agent.to_string(),
                root_thread_id: agent.to_string(),
                directory: data.path().join("reviewer"),
                start: NativeSessionStart::Fresh,
                resources: None,
            })
            .await
            .unwrap();
        for id in ["discarded", "pending"] {
            session
                .thread()
                .submit_input(native_text_input(id.into(), id.into()).unwrap(), None)
                .await
                .unwrap();
        }
        crate::runtime_input_cancel::cancel(session.thread(), "discarded")
            .await
            .unwrap();
        session.flush_history().await.unwrap();
        let reader = session.history();
        let mut outcomes = Vec::new();
        for id in ["discarded", "pending", "missing"] {
            let facts = snapshot(&reader, agent, id).await.unwrap();
            assert!(facts.history.is_none());
            outcomes.push(facts.history_status);
        }
        assert_eq!(
            outcomes,
            [
                ProjectReviewHistoryStatus::NotStarted,
                ProjectReviewHistoryStatus::Available,
                ProjectReviewHistoryStatus::Available,
            ]
        );
        session.close().await.unwrap();
        host.close().await.unwrap();
    }
}
