use std::sync::Arc;

use any_agent::{
    context::{ContextContent, ContextRecord, ContextSnapshot, ContextSource, OpaquePayload},
    model::ModelToolCall,
    thread::{
        ThreadEffectBatch, ToolDelivery, ToolDeliveryTarget, ToolOutcome, current::RuntimeEpoch,
        journal::ContextChange, task::TaskRecord,
    },
};
use mai_sessions::HistoryEffect;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

fn event(sequence: u64, effect: ThreadEffectBatch) -> TimelineEffect {
    TimelineEffect::Selected(HistoryEffect {
        cursor: sequence,
        runtime_epoch: RuntimeEpoch::new(),
        effect: Arc::new(effect),
    })
}

fn record(id: &str, body: &str, calls: Vec<ModelToolCall>) -> ContextRecord {
    ContextRecord {
        id: id.into(),
        turn_id: Some("long-turn".into()),
        source: ContextSource::Assistant,
        content: vec![ContextContent::Text {
            text: Arc::from(body),
        }],
        tool_calls: calls,
        tool_data: Default::default(),
    }
}

fn visible(page: &TimelinePage) -> Vec<Value> {
    page.rows
        .iter()
        .map(|row| serde_json::to_value(row).unwrap())
        .collect()
}

#[test]
fn timeline_rows_keep_call_identity_parent_and_status_across_unpaired_pages() {
    let id = AgentId::new_v4();
    let open = || {
        event(
            1,
            ThreadEffectBatch {
                context: Some(ContextChange::Append {
                    revision: 1,
                    records: vec![record(
                        "talk",
                        "checking",
                        vec![ModelToolCall {
                            call_id: "child".into(),
                            tool_id: "exec".into(),
                            arguments: OpaquePayload::text("{}"),
                            presentation_contract: None,
                            rejection: None,
                        }],
                    )]
                    .into(),
                }),
                ..Default::default()
            },
        )
    };
    let task =
        || {
            event(
                2,
                ThreadEffectBatch {
                    tasks: vec![serde_json::from_value::<TaskRecord>(json!({
            "id": "task", "callId": "child", "toolId": "exec", "turnId": "long-turn",
            "revision": 1, "status": "running", "parentCallId": "parent"
        })).unwrap()]
                    .into(),
                    ..Default::default()
                },
            )
        };
    let terminal = event(
        3,
        ThreadEffectBatch {
            deliveries: vec![
                ToolDelivery {
                    target: ToolDeliveryTarget::Nested {
                        parent_call_id: "parent".into(),
                    },
                    call_id: "child".into(),
                    tool_id: "exec".into(),
                    delivered_context: Vec::new(),
                    output: any_agent::tool::ToolOutput::text("complete".to_owned()),
                    outcome: ToolOutcome::Succeeded,
                    cancellation_cause: None,
                },
                ToolDelivery {
                    target: ToolDeliveryTarget::CallResult,
                    call_id: "report".into(),
                    tool_id: crate::turn::tool_sets::TOOL_FINISH_TURN.into(),
                    // 显式构造可信的 EndTurn 归档样例，不代表当前 FinishTurn::execute 的回执形状。
                    output: any_agent::tool::ToolOutput::text("done".into()).ending_turn(),
                    delivered_context: Vec::new(),
                    outcome: ToolOutcome::Succeeded,
                    cancellation_cause: None,
                },
            ]
            .into(),
            ..Default::default()
        },
    );
    let tail = build_page(
        id,
        None,
        TimelineEffects {
            durable_through: 3,
            events: vec![terminal, task(), open()],
            ..Default::default()
        },
        3,
        None,
    )
    .unwrap();
    assert_eq!(
        visible(&tail)
            .iter()
            .map(|row| (&row["key"], &row["kind"], &row["turn_id"]))
            .collect::<Vec<_>>(),
        vec![
            (&json!("3.1"), &json!("tool"), &Value::Null),
            (&json!("3.2"), &json!("text"), &Value::Null),
            (&json!("3.3"), &json!("tool"), &Value::Null)
        ],
    );
    let tail = visible(&tail);
    assert_eq!(
        [
            &tail[0]["item_id"],
            &tail[0]["parent_call_id"],
            &tail[0]["status"],
            &tail[1]["channel"],
            &tail[1]["text"]
        ],
        [
            &json!("tool:5:child"),
            &json!("parent"),
            &json!("succeeded"),
            &json!("final"),
            &json!("done")
        ],
    );
    let older = build_page(
        id,
        Some(Before {
            cut: 3,
            anchor: Anchor {
                sequence: 3,
                position: 0,
            },
        }),
        TimelineEffects {
            durable_through: 3,
            events: vec![task(), open()],
            ..Default::default()
        },
        5,
        None,
    )
    .unwrap();
    let older = visible(&older);
    assert_eq!(
        [
            &older[0]["channel"],
            &older[2]["item_id"],
            &older[2]["turn_id"],
            &older[2]["parent_call_id"],
            &older[2]["status"]
        ],
        [
            &json!("commentary"),
            &json!("tool:5:child"),
            &json!("long-turn"),
            &json!("parent"),
            &json!("running")
        ],
    );
}

#[test]
fn timeline_wire_bound_resumes_intra_effect_after_escaping_and_flags_context_replacement() {
    let id = AgentId::new_v4();
    let effect = || {
        event(
            1,
            ThreadEffectBatch {
                context: Some(ContextChange::Append {
                    revision: 1,
                    records: (1..=81)
                        .map(|i| record(&i.to_string(), &"\u{0001}".repeat(2500), Vec::new()))
                        .collect::<Vec<_>>()
                        .into(),
                }),
                ..Default::default()
            },
        )
    };
    let other = event(
        2,
        ThreadEffectBatch {
            context: Some(ContextChange::Replace(ContextSnapshot::default())),
            ..Default::default()
        },
    );
    let first = build_page(
        id,
        None,
        TimelineEffects {
            durable_through: 3,
            events: vec![TimelineEffect::Deferred { cursor: 3 }, other, effect()],
            ..Default::default()
        },
        80,
        None,
    )
    .unwrap();
    assert_eq!(first.consistency, TimelineConsistency::ReloadRequired);
    assert_eq!(
        &visible(&first).last().unwrap()["reason"],
        &json!("deferred_effect")
    );
    assert_eq!(json_len(&first).unwrap(), first.coverage.response_bytes);
    assert!(first.coverage.response_bytes <= MAX_WIRE_BYTES);
    let mut seen = first
        .rows
        .into_iter()
        .rev()
        .filter(|row| row.source_sequence == 1)
        .map(|row| row.source_position)
        .collect::<Vec<_>>();
    let mut next = first.continuation;
    for _ in 0..4 {
        let TimelineContinuation::Earlier { before: token } = next else {
            break;
        };
        let before = Before::parse(&id.to_string(), &token).unwrap();
        assert!(Before::parse(&AgentId::new_v4().to_string(), &token).is_err());
        let older = build_page(
            id,
            Some(before),
            TimelineEffects {
                durable_through: 3,
                events: vec![effect()],
                ..Default::default()
            },
            80,
            None,
        )
        .unwrap();
        assert_eq!(json_len(&older).unwrap(), older.coverage.response_bytes);
        assert!(older.coverage.response_bytes <= MAX_WIRE_BYTES);
        seen.extend(older.rows.into_iter().rev().map(|row| row.source_position));
        next = older.continuation;
    }
    assert_eq!(
        (next, seen),
        (
            TimelineContinuation::End,
            (1..=81).rev().collect::<Vec<_>>()
        )
    );
}

#[test]
fn timeline_empty_visible_window_still_advances() {
    let id = AgentId::new_v4();
    let page = build_page(
        id,
        None,
        TimelineEffects {
            durable_through: 400,
            metadata_rows: 128,
            events: (273..=400)
                .rev()
                .map(|seq| event(seq, Default::default()))
                .collect(),
            ..Default::default()
        },
        40,
        None,
    )
    .unwrap();
    let TimelineContinuation::Earlier { before } = page.continuation else {
        panic!("稀疏页必须能继续读取");
    };
    let before = Before::parse(&id.to_string(), &before).unwrap();
    assert_eq!(
        (
            page.rows.len(),
            page.coverage.scanned_from,
            before.anchor.sequence,
            before.anchor.position
        ),
        (0, Some(273), 273, 0)
    );
}

#[test]
fn timeline_detail_recovers_only_safe_display_text_and_pages_full_utf8_tool_result() {
    let id = AgentId::new_v4();
    let text = "甲\u{0001}".repeat(20_000);
    let mut private = record("not-for-display", "private runtime marker", Vec::new());
    private.source = ContextSource::Runtime {
        source_id: "internal".into(),
    };
    let TimelineEffect::Selected(event) = event(
        9,
        ThreadEffectBatch {
            context: Some(ContextChange::Append {
                revision: 9,
                records: vec![private, record("safe", "public message", Vec::new())].into(),
            }),
            deliveries: vec![ToolDelivery {
                target: ToolDeliveryTarget::CallResult,
                call_id: "output".into(),
                tool_id: "exec".into(),
                output: any_agent::tool::ToolOutput::text("unused fallback".to_owned()),
                delivered_context: vec![ContextContent::Text {
                    text: Arc::from(text.as_str()),
                }],
                outcome: ToolOutcome::Succeeded,
                cancellation_cause: None,
            }]
            .into(),
            ..Default::default()
        },
    ) else {
        panic!("预期为已选择的 effect")
    };
    let expanded = build_detail(
        id,
        Anchor {
            sequence: 9,
            position: 0,
        },
        &event,
        0,
    )
    .unwrap();
    assert_eq!(
        (
            expanded
                .rows
                .iter()
                .map(|row| row.key.as_str())
                .collect::<Vec<_>>(),
            expanded.result,
            expanded.next_offset
        ),
        (vec!["9.1", "9.2"], None, None),
    );
    let tool = expanded.rows[1].detail.as_deref().unwrap();
    let source = tool.rsplit('/').next().unwrap();
    assert!(Anchor::parse_detail(&AgentId::new_v4().to_string(), source).is_err());
    let anchor = Anchor::parse_detail(&id.to_string(), source).unwrap();
    assert!(build_detail(id, anchor, &event, 1).is_err());
    let mut offset = 0;
    let mut result = String::new();
    for _ in 0..3 {
        let detail = build_detail(id, anchor, &event, offset).unwrap();
        assert!(json_len(&detail).unwrap() <= MAX_WIRE_BYTES);
        result.push_str(&detail.result.unwrap());
        let Some(next) = detail.next_offset else {
            break;
        };
        assert!(next > offset);
        offset = next;
    }
    assert_eq!(result, text);
}

#[test]
fn timeline_refresh_classifies_consumed_range_including_sparse_and_partial_effects() {
    use TimelineConsistency::{Mergeable, ReloadRequired};

    let id = AgentId::new_v4();
    for (label, cut, after, expected) in [
        ("empty", 0, 0, Mergeable),
        ("unchanged", 5, 5, Mergeable),
        ("regressed", 0, 1, ReloadRequired),
        ("sparse adjacent", 5, 4, Mergeable),
        ("sparse gap", 5, 3, ReloadRequired),
    ] {
        let events = (cut > 0)
            .then(|| event(cut, Default::default()))
            .into_iter()
            .collect();
        let page = build_page(
            id,
            None,
            TimelineEffects {
                durable_through: cut,
                events,
                ..Default::default()
            },
            1,
            Some(after),
        )
        .unwrap();
        let rows = visible(&page);
        assert_eq!((page.consistency, rows), (expected, vec![]), "{label}");
    }

    for (after, limit, expected, first_position) in [
        (4, 1, ReloadRequired, 2),
        (5, 1, Mergeable, 2),
        (4, 2, Mergeable, 1),
    ] {
        let latest = event(
            5,
            ThreadEffectBatch {
                context: Some(ContextChange::Append {
                    revision: 5,
                    records: vec![
                        record("first", "one", vec![]),
                        record("second", "two", vec![]),
                    ]
                    .into(),
                }),
                ..Default::default()
            },
        );
        let page = build_page(
            id,
            None,
            TimelineEffects {
                durable_through: 5,
                events: vec![latest],
                ..Default::default()
            },
            limit,
            Some(after),
        )
        .unwrap();
        assert_eq!(
            (page.consistency, page.rows[0].source_position),
            (expected, first_position)
        );
    }
}
