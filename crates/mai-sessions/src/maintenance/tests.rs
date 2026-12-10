//! 固定旧 SDK 实际生成的快照；不在测试中伪造 v3 正常样本。

use super::*;
use crate::{HistoryQuery, SessionStores};
use any_agent::{
    Agent, AgentState,
    context::{ContextContent, ResourceReference},
};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::json;

const ID: &str = "018fa111-1111-7111-8111-111111111111";
const KEY: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn fixture(root: &Path) -> V3CandidateRequest {
    let source_agent = root.join("source/any-agent-v1/agents").join(ID);
    let source_resources = root.join("source/thread-resources");
    fs::create_dir_all(&source_agent).unwrap();
    fs::create_dir_all(&source_resources).unwrap();
    fs::write(
        source_agent.join("current-v3.json"),
        include_bytes!("../../tests/fixtures/v3/current-v3.json"),
    )
    .unwrap();
    fs::write(
        source_agent.join("archive-v1.sqlite3"),
        include_bytes!("../../tests/fixtures/v3/archive-v1.sqlite3"),
    )
    .unwrap();
    fs::write(
        source_resources.join(KEY),
        include_bytes!("../../tests/fixtures/v3/resource-abc"),
    )
    .unwrap();
    V3CandidateRequest {
        source_agent,
        source_resources,
        agent_id: ID.parse().unwrap(),
        output: root.join("candidate"),
    }
}

/// SQLite 只读观察，不创建或修改源 sidecar。
fn keys(path: &Path) -> Value {
    let db = Connection::open_with_flags(
        format!("file:{}?immutable=1", path.display()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap();
    let events = db
        .prepare("SELECT cursor,runtime_epoch,sequence FROM events ORDER BY cursor")
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    let turns = db
        .prepare("SELECT turn_id,cursor FROM terminal_turns ORDER BY turn_id")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    let tasks = db
        .prepare("SELECT task_id,call_id FROM terminal_tasks ORDER BY task_id")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    let deliveries = db
        .prepare("SELECT call_id FROM tool_deliveries ORDER BY call_id")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    let schema = db
        .prepare("SELECT type,name,sql FROM sqlite_master ORDER BY type,name")
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    json!({"events":events,"turns":turns,"tasks":tasks,"deliveries":deliveries,"schema":schema})
}

#[tokio::test]
async fn real_v3_candidate_preserves_content_history_keys_indexes_and_original_bytes() {
    let root = tempfile::tempdir().unwrap();
    let request = fixture(root.path());
    let current_before = fs::read(request.source_agent.join("current-v3.json")).unwrap();
    let archive_before = fs::read(request.source_agent.join("archive-v1.sqlite3")).unwrap();
    let keys_before = keys(&request.source_agent.join("archive-v1.sqlite3"));
    let report = prepare_v3_candidate(&request).unwrap();
    assert_eq!((report.events, report.resources), (13, 1));
    assert!(request.output.join("CANDIDATE-READY").is_file());
    assert_eq!(
        fs::read(request.source_agent.join("current-v3.json")).unwrap(),
        current_before
    );
    assert_eq!(
        fs::read(request.source_agent.join("archive-v1.sqlite3")).unwrap(),
        archive_before
    );
    assert_eq!(
        fs::read(request.source_resources.join(KEY)).unwrap(),
        b"abc"
    );
    assert_eq!(
        fs::read(request.output.join("thread-resources").join(KEY)).unwrap(),
        b"abc"
    );
    let agent_dir = request.output.join(LAYOUT).join("agents").join(ID);
    assert_eq!(keys(&agent_dir.join("archive-v2.sqlite3")), keys_before);

    let old: Value =
        serde_json::from_slice(include_bytes!("../../tests/fixtures/v3/old-readback.json"))
            .unwrap();
    let new_bytes = fs::read(agent_dir.join("current-v4.json")).unwrap();
    let current = AgentState::from_json(&new_bytes, ID).unwrap();
    let old_pricing = &old["current"]["state"]["usageSummary"]["pricing"];
    let new_pricing: Value = serde_json::from_str(
        current
            .clone()
            .into_current()
            .state
            .usage_summary
            .pricing
            .legacy_unclassified
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(&new_pricing, old_pricing);
    let restored = Agent::restore_without_model(current).unwrap();
    let restored_current = restored
        .host()
        .capture_current(tokio_util::sync::CancellationToken::new())
        .await
        .unwrap();
    // 该消息已被旧 Turn 消费；其原始正文保留在 History，不能伪造为待处理 inbox。
    assert!(restored_current.state.inbox.is_empty());
    assert!(restored_current.state.context.records.iter().flat_map(|record|&record.content)
        .any(|content| matches!(content,ContextContent::Text{text} if text.as_ref()=="旧 SDK 用户文本")));
    restored.host().close().await.unwrap();

    let stores = SessionStores::new(request.output.clone());
    let reader = stores.read(request.agent_id).await.unwrap();
    assert_eq!(
        serde_json::to_value(reader.load_state().await.unwrap().unwrap()).unwrap(),
        serde_json::to_value(AgentState::from_json(&new_bytes, ID).unwrap()).unwrap()
    );
    let page = reader
        .history(HistoryQuery {
            limit: 1000,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!((page.events.len(), page.durable_through), (13, 13));
    let message = &page.events[0].export.effect.inbox[0].message;
    assert_eq!(
        (&message.id, message.payload.content()),
        (&"fixture-message".to_owned(), "旧 SDK 消息正文")
    );
    let effects = reader
        .history_effects(HistoryQuery {
            limit: 1000,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(effects.events.len(), 13);
    let expected_reference =
        ResourceReference::new(format!("mai.thread.resource:{KEY}"), 3, "text/plain".into())
            .unwrap();
    assert_eq!(
        reader
            .tool_resource("resource-call", expected_reference.id())
            .await
            .unwrap(),
        Some(expected_reference.clone())
    );
    assert!(reader.tool_task("resource-call").await.unwrap().is_some());
    let resource = reader
        .tool_delivery("resource-call")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resource.output.content(),
        [
            ContextContent::Text {
                text: "原始资源输出".into()
            },
            ContextContent::Resource {
                reference: expected_reference
            },
        ]
    );
    let report = reader.tool_delivery("report-call").await.unwrap().unwrap();
    assert_eq!(
        report.output.content(),
        [ContextContent::Text {
            text: "旧 SDK 报告：资源已保留。".into()
        }]
    );
    assert_eq!(
        report.output.control(),
        any_agent::tool::ToolControl::EndTurn
    );
    assert_eq!(
        serde_json::to_value(
            reader
                .completed_turn("fixture-turn")
                .await
                .unwrap()
                .unwrap()
        )
        .unwrap(),
        serde_json::to_value(
            serde_json::from_value::<any_agent::thread::TurnRecord>(old["turn"].clone()).unwrap()
        )
        .unwrap()
    );
    assert_eq!(
        reader
            .latest_completed_turn()
            .await
            .unwrap()
            .unwrap()
            .turn_id,
        "fixture-turn"
    );
}

#[test]
fn nonempty_or_malformed_legacy_preemptions_never_publish_a_candidate() {
    for preemptions in [json!([{"must": "retain"}]), Value::Null, json!({})] {
        let root = tempfile::tempdir().unwrap();
        let request = fixture(root.path());
        let current = request.source_agent.join("current-v3.json");
        let archive = request.source_agent.join("archive-v1.sqlite3");
        {
            let db = Connection::open(&archive).unwrap();
            db.pragma_update(None, "journal_mode", "DELETE").unwrap();
            let bytes: Vec<u8> = db
                .query_row("SELECT effect FROM events WHERE cursor=1", [], |row| {
                    row.get(0)
                })
                .unwrap();
            let mut effect: Value = serde_json::from_slice(&bytes).unwrap();
            effect["stepPreemptions"] = preemptions;
            db.execute(
                "UPDATE events SET effect=?1 WHERE cursor=1",
                [serde_json::to_vec(&effect).unwrap()],
            )
            .unwrap();
        }
        let before = (fs::read(&current).unwrap(), fs::read(&archive).unwrap());
        let error = prepare_v3_candidate(&request).unwrap_err();
        assert!(
            error.to_string().contains("/stepPreemptions"),
            "必须拒绝丢弃旧抢占事实，而非在无关校验失败：{error}"
        );
        assert_eq!(
            (fs::read(&current).unwrap(), fs::read(&archive).unwrap()),
            before
        );
        assert!(!request.output.exists());
    }
}

#[test]
fn unsupported_or_corrupt_v3_never_changes_sources_or_leaves_a_candidate() {
    for case in [
        "version",
        "unknown_field",
        "unknown_opaque",
        "malformed_opaque",
        "unknown_effect",
        "digest",
        "bytes",
        "missing_resource",
        "sequence",
        "index",
        "schema",
        "wal",
        "ledger",
    ] {
        let root = tempfile::tempdir().unwrap();
        let request = fixture(root.path());
        let current = request.source_agent.join("current-v3.json");
        let archive = request.source_agent.join("archive-v1.sqlite3");
        let mut value: Value = serde_json::from_slice(&fs::read(&current).unwrap()).unwrap();
        match case {
            "version" => value["schemaVersion"] = 2.into(),
            "unknown_field" => {
                value["state"]["unknownFutureFact"] = json!({"must":"not disappear"})
            }
            "unknown_opaque" => {
                value["state"]["privateContext"] =
                    json!({"format":"pl.model.attachment","version":1,"content":"{}"})
            }
            "malformed_opaque" => {
                value["state"]["privateContext"] =
                    json!({"format":"application/json","wrongVersion":1,"content":"{}"})
            }
            "unknown_effect" => {
                let db = Connection::open(&archive).unwrap();
                db.pragma_update(None, "journal_mode", "DELETE").unwrap();
                let bytes: Vec<u8> = db
                    .query_row("SELECT effect FROM events WHERE cursor=1", [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                let mut effect: Value = serde_json::from_slice(&bytes).unwrap();
                effect["unknownFutureFact"] = json!({"must":"survive"});
                db.execute(
                    "UPDATE events SET effect=?1 WHERE cursor=1",
                    [serde_json::to_vec(&effect).unwrap()],
                )
                .unwrap();
            }
            "digest" => {
                value["state"]["context"]["records"][0]["content"][0]["reference"]["contentDigest"] =
                    "sha256:bad".into()
            }
            "bytes" => fs::write(request.source_resources.join(KEY), b"bad").unwrap(),
            "missing_resource" => fs::remove_file(request.source_resources.join(KEY)).unwrap(),
            "sequence" | "index" | "schema" => {
                let db = Connection::open(&archive).unwrap();
                db.pragma_update(None, "journal_mode", "DELETE").unwrap();
                db.execute_batch(match case {
                    "sequence" => "UPDATE events SET sequence=99 WHERE cursor=1",
                    "index" => "DELETE FROM tool_deliveries WHERE call_id='report-call'",
                    "schema" => "CREATE TABLE unknown_data(secret BLOB)",
                    _ => unreachable!(),
                })
                .unwrap();
            }
            "wal" => fs::write(
                request.source_agent.join("archive-v1.sqlite3-wal"),
                b"uncommitted",
            )
            .unwrap(),
            "ledger" => fs::write(
                request
                    .source_agent
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("billing-v1.sqlite3"),
                b"uncovered ledger",
            )
            .unwrap(),
            _ => unreachable!(),
        }
        fs::write(&current, serde_json::to_vec(&value).unwrap()).unwrap();
        let originals = (fs::read(&current).unwrap(), fs::read(&archive).unwrap());
        let result = prepare_v3_candidate(&request);
        assert!(result.is_err(), "{case} 必须失败闭锁");
        assert!(!request.output.exists(), "{case} 不能留下候选");
        assert_eq!(
            (fs::read(&current).unwrap(), fs::read(&archive).unwrap()),
            originals,
            "{case} 原件不得改变"
        );
        assert!(!fs::read_dir(root.path()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".v3-candidate-")
        }));
    }
}

#[test]
fn existing_output_and_output_inside_source_are_rejected_without_overwrite() {
    let root = tempfile::tempdir().unwrap();
    let mut request = fixture(root.path());
    fs::create_dir(&request.output).unwrap();
    let sentinel = request.output.join("sentinel");
    fs::write(&sentinel, b"preserve").unwrap();
    assert!(prepare_v3_candidate(&request).is_err());
    assert_eq!(fs::read(sentinel).unwrap(), b"preserve");
    request.output = request.source_agent.join("candidate");
    assert!(prepare_v3_candidate(&request).is_err());
    assert!(!request.output.exists());
}

#[test]
fn duplicate_json_fields_fail_closed_before_candidate_publication() {
    let root = tempfile::tempdir().unwrap();
    let request = fixture(root.path());
    let current = request.source_agent.join("current-v3.json");
    let original = fs::read_to_string(&current).unwrap();
    let invalid = original.replacen("{", r#"{"schemaVersion":3,"#, 1);
    fs::write(&current, &invalid).unwrap();
    let error = prepare_v3_candidate(&request).unwrap_err().to_string();
    assert!(error.contains("重复 JSON 字段"), "{error}");
    assert_eq!(fs::read_to_string(current).unwrap(), invalid);
    assert!(!request.output.exists());
}
