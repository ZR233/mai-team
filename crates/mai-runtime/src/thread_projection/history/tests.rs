//! 真实 PL History 存储的冷读与正文完整性回归。

use super::*;
use pl_studio_runtime::{
    CompletedTurnState, ThreadContentLifecycle, ThreadTextChannel, ThreadTextItem, TurnCompletion,
    TurnState,
    history::{
        EventPayloadEnvelope, HistoryBodyRole, HistoryDelivery, HistoryEntityKind,
        HistoryEntityState, HistoryEvent, HistoryEventKind, HistoryEventMeta, HistoryLimits,
        HistoryStore, HistoryTurnState, PendingBody, pack_bodies,
    },
};
use pretty_assertions::assert_eq;
use serde_json::json;

fn visible_events(store: &HistoryStore, id: &str, text: &str) -> Vec<HistoryEvent> {
    let turn = Turn {
        input_id: Some(format!("input-{id}")),
        id: id.into(),
        thread_id: "thread".into(),
        revision: 7,
        state: TurnState::Completed(CompletedTurnState::new(Some(1), 2, TurnCompletion::Normal)),
        updated_at: 2,
    };
    let mut message = HistoryEvent::new(
        format!("message-{id}"),
        HistoryEventKind::TextCompleted,
        HistoryTimelineRole::Boundary,
        2000,
    );
    message.turn_id = Some(id.into());
    message.entity_id = Some(format!("text-{id}"));
    message.payload_schema = "anywork.event/1".into();
    let bodies = pack_bodies(
        &mut message,
        vec![PendingBody::new(
            "text.body",
            HistoryBodyRole::Body,
            Some("text/plain".into()),
            text.as_bytes().to_vec(),
        )],
        store.database_id(),
    )
    .unwrap();
    message.payload_json = serde_json::to_string(&EventPayloadEnvelope {
        contract: "anywork.event/1".into(),
        item_type: "text".into(),
        meta: HistoryEventMeta {
            entity_id: format!("text-{id}"),
            entity_kind: HistoryEntityKind::Text,
            delivery: HistoryDelivery::Foreground,
            state: HistoryEntityState::KnownTerminal {
                outcome: pl_studio_runtime::ChatTerminalOutcome::Completed,
            },
            started_at: Some(1000),
            finished_at: Some(2000),
            text_channel: Some(ThreadTextChannel::Final),
            model_recovery: None,
            single_visibility: None,
            presentation_contract: None,
            source_order: None,
            content_present: Some(true),
            wait: None,
            tool: None,
        },
        data: json!({"channel":"final", "attachments":[], "outcome":turn_text_state()}),
        bodies,
        source_order: None,
        turn_id: Some(id.into()),
        captured_at: None,
    })
    .unwrap();
    let head = HistoryTurnHead {
        turn_id: id.into(),
        input_id: turn.input_id.clone(),
        run_id: None,
        state: HistoryTurnState::Completed,
        phase: None,
        context_disposition: mai_protocol::ThreadContextDisposition::Active,
        queued_at: None,
        started_at: Some(1000),
        finished_at: Some(2000),
        updated_at: 2000,
        detail_event_id: Some(format!("terminal-{id}")),
    };
    let mut terminal = HistoryEvent::new(
        format!("terminal-{id}"),
        HistoryEventKind::TurnEnded,
        HistoryTimelineRole::Hidden,
        2000,
    );
    terminal.turn_id = Some(id.into());
    terminal.row_scope = Some(pl_studio_runtime::history::HistoryBusinessRowScope::Turn);
    terminal.row_key = Some(format!("turn:{id}"));
    terminal.is_anchor = true;
    terminal.payload_schema = "anywork.turn/1".into();
    let bodies = pack_bodies(
        &mut terminal,
        vec![PendingBody::new(
            "turn_detail",
            HistoryBodyRole::CanonicalPayload,
            Some("application/json".into()),
            serde_json::to_vec(&turn).unwrap(),
        )],
        store.database_id(),
    )
    .unwrap();
    terminal.payload_json = json!({"head":head,"bodies":bodies}).to_string();
    vec![message, terminal]
}

fn turn_text_state() -> ThreadContentLifecycle {
    ThreadContentLifecycle::completed(2)
}

#[tokio::test]
async fn two_short_turns_are_read_from_cold_history_with_opaque_pagination() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.sqlite");
    let store = HistoryStore::open(path.clone(), "thread", HistoryLimits::default())
        .await
        .unwrap();
    for id in ["first", "second"] {
        store
            .accept_batch(&visible_events(&store, id, id))
            .await
            .unwrap();
    }
    store.flush().await.unwrap();
    store.close().await.unwrap();
    let reader = HistoryStore::open_reader(path, "thread", HistoryLimits::default())
        .await
        .unwrap();
    let first = read_turn_page(&reader, "thread", None, 1).await.unwrap();
    let mut expected = expected_turn("second", "second", 3);
    assert_eq!(first.turns, vec![expected.clone()]);
    let next = first.next_cursor.as_deref().expect("不透明游标");
    assert!(next.parse::<u64>().is_err());
    let second = read_turn_page(&reader, "thread", Some(next), 1)
        .await
        .unwrap();
    expected = expected_turn("first", "first", 1);
    assert_eq!(
        second,
        ThreadTurnPage {
            turns: vec![expected],
            next_cursor: None
        }
    );
    reader.close().await;
}

#[tokio::test]
async fn large_visible_body_is_complete_and_hidden_context_is_not_exposed() {
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        "thread",
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    let text = "可见正文".repeat(6000);
    let mut events = visible_events(&store, "turn", &text);
    let mut hidden = HistoryEvent::new(
        "secret",
        HistoryEventKind::BusinessChanged,
        HistoryTimelineRole::Hidden,
        2000,
    );
    hidden.turn_id = Some("turn".into());
    hidden.payload_json = json!({"systemPrompt":"SECRET","rawReasoning":"SECRET"}).to_string();
    events.push(hidden);
    store.accept_batch(&events).await.unwrap();
    let actual = read_turn_page(&store.reader(), "thread", None, 5)
        .await
        .unwrap();
    assert_eq!(
        actual,
        ThreadTurnPage {
            turns: vec![expected_turn("turn", &text, 1)],
            next_cursor: None
        }
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn history_detail_must_belong_to_the_product_thread() {
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        "thread",
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    store
        .accept_batch(&visible_events(&store, "turn", "text"))
        .await
        .unwrap();
    assert!(matches!(
        read_turn_page(&store.reader(), "another-thread", None, 1).await,
        Err(ProjectionError::HistoryFact(_))
    ));
    store.close().await.unwrap();
}

fn expected_turn(id: &str, text: &str, sequence: u64) -> ThreadTurnHistory {
    let turn = Turn {
        input_id: Some(format!("input-{id}")),
        id: id.into(),
        thread_id: "thread".into(),
        revision: 7,
        state: TurnState::Completed(CompletedTurnState::new(Some(1), 2, TurnCompletion::Normal)),
        updated_at: 2,
    };
    ThreadTurnHistory {
        turn: turn.clone(),
        items: vec![
            ThreadItem::new(
                format!("text-{id}"),
                "thread".into(),
                id.into(),
                1,
                sequence,
                1,
                2,
                ThreadItemState::Text(ThreadTextItem::new(
                    ThreadTextChannel::Final,
                    text.into(),
                    Vec::new(),
                    turn_text_state(),
                )),
            ),
            ThreadItem::new(
                format!("turn:{id}"),
                "thread".into(),
                id.into(),
                2,
                7,
                2,
                2,
                ThreadItemState::Turn(ThreadTurnItem::new(turn.state).with_input_id(turn.input_id)),
            ),
        ],
        context_disposition: mai_protocol::ThreadContextDisposition::Active,
    }
}

fn accepted_input(store: &HistoryStore, id: &str, text: &str) -> HistoryEvent {
    let mut event = visible_events(store, id, "unused").remove(0);
    event.event_id = format!("accepted-{id}");
    event.kind = HistoryEventKind::InputAccepted;
    event.turn_id = None;
    event.source = Some(pl_studio_runtime::history::HistorySource::Input {
        input_id: format!("input-{id}"),
    });
    event.entity_id = Some(format!("input-{id}"));
    event.recorded_at = 1000;
    event.occurred_at = Some(1000);
    event.bodies.clear();
    let mut envelope =
        pl_studio_runtime::history::decode_event_envelope(&event.to_record()).unwrap();
    envelope.meta.entity_id = format!("input-{id}");
    envelope.meta.entity_kind = HistoryEntityKind::Input;
    envelope.meta.finished_at = Some(1000);
    envelope.meta.text_channel = Some(ThreadTextChannel::User);
    envelope.turn_id = None;
    envelope.data =
        json!({"channel":"user", "attachments":[], "outcome":ThreadContentLifecycle::completed(1)});
    envelope.bodies = pack_bodies(
        &mut event,
        vec![PendingBody::new(
            "text.body",
            HistoryBodyRole::Body,
            Some("text/plain".into()),
            text.as_bytes().to_vec(),
        )],
        store.database_id(),
    )
    .unwrap();
    event.payload_json = serde_json::to_string(&envelope).unwrap();
    event
}

fn expected_input(id: &str, text: &str, sequence: u64) -> ThreadItem {
    ThreadItem::new(
        format!("input-{id}"),
        "thread".into(),
        id.into(),
        1,
        sequence,
        1,
        1,
        ThreadItemState::Text(ThreadTextItem::new(
            ThreadTextChannel::User,
            text.into(),
            Vec::new(),
            ThreadContentLifecycle::completed(1),
        )),
    )
}

fn expected_with_input(
    id: &str,
    question: &str,
    answer: &str,
    input_sequence: u64,
    final_sequence: u64,
) -> ThreadTurnHistory {
    let mut expected = expected_turn(id, answer, final_sequence);
    expected.items[0].ordinal = 2;
    expected.items[1].ordinal = 3;
    expected
        .items
        .insert(0, expected_input(id, question, input_sequence));
    expected
}

pub(in crate::thread_projection) fn tool_event(store: &HistoryStore, id: &str) -> HistoryEvent {
    let mut event = visible_events(store, id, "unused").remove(0);
    event.event_id = format!("tool-{id}");
    event.kind = HistoryEventKind::ToolCalled;
    event.call_id = Some(format!("call-{id}"));
    event.timeline_role = HistoryTimelineRole::Work;
    event.entity_id = Some(format!("tool:call-{id}"));
    event.recorded_at = 1500;
    event.bodies.clear();
    let mut envelope =
        pl_studio_runtime::history::decode_event_envelope(&event.to_record()).unwrap();
    envelope.meta.entity_id = format!("tool:call-{id}");
    envelope.meta.entity_kind = HistoryEntityKind::ToolCall;
    envelope.meta.started_at = Some(1500);
    envelope.meta.finished_at = None;
    envelope.meta.state = HistoryEntityState::KnownActive {
        status: pl_studio_runtime::ChatActiveStatus::Running,
    };
    envelope.meta.tool = Some(pl_studio_runtime::history::HistoryToolIdentity {
        call_id: format!("call-{id}"),
        name: "exec".into(),
    });
    envelope.data = json!({"invocation":{"toolCallId":format!("call-{id}"),"name":"exec"}, "state":{"kind":"running"}, "wait":null});
    envelope.bodies = pack_bodies(
        &mut event,
        vec![PendingBody::new(
            "tool.arguments",
            HistoryBodyRole::ToolArguments,
            Some("application/json".into()),
            b"{}".to_vec(),
        )],
        store.database_id(),
    )
    .unwrap();
    event.payload_json = serde_json::to_string(&envelope).unwrap();
    event
}

#[tokio::test]
async fn exact_input_source_without_turn_id_precedes_tools_and_excludes_other_inputs() {
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        "thread",
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    let mut events = vec![
        accepted_input(&store, "turn", "question"),
        accepted_input(&store, "turn-other", "NOT THIS TURN"),
        tool_event(&store, "turn"),
    ];
    events.extend(visible_events(&store, "turn", "answer"));
    store.accept_batch(&events).await.unwrap();
    let actual = read_turn_page(&store.reader(), "thread", None, 1)
        .await
        .unwrap();
    let mut expected = expected_with_input("turn", "question", "answer", 1, 4);
    expected.items[1].ordinal = 3;
    expected.items[2].ordinal = 4;
    expected.items.insert(
        1,
        ThreadItem::new(
            "tool:call-turn".into(),
            "thread".into(),
            "turn".into(),
            2,
            3,
            1,
            1,
            ThreadItemState::Tool(pl_studio_runtime::ThreadToolItem::new(
                pl_studio_runtime::ThreadToolInvocation::new(
                    "call-turn".into(),
                    "exec".into(),
                    "{}".into(),
                ),
                pl_studio_runtime::ThreadToolState::Running(
                    pl_studio_runtime::RunningThreadTool::new(String::new()),
                ),
            )),
        ),
    );
    assert_eq!(
        actual,
        ThreadTurnPage {
            turns: vec![expected],
            next_cursor: None
        }
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn two_short_turns_keep_their_distinct_accepted_input_bodies() {
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        "thread",
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    for id in ["first", "second"] {
        let mut events = vec![accepted_input(&store, id, &format!("question-{id}"))];
        events.extend(visible_events(&store, id, &format!("answer-{id}")));
        store.accept_batch(&events).await.unwrap();
    }
    let actual = read_turn_page(&store.reader(), "thread", None, 5)
        .await
        .unwrap();
    assert_eq!(
        actual,
        ThreadTurnPage {
            turns: vec![
                expected_with_input("second", "question-second", "answer-second", 4, 5),
                expected_with_input("first", "question-first", "answer-first", 1, 2),
            ],
            next_cursor: None
        }
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn active_first_cut_and_completed_history_keep_the_same_user_item() {
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        "thread",
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    store
        .accept_batch(&[accepted_input(&store, "turn", "question")])
        .await
        .unwrap();
    let reader = store.reader();
    let first_cut = reader.capture().await.unwrap();
    let mut active = expected_turn("turn", "unused", 0).turn;
    active.state = TurnState::Running(pl_studio_runtime::RunningTurnState::new(
        1,
        mai_protocol::TurnPhase::Preparing,
    ));
    let initial = super::super::read_associated_turn_items(&reader, &active, &first_cut)
        .await
        .unwrap();
    assert_eq!(initial, vec![expected_input("turn", "question", 1)]);
    store
        .accept_batch(&visible_events(&store, "turn", "answer"))
        .await
        .unwrap();
    let completed = read_turn_page(&reader, "thread", None, 1).await.unwrap();
    assert_eq!(
        completed,
        ThreadTurnPage {
            turns: vec![expected_with_input("turn", "question", "answer", 1, 2)],
            next_cursor: None
        }
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn turn_scoped_input_is_not_duplicated_and_migrated_body_needs_no_source_record() {
    for with_source in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let store = HistoryStore::open(
            directory.path().join("history.sqlite"),
            "thread",
            HistoryLimits::default(),
        )
        .await
        .unwrap();
        let mut input = accepted_input(&store, "turn", "question");
        input.turn_id = Some("turn".into());
        if !with_source {
            input.source = None;
            input.kind = HistoryEventKind::TextCompleted;
        }
        let mut events = vec![input];
        events.extend(visible_events(&store, "turn", "answer"));
        store.accept_batch(&events).await.unwrap();
        assert_eq!(
            read_turn_page(&store.reader(), "thread", None, 1)
                .await
                .unwrap(),
            ThreadTurnPage {
                turns: vec![expected_with_input("turn", "question", "answer", 1, 2)],
                next_cursor: None
            }
        );
        store.close().await.unwrap();
    }
}

#[tokio::test]
async fn accepted_source_claiming_another_turn_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        "thread",
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    let mut input = accepted_input(&store, "turn", "question");
    input.turn_id = Some("another-turn".into());
    let mut events = vec![input];
    events.extend(visible_events(&store, "turn", "answer"));
    store.accept_batch(&events).await.unwrap();
    assert!(matches!(
        read_turn_page(&store.reader(), "thread", None, 1).await,
        Err(ProjectionError::HistoryFact(_))
    ));
    store.close().await.unwrap();
}
