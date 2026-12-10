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
use serde_json::json;

use super::{
    cursor::{Before, DetailRef, GroupRef},
    detail::{build_text_detail, build_tool_detail},
    *,
};

fn event_with_epoch(sequence: u64, epoch: RuntimeEpoch, effect: ThreadEffectBatch) -> TimelineEffect {
    TimelineEffect::Selected(HistoryEffect {
        cursor: sequence,
        runtime_epoch: epoch,
        effect: Arc::new(effect),
    })
}

fn text_record(id: &str, source: ContextSource, body: &str, calls: Vec<ModelToolCall>) -> ContextRecord {
    ContextRecord {
        id: id.into(),
        turn_id: Some("turn-1".into()),
        source,
        content: vec![ContextContent::Text {
            text: Arc::from(body),
        }],
        tool_calls: calls,
        tool_data: Default::default(),
    }
}

#[test]
fn l1_groups_consecutive_tools_between_boundaries_and_prioritizes_commentary() {
    let id = AgentId::new_v4();
    let source = Source::thread(id);
    let epoch = RuntimeEpoch::new();

    let e1_user = event_with_epoch(
        1,
        epoch,
        ThreadEffectBatch {
            committed_at: 100,
            context: Some(ContextChange::Append {
                revision: 1,
                records: vec![text_record("u1", ContextSource::User, "排查失败原因", vec![])].into(),
            }),
            ..Default::default()
        },
    );
    let e2_commentary_and_call = event_with_epoch(
        2,
        epoch,
        ThreadEffectBatch {
            committed_at: 101,
            context: Some(ContextChange::Append {
                revision: 2,
                records: vec![text_record(
                    "c1",
                    ContextSource::Assistant,
                    "我先查看日志并运行测试。",
                    vec![
                        ModelToolCall {
                            call_id: "call-1".into(),
                            tool_id: "exec".into(),
                            arguments: OpaquePayload::text(r#"{"command":"cargo test -p mai-runtime"}"#),
                            presentation_contract: None,
                            rejection: None,
                        },
                        ModelToolCall {
                            call_id: "call-2".into(),
                            tool_id: "apply_patch".into(),
                            arguments: OpaquePayload::text(
                                r#"{"patch":"*** Update File: crates/mai-runtime/src/lib.rs\n@@\n-old\n+new"}"#,
                            ),
                            presentation_contract: None,
                            rejection: None,
                        },
                    ],
                )]
                .into(),
            }),
            ..Default::default()
        },
    );
    let e3_deliveries = event_with_epoch(
        3,
        epoch,
        ThreadEffectBatch {
            committed_at: 106,
            deliveries: vec![
                ToolDelivery {
                    target: ToolDeliveryTarget::CallResult,
                    call_id: "call-1".into(),
                    tool_id: "exec".into(),
                    delivered_context: Vec::new(),
                    output: any_agent::tool::ToolOutput::json(json!({
                        "stdout": "test result: ok",
                        "stderr": "",
                        "exitCode": 0
                    })),
                    outcome: ToolOutcome::Succeeded,
                    cancellation_cause: None,
                },
                ToolDelivery {
                    target: ToolDeliveryTarget::CallResult,
                    call_id: "call-2".into(),
                    tool_id: "apply_patch".into(),
                    delivered_context: Vec::new(),
                    output: any_agent::tool::ToolOutput::json(json!({
                        "changedFiles": ["crates/mai-runtime/src/lib.rs"]
                    })),
                    outcome: ToolOutcome::Succeeded,
                    cancellation_cause: None,
                },
            ]
            .into(),
            ..Default::default()
        },
    );
    let e4_final = event_with_epoch(
        4,
        epoch,
        ThreadEffectBatch {
            committed_at: 110,
            context: Some(ContextChange::Append {
                revision: 3,
                records: vec![text_record("f1", ContextSource::Assistant, "问题已修复完成。", vec![])].into(),
            }),
            ..Default::default()
        },
    );

    let page = effect_page(
        &source,
        None,
        TimelineEffects {
            durable_through: 4,
            events: vec![e4_final, e3_deliveries, e2_commentary_and_call, e1_user],
            ..Default::default()
        },
        20,
        None,
        Selection::All,
    )
    .unwrap();

    // 4 个 L1 条目：User -> Commentary -> WorkGroup(2步合并) -> Final
    assert_eq!(page.items.len(), 4);
    assert!(matches!(
        &page.items[0],
        TimelineItem::Message { channel: Channel::User, text, .. } if text == "排查失败原因"
    ));
    assert!(matches!(
        &page.items[1],
        TimelineItem::Message { channel: Channel::Commentary, text, .. } if text == "我先查看日志并运行测试。"
    ));
    match &page.items[2] {
        TimelineItem::WorkGroup {
            step_count,
            running_count,
            failed_count,
            duration_ms,
            from_sequence,
            to_sequence,
            members_url,
            ..
        } => {
            assert_eq!((*step_count, *running_count, *failed_count), (2, 0, 0));
            assert_eq!(*duration_ms, Some(5000));
            assert_eq!((*from_sequence, *to_sequence), (2, 3));
            assert!(members_url.contains("/timeline/groups/v2."));
        }
        other => panic!("expected work_group, got {other:?}"),
    }
    assert!(matches!(
        &page.items[3],
        TimelineItem::Message { channel: Channel::Final, text, .. } if text == "问题已修复完成。"
    ));
    assert_eq!(page.continuation, TimelineContinuation::End);
}

#[test]
fn l2_work_group_merges_parent_child_tree_and_supports_failures_only_pagination() {
    let id = AgentId::new_v4();
    let source = Source::thread(id);
    let epoch = RuntimeEpoch::new();

    let e1 = event_with_epoch(
        1,
        epoch,
        ThreadEffectBatch {
            committed_at: 200,
            tasks: vec![
                serde_json::from_value::<TaskRecord>(json!({
                    "id": "t1", "callId": "prog-1", "toolId": "run_code", "turnId": "turn-1",
                    "revision": 1, "status": "running", "startedAtMs": 200_000,
                    "invocation": { "callId": "prog-1", "toolId": "run_code", "arguments": { "format": "text", "version": 1, "content": "{\"code\":\"local x = exec('ls')\"}" } }
                })).unwrap(),
                serde_json::from_value::<TaskRecord>(json!({
                    "id": "t2", "callId": "exec-child", "toolId": "exec", "turnId": "turn-1",
                    "revision": 1, "status": "running", "parentCallId": "prog-1", "startedAtMs": 201_000,
                    "invocation": { "callId": "exec-child", "toolId": "exec", "arguments": { "format": "text", "version": 1, "content": "{\"command\":\"ls -la\"}" } }
                })).unwrap(),
                serde_json::from_value::<TaskRecord>(json!({
                    "id": "t3", "callId": "exec-ok", "toolId": "exec", "turnId": "turn-1",
                    "revision": 1, "status": "running", "startedAtMs": 202_000,
                    "invocation": { "callId": "exec-ok", "toolId": "exec", "arguments": { "format": "text", "version": 1, "content": "{\"command\":\"echo ok\"}" } }
                })).unwrap(),
            ]
            .into(),
            ..Default::default()
        },
    );
    let e2 = event_with_epoch(
        2,
        epoch,
        ThreadEffectBatch {
            committed_at: 205,
            deliveries: vec![
                ToolDelivery {
                    target: ToolDeliveryTarget::Nested {
                        parent_call_id: "prog-1".into(),
                    },
                    call_id: "exec-child".into(),
                    tool_id: "exec".into(),
                    delivered_context: Vec::new(),
                    output: any_agent::tool::ToolOutput::json(json!({
                        "stderr": "permission denied",
                        "exitCode": 1
                    })),
                    outcome: ToolOutcome::Failed(Arc::new(
                        any_agent::tool::opaque::ToolError::new(std::io::Error::other("exit 1")),
                    )),
                    cancellation_cause: None,
                },
                ToolDelivery {
                    target: ToolDeliveryTarget::CallResult,
                    call_id: "prog-1".into(),
                    tool_id: "run_code".into(),
                    delivered_context: Vec::new(),
                    output: any_agent::tool::ToolOutput::text("done".into()),
                    outcome: ToolOutcome::Succeeded,
                    cancellation_cause: None,
                },
                ToolDelivery {
                    target: ToolDeliveryTarget::CallResult,
                    call_id: "exec-ok".into(),
                    tool_id: "exec".into(),
                    delivered_context: Vec::new(),
                    output: any_agent::tool::ToolOutput::json(json!({ "stdout": "ok", "exitCode": 0 })),
                    outcome: ToolOutcome::Succeeded,
                    cancellation_cause: None,
                },
            ]
            .into(),
            ..Default::default()
        },
    );

    let group_ref = GroupRef {
        cut: 2,
        from_sequence: 1,
        from_position: 0,
        to_sequence: 2,
        to_position: 0,
    };

    let all = effect_group(
        &source,
        group_ref,
        TimelineEffects {
            durable_through: 2,
            events: vec![e1, e2],
            ..Default::default()
        },
        Selection::All,
        0,
        1,
        false,
    );
    assert_eq!((all.total_count, all.failed_count, all.next_cursor), (3, 1, Some(1)));
    assert_eq!(all.members.len(), 1);
    assert_eq!(all.members[0].call_id, "prog-1");
    assert_eq!(all.members[0].children.len(), 1);
    assert_eq!(all.members[0].children[0].call_id, "exec-child");
    assert_eq!(all.members[0].children[0].exit_code, Some(1));
    assert!(all.members[0].children[0].detail.is_some());
}

#[test]
fn l1_pagination_resumes_intra_effect_and_flags_context_replacement() {
    let id = AgentId::new_v4();
    let source = Source::thread(id);
    let epoch = RuntimeEpoch::new();

    let e1 = || {
        event_with_epoch(
            1,
            epoch,
            ThreadEffectBatch {
                committed_at: 10,
                context: Some(ContextChange::Append {
                    revision: 1,
                    records: vec![
                        text_record("m1", ContextSource::User, "第一条", vec![]),
                        text_record("m2", ContextSource::Assistant, "第二条", vec![]),
                    ]
                    .into(),
                }),
                ..Default::default()
            },
        )
    };
    let e2 = || {
        event_with_epoch(
            2,
            epoch,
            ThreadEffectBatch {
                committed_at: 20,
                context: Some(ContextChange::Replace(ContextSnapshot::default())),
                ..Default::default()
            },
        )
    };

    let initial = effect_page(
        &source,
        None,
        TimelineEffects {
            durable_through: 2,
            events: vec![e2(), e1()],
            ..Default::default()
        },
        2,
        None,
        Selection::All,
    )
    .unwrap();
    assert_eq!(initial.consistency, TimelineConsistency::Mergeable);

    let page1 = effect_page(
        &source,
        None,
        TimelineEffects {
            durable_through: 2,
            events: vec![e2(), e1()],
            ..Default::default()
        },
        2,
        Some(1),
        Selection::All,
    )
    .unwrap();
    assert_eq!(page1.consistency, TimelineConsistency::ReloadRequired);
    assert_eq!(page1.items.len(), 2);
    let TimelineContinuation::Earlier { before } = page1.continuation else {
        panic!("expected earlier continuation");
    };
    let parsed = Before::parse(&source.anchor_scope, &before).unwrap();
    let page2 = effect_page(
        &source,
        Some(parsed),
        TimelineEffects {
            durable_through: 2,
            events: vec![e1()],
            ..Default::default()
        },
        2,
        None,
        Selection::All,
    )
    .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert!(matches!(
        &page2.items[0],
        TimelineItem::Message { text, .. } if text == "第一条"
    ));
    assert_eq!(page2.continuation, TimelineContinuation::End);
}

#[test]
fn l3_structured_tool_and_text_detail_support_diff_stats_and_section_paging() {
    let delivery = ToolDelivery {
        target: ToolDeliveryTarget::CallResult,
        call_id: "c1".into(),
        tool_id: "exec".into(),
        delivered_context: Vec::new(),
        output: any_agent::tool::ToolOutput::json(json!({
            "stdout": "line\n".repeat(10_000),
            "stderr": "warning: unused",
            "exitCode": 0,
            "execution": { "domain": "workspace", "cwd": "/repo" }
        })),
        outcome: ToolOutcome::Succeeded,
        cancellation_cause: None,
    };
    let detail = build_tool_detail(
        "exec",
        Some(r#"{"command":"cargo check"}"#),
        Some(&delivery),
        None,
        0,
    )
    .unwrap();
    assert_eq!(detail.title.as_deref(), Some("运行命令"));
    let stdout = detail.sections.iter().find(|s| s.id == "stdout").unwrap();
    assert!(stdout.truncated);
    let next = stdout.next_offset.unwrap();
    let page2 = build_tool_detail(
        "exec",
        Some(r#"{"command":"cargo check"}"#),
        Some(&delivery),
        Some("stdout"),
        next,
    )
    .unwrap();
    assert_eq!(page2.sections.len(), 1);
    assert_eq!(page2.sections[0].id, "stdout");

    let patch_detail = build_tool_detail(
        "apply_patch",
        Some(r#"{"patch":"*** Domain: workspace\n*** Update File: a.rs\n@@\n-old\n+new1\n+new2"}"#),
        None,
        None,
        0,
    )
    .unwrap();
    let diff = patch_detail.sections.iter().find(|s| s.id == "diff").unwrap();
    assert_eq!(
        diff.stats,
        Some(DiffStats {
            files: 1,
            additions: 2,
            deletions: 1
        })
    );

    let long_cn = "中文内容".repeat(5000);
    let first = build_text_detail(None, &long_cn, None, 0).unwrap();
    let offset = first.sections[0].next_offset.unwrap();
    let second = build_text_detail(None, &long_cn, Some("text"), offset).unwrap();
    assert_eq!(
        format!(
            "{}{}",
            first.sections[0].content.as_deref().unwrap(),
            second.sections[0].content.as_deref().unwrap()
        ),
        long_cn
    );
    assert!(build_text_detail(None, &long_cn, Some("text"), 1).is_err());

    let token = DetailRef::Tool {
        start_sequence: 10,
        start_position: 2,
        end_sequence: 12,
        end_position: 1,
    }
    .encode("scope-a");
    assert_eq!(
        DetailRef::parse("scope-a", &token).unwrap(),
        DetailRef::Tool {
            start_sequence: 10,
            start_position: 2,
            end_sequence: 12,
            end_position: 1,
        }
    );
}
