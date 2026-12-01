//! 真实 PL History 查询中的调用身份、状态归并与精确分页。

use super::*;
use crate::thread_projection::history::tests::tool_event;
use pl_core::context::ResourceReference;
use pl_studio_runtime::{
    ThreadToolOutput,
    history::{
        HistoryBodyRole, HistoryEvent, HistoryLimits, HistoryStore, PendingBody,
        decode_event_envelope, pack_bodies,
    },
};
use pretty_assertions::assert_eq;
use serde_json::json;
use uuid::Uuid;

fn completed_event(store: &HistoryStore, id: &str, text: &str) -> HistoryEvent {
    let mut event = tool_event(store, id);
    event.event_id = format!("completed-{id}");
    event.kind = HistoryEventKind::ToolCompleted;
    event.recorded_at = 2150;
    let mut envelope = decode_event_envelope(&event.to_record()).unwrap();
    envelope.meta.finished_at = Some(2150);
    envelope.meta.state = pl_studio_runtime::history::HistoryEntityState::KnownTerminal {
        outcome: pl_studio_runtime::ChatTerminalOutcome::Completed,
    };
    envelope.data["state"] = json!({"kind":"succeeded", "completedAt":2,
        "output":{"attachments":[],"exitCode":0,"forwardedCallIds":[]}});
    let resource = ResourceReference::new(
        format!("mai.thread.resource:{}", "a".repeat(64)),
        format!("sha256:{}", "a".repeat(64)),
        5,
        "text/plain".into(),
    )
    .unwrap();
    let bodies = pack_bodies(
        &mut event,
        vec![
            PendingBody::new(
                "tool.output",
                HistoryBodyRole::ToolOutput,
                Some("text/plain".into()),
                text.as_bytes().to_vec(),
            ),
            PendingBody::new(
                "tool.output-artifacts",
                HistoryBodyRole::Attachment,
                Some("application/json".into()),
                serde_json::to_vec(&vec![resource]).unwrap(),
            ),
        ],
        store.database_id(),
    )
    .unwrap();
    envelope.bodies.extend(bodies);
    event.payload_json = serde_json::to_string(&envelope).unwrap();
    event
}

fn expected_detail(agent_id: AgentId, id: &str, text: &str) -> ToolTraceDetail {
    ToolTraceDetail {
        agent_id,
        thread_id: Some(agent_id.to_string()),
        turn_id: Some(id.into()),
        call_id: format!("call-{id}"),
        tool_name: "exec".into(),
        arguments: json!({}),
        output: text.into(),
        success: true,
        duration_ms: Some(650),
        started_at: DateTime::from_timestamp_millis(1500),
        completed_at: DateTime::from_timestamp_millis(2150),
        output_preview: text.chars().take(1024).collect(),
        output_artifacts: vec![ToolOutputArtifactInfo {
            id: format!("mai.thread.resource:{}", "a".repeat(64)),
            agent_id,
            call_id: format!("call-{id}"),
            name: format!("output-{}.bin", "a".repeat(64)),
            stream: "resource".into(),
            size_bytes: 5,
            created_at: DateTime::from_timestamp_millis(2150).unwrap(),
        }],
    }
}

fn expected_summary(agent_id: AgentId, id: &str, text: &str) -> ToolTraceSummary {
    ToolTraceSummary {
        call_id: format!("call-{id}"),
        agent_id,
        thread_id: Some(agent_id.to_string()),
        turn_id: Some(id.into()),
        tool_name: "exec".into(),
        success: true,
        started_at: DateTime::from_timestamp_millis(1500).unwrap(),
        completed_at: DateTime::from_timestamp_millis(2150),
        duration_ms: Some(650),
        output_preview: text.into(),
    }
}

#[tokio::test]
async fn exact_call_read_preserves_the_latest_output_resources_and_millisecond_times() {
    let agent_id = Uuid::new_v4();
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        &agent_id.to_string(),
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    let text = "完整工具输出".repeat(5000);
    store
        .accept_batch(&[
            tool_event(&store, "turn"),
            completed_event(&store, "turn", &text),
            tool_event(&store, "turn-other"),
            completed_event(&store, "turn-other", "NOT THIS CALL"),
        ])
        .await
        .unwrap();
    let reader = store.reader();
    let record = read_tool_trace(&reader, agent_id, "call-turn")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(record.detail).unwrap(),
        serde_json::to_value(expected_detail(agent_id, "turn", &text)).unwrap()
    );
    let reference = ResourceReference::new(
        format!("mai.thread.resource:{}", "a".repeat(64)),
        format!("sha256:{}", "a".repeat(64)),
        5,
        "text/plain".into(),
    )
    .unwrap();
    assert_eq!(
        record.output,
        Some(ThreadToolOutput::new(
            text,
            Vec::new(),
            vec![serde_json::to_value(reference).unwrap()],
            Some(0)
        ))
    );
    assert!(
        read_tool_trace(&reader, agent_id, "turn")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        read_tool_trace(&reader, agent_id, "call-turn-prefix")
            .await
            .unwrap()
            .is_none()
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn listing_deduplicates_updates_and_applies_exact_turn_thread_and_offset_filters() {
    let agent_id = Uuid::new_v4();
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        &agent_id.to_string(),
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    store
        .accept_batch(&[
            tool_event(&store, "first"),
            completed_event(&store, "first", "one"),
            tool_event(&store, "second"),
            completed_event(&store, "second", "two"),
        ])
        .await
        .unwrap();
    let reader = store.reader();
    let all = read_tool_traces(
        &reader,
        agent_id,
        &ToolTraceFilter {
            limit: 10,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(all).unwrap(),
        serde_json::to_value(vec![
            expected_summary(agent_id, "second", "two"),
            expected_summary(agent_id, "first", "one")
        ])
        .unwrap()
    );
    for filter in [
        ToolTraceFilter {
            offset: 1,
            limit: 1,
            ..Default::default()
        },
        ToolTraceFilter {
            turn_id: Some("first".into()),
            limit: 10,
            ..Default::default()
        },
    ] {
        let actual = read_tool_traces(&reader, agent_id, &filter).await.unwrap();
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(vec![expected_summary(agent_id, "first", "one")]).unwrap()
        );
    }
    for filter in [
        ToolTraceFilter {
            thread_id: Some("another-agent".into()),
            limit: 10,
            ..Default::default()
        },
        ToolTraceFilter {
            turn_id: Some("first-prefix".into()),
            limit: 10,
            ..Default::default()
        },
    ] {
        assert!(
            read_tool_traces(&reader, agent_id, &filter)
                .await
                .unwrap()
                .is_empty()
        );
    }
    store.close().await.unwrap();
}

#[tokio::test]
async fn agent_readers_do_not_share_calls_with_the_same_native_id() {
    let directory = tempfile::tempdir().unwrap();
    for (index, text) in ["agent one", "agent two"].into_iter().enumerate() {
        let agent_id = Uuid::new_v4();
        let store = HistoryStore::open(
            directory.path().join(format!("history-{index}.sqlite")),
            &agent_id.to_string(),
            HistoryLimits::default(),
        )
        .await
        .unwrap();
        store
            .accept_batch(&[completed_event(&store, "turn", text)])
            .await
            .unwrap();
        let record = read_tool_trace(&store.reader(), agent_id, "call-turn")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(record.detail).unwrap(),
            serde_json::to_value(expected_detail(agent_id, "turn", text)).unwrap()
        );
        store.close().await.unwrap();
    }
}

#[tokio::test]
async fn conflicting_event_and_native_call_ids_are_rejected() {
    let agent_id = Uuid::new_v4();
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        &agent_id.to_string(),
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    let mut event = tool_event(&store, "turn");
    event.call_id = Some("other-call".into());
    store.accept_batch(&[event]).await.unwrap();
    assert!(matches!(
        read_tool_trace(&store.reader(), agent_id, "other-call").await,
        Err(ProjectionError::HistoryFact(_))
    ));
    store.close().await.unwrap();
}

#[tokio::test]
async fn one_native_call_cannot_cross_turn_ownership() {
    let agent_id = Uuid::new_v4();
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(
        directory.path().join("history.sqlite"),
        &agent_id.to_string(),
        HistoryLimits::default(),
    )
    .await
    .unwrap();
    let first = tool_event(&store, "first");
    let mut other = tool_event(&store, "other");
    other.call_id = Some("call-first".into());
    let mut envelope = decode_event_envelope(&other.to_record()).unwrap();
    envelope.data["invocation"]["toolCallId"] = json!("call-first");
    envelope.meta.tool.as_mut().unwrap().call_id = "call-first".into();
    other.payload_json = serde_json::to_string(&envelope).unwrap();
    store.accept_batch(&[first, other]).await.unwrap();
    assert!(matches!(
        read_tool_trace(&store.reader(), agent_id, "call-first").await,
        Err(ProjectionError::HistoryFact(_))
    ));
    store.close().await.unwrap();
}

#[tokio::test]
async fn artifact_metadata_uses_saved_resources_and_excludes_annotations_and_legacy_paths() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::thread_resources::MaiResourceStore::new(directory.path().join("resources"));
    let reference = store
        .retain_bytes(std::sync::Arc::from(&b"hello"[..]), "text/plain")
        .await
        .unwrap();
    let resource = serde_json::to_value(&reference).unwrap();
    let output = ThreadToolOutput::new(
        "hello".into(),
        Vec::new(),
        vec![
            json!({"toolData":{"privateContext":"DO NOT EXPOSE"}}),
            json!({"id":"legacy-file", "path":"/old/mai/output.txt"}),
            resource.clone(),
            resource,
        ],
        Some(0),
    );
    let agent_id = Uuid::new_v4();
    let actual = project_artifacts(&output, agent_id, "call-turn", 2150).unwrap();
    let hash = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let expected = vec![ToolOutputArtifactInfo {
        id: format!("mai.thread.resource:{hash}"),
        agent_id,
        call_id: "call-turn".into(),
        name: format!("output-{hash}.bin"),
        stream: "resource".into(),
        size_bytes: 5,
        created_at: DateTime::from_timestamp_millis(2150).unwrap(),
    }];
    assert_eq!(
        serde_json::to_value(actual).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

#[test]
fn artifact_metadata_rejects_foreign_namespaces_and_mismatched_digests() {
    let hash = "a".repeat(64);
    let agent_id = Uuid::new_v4();
    for reference in [
        ResourceReference::new(
            format!("pl.studio.resource:{hash}"),
            format!("sha256:{hash}"),
            5,
            "text/plain".into(),
        )
        .unwrap(),
        ResourceReference::new(
            format!("mai.thread.resource:{hash}"),
            format!("sha256:{}", "b".repeat(64)),
            5,
            "text/plain".into(),
        )
        .unwrap(),
    ] {
        let output = ThreadToolOutput::new(
            String::new(),
            Vec::new(),
            vec![serde_json::to_value(reference).unwrap()],
            Some(0),
        );
        assert!(matches!(
            project_artifacts(&output, agent_id, "call-turn", 2150),
            Err(ProjectionError::HistoryFact(_))
        ));
    }
}

#[test]
fn artifact_metadata_rejects_conflicting_lengths_for_the_same_identity() {
    let hash = "a".repeat(64);
    let mut resources = Vec::new();
    for length in [5, 6] {
        let reference = ResourceReference::new(
            format!("mai.thread.resource:{hash}"),
            format!("sha256:{hash}"),
            length,
            "text/plain".into(),
        )
        .unwrap();
        resources.push(serde_json::to_value(reference).unwrap());
    }
    let output = ThreadToolOutput::new(String::new(), Vec::new(), resources, Some(0));
    assert!(matches!(
        project_artifacts(&output, Uuid::new_v4(), "call-turn", 2150),
        Err(ProjectionError::HistoryFact(_))
    ));
}
