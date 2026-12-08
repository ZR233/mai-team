use std::sync::Arc;

use any_agent::{
    context::{ContextContent, ContextRecord, ContextSource},
    thread::{ThreadEffectBatch, current::RuntimeEpoch, journal::ContextChange},
};
use mai_protocol::{ThreadContentLifecycle, ThreadTextItem, Turn, TurnState};
use pretty_assertions::assert_eq;
use serde_json::json;

use crate::session_history::SessionHistory;

use super::*;

fn source_run(
    id: Uuid,
    project: ProjectId,
    reviewer: AgentId,
    input: Option<&str>,
) -> ProjectReviewRunDetail {
    serde_json::from_value(json!({
        "id": id, "project_id": project, "reviewer_agent_id": reviewer, "input_id": input,
        "started_at": "2026-01-01T00:00:00Z", "status": "running"
    }))
    .unwrap()
}

#[test]
fn review_window_and_detail_refuse_neighbor_input_even_inside_the_same_effect() {
    let run = source_run(
        Uuid::new_v4(),
        Uuid::new_v4(),
        AgentId::new_v4(),
        Some("new-input"),
    );
    let source = ReviewTimeline::from_detail(run).source;
    let records = [
        ("previous-turn", "old private content"),
        ("current-turn", "scoped content"),
    ]
    .map(|(turn, text)| ContextRecord {
        id: format!("{turn}-message"),
        turn_id: Some(turn.into()),
        source: ContextSource::User,
        content: vec![ContextContent::Text {
            text: Arc::from(text),
        }],
        tool_calls: Vec::new(),
        tool_data: Default::default(),
    });
    let event = HistoryEffect {
        cursor: 1,
        runtime_epoch: RuntimeEpoch::new(),
        effect: Arc::new(ThreadEffectBatch {
            context: Some(ContextChange::Append {
                revision: 1,
                records: records.to_vec().into(),
            }),
            ..Default::default()
        }),
    };
    let page = effect_page(
        &source,
        None,
        TimelineEffects {
            durable_through: 1,
            events: vec![TimelineEffect::Selected(event.clone())],
            ..Default::default()
        },
        40,
        None,
        Selection::Turn(Some("current-turn")),
    )
    .unwrap();
    let visible = page
        .rows
        .iter()
        .map(|row| (row.source_position, row.turn_id.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(visible, vec![(2, Some("current-turn"))]);
    let foreign = Anchor {
        sequence: 1,
        position: 1,
    };
    assert!(
        effect_detail(
            &source,
            foreign,
            &event,
            0,
            &Selection::Turn(Some("current-turn"))
        )
        .is_err()
    );
}

#[tokio::test]
async fn review_switches_to_retained_archive_without_reinterpreting_active_source_coordinates() {
    let temp = tempfile::tempdir().unwrap();
    // 不创建 Agent 或会话目录，归档读取不能依赖二者。
    let sessions = SessionHistory::new(temp.path().to_owned());
    let project = Uuid::new_v4();
    let reviewer = AgentId::new_v4();
    let run_id = Uuid::new_v4();
    let waiting = ReviewTimeline::from_detail(source_run(run_id, project, reviewer, None))
        .page(&sessions, None, None, 40)
        .await
        .unwrap();
    assert!(matches!(
        waiting.availability,
        TimelineAvailability::Waiting
    ));
    assert!(waiting.rows.is_empty());
    let live = ReviewTimeline::from_detail(source_run(run_id, project, reviewer, Some("input-1")));
    let stale_detail = live.source.detail(1, 1);
    let stale_source = stale_detail.rsplit('/').next().unwrap();
    let stale_before = Before {
        cut: 2,
        anchor: Anchor {
            sequence: 2,
            position: 0,
        },
    }
    .encode(&live.source.anchor_scope);
    let active = live.page(&sessions, None, None, 40).await.unwrap();

    let mut retained = source_run(run_id, project, reviewer, Some("input-1"));
    retained.summary.status = ProjectReviewRunStatus::Succeeded;
    let body = "完成".repeat(11_000);
    let thread = reviewer.to_string();
    let turn = "stable-turn".to_owned();
    let history_turn = Turn {
        id: turn.clone(),
        thread_id: thread.clone(),
        input_id: Some("input-1".into()),
        revision: 42,
        updated_at: 1,
        state: TurnState::Queued(mai_protocol::QueuedTurnState { queued_at: 1 }),
    };
    retained.history = Some(ThreadTurnHistory {
        turn: history_turn,
        context_disposition: Default::default(),
        items: vec![ThreadItem::new(
            "final".into(),
            thread,
            turn,
            0,
            42,
            1,
            1,
            ThreadItemState::Text(ThreadTextItem::new(
                ThreadTextChannel::Final,
                body.clone(),
                vec![],
                ThreadContentLifecycle::completed(1),
            )),
        )],
    });
    let rebuild = || ReviewTimeline::from_detail(retained.clone());
    let refresh = rebuild()
        .page(&sessions, None, Some(&active.refresh_cursor), 40)
        .await
        .unwrap();
    assert_eq!(
        (refresh.consistency, refresh.rows.len()),
        (TimelineConsistency::ReloadRequired, 0)
    );
    assert!(matches!(
        rebuild().detail(&sessions, stale_source, 0).await,
        Err(RuntimeError::TimelineSourceChanged)
    ));
    assert!(matches!(
        rebuild()
            .page(&sessions, Some(&stale_before), None, 40)
            .await,
        Err(RuntimeError::TimelineSourceChanged)
    ));
    let foreign = ReviewTimeline::from_detail(source_run(
        Uuid::new_v4(),
        project,
        reviewer,
        Some("input-2"),
    ));
    assert!(
        foreign
            .page(&sessions, None, Some(&active.refresh_cursor), 40)
            .await
            .is_err()
    );
    let archive = rebuild().page(&sessions, None, None, 40).await.unwrap();
    let token = archive.rows[0]
        .detail
        .as_deref()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    assert!(rebuild().detail(&sessions, token, 1).await.is_err());
    let first = rebuild().detail(&sessions, token, 0).await.unwrap();
    let second = rebuild().detail(&sessions, token, 32_766).await.unwrap();
    let last = rebuild().detail(&sessions, token, 65_532).await.unwrap();
    let actual = format!(
        "{}{}{}",
        first.result.unwrap(),
        second.result.unwrap(),
        last.result.unwrap()
    );
    assert_eq!(
        (
            first.next_offset,
            second.next_offset,
            last.next_offset,
            Sha256::digest(actual)
        ),
        (Some(32_766), Some(65_532), None, Sha256::digest(body)),
    );
}
