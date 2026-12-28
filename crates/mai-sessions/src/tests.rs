#[cfg(target_os = "linux")]
mod process_observation;

use std::{fs, path::Path, sync::Arc, time::Duration};

use any_agent::{
    Agent, WakePolicy,
    context::{ContextContent, OpaquePayload, ResourceReference},
    thread::{
        HistoryExport, ThreadEffectBatch, ThreadSnapshot, ToolDelivery, ToolDeliveryTarget,
        ToolOutcome, TurnRecord, TurnState, cold::OutputRepair, current::RuntimeEpoch,
        inbox::ThreadMessage, task::TaskRecord,
    },
    tool::ToolOutput,
};
use pl_model_wire::completion::InferenceBillingRecord;
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid as AgentId;

use crate::{
    BillingQuery, HistoryQuery, SessionLease, SessionStoreError, SessionStores, archive,
    layout::{LAYOUT, Paths},
};

fn paths(root: &Path, id: AgentId) -> Paths {
    Paths {
        id,
        layout: root.join(LAYOUT),
        billing_writer: Default::default(),
    }
}

async fn start(stores: &SessionStores, id: AgentId) -> (SessionLease, Agent) {
    let lease = stores.open(id).await.unwrap();
    assert!(lease.load_state().await.unwrap().is_none());
    let agent = Agent::start_without_model(id.to_string()).unwrap();
    lease.attach(agent.host()).await.unwrap();
    (lease, agent)
}

async fn send(agent: &Agent, id: &str) {
    let message = ThreadMessage {
        id: id.to_owned(),
        source_id: "sender".into(),
        kind: Default::default(),
        payload: OpaquePayload::text(id),
        context: Vec::new(),
    };
    agent
        .deliver_message(message, WakePolicy::StoreOnly)
        .await
        .unwrap();
}

#[tokio::test]
async fn restores_one_owner_and_pages_original_commits_across_epochs() {
    let root = tempfile::tempdir().unwrap();
    let stores = SessionStores::new(root.path().to_owned());
    let separate_directory = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let (opened, raced) = tokio::join!(stores.open(id), stores.open(id));
    let lease = match (opened, raced) {
        (Ok(lease), Err(SessionStoreError::Busy(busy)))
        | (Err(SessionStoreError::Busy(busy)), Ok(lease)) => {
            assert_eq!(busy, id);
            lease
        }
        other => panic!("预期一个独占写端，实际 {other:?}"),
    };
    let agent = Agent::start_without_model(id.to_string()).unwrap();
    lease.attach(agent.host()).await.unwrap();
    assert!(
        matches!(separate_directory.open(id).await, Err(SessionStoreError::Busy(busy)) if busy == id)
    );
    let first = lease.save_current().await.unwrap();
    send(&agent, "one").await;
    let next = lease.save_current().await.unwrap();
    assert_eq!(first.runtime_epoch, next.runtime_epoch);
    assert!(next.revision > first.revision);
    lease.close().await.unwrap();
    let durable_before = stores
        .history(id, HistoryQuery::default())
        .await
        .unwrap()
        .durable_through;

    let restored = separate_directory.open(id).await.unwrap();
    assert_eq!(restored.history_base(), durable_before);
    let current = restored.load_state().await.unwrap().unwrap().into_current();
    assert_eq!(
        current
            .state
            .inbox
            .iter()
            .map(|entry| entry.message.id.as_str())
            .collect::<Vec<_>>(),
        ["one"]
    );
    let resumed = Agent::restore_without_model(current.into()).unwrap();
    restored.attach(resumed.host()).await.unwrap();
    let epoch = resumed.host().runtime_epoch();
    assert_ne!(epoch, first.runtime_epoch);
    assert!(matches!(
        stores.open(id).await,
        Err(SessionStoreError::Busy(_))
    ));
    send(&resumed, "two").await;
    restored.flush_history().await.unwrap();
    let after = stores
        .history(
            id,
            HistoryQuery {
                after: durable_before,
                through: None,
                limit: 1,
            },
        )
        .await
        .unwrap();
    let event = &after.events[0];
    assert_eq!(
        (
            event.cursor,
            event.runtime_epoch,
            event.export.effect.sequence
        ),
        (durable_before + 1, epoch, 1)
    );
    assert_eq!(event.export.effect.inbox[0].message.id, "two");
    let message = &event.export.effect.inbox[0];
    let files = paths(root.path(), id);
    assert_eq!(
        (Some(message.clone()), None),
        (
            archive::originals::inbox(&files, epoch, message.sequence).unwrap(),
            archive::originals::inbox(&files, first.runtime_epoch, message.sequence).unwrap()
        )
    );
    restored.close().await.unwrap();

    let mut query = HistoryQuery {
        limit: 1,
        ..HistoryQuery::default()
    };
    let mut cursors = Vec::new();
    let mut messages = Vec::new();
    let reader = stores.read(id).await.unwrap();
    let durable_through = loop {
        let page = reader.history(query).await.unwrap();
        let light = reader.history_effects(query).await.unwrap();
        assert_eq!(
            (light.durable_through, light.next_after, light.events.len()),
            (page.durable_through, page.next_after, page.events.len()),
        );
        for (light, full) in light.events.into_iter().zip(page.events) {
            assert_eq!(
                (
                    light.cursor,
                    light.runtime_epoch,
                    serde_json::to_value(&light.effect).unwrap(),
                ),
                (
                    full.cursor,
                    full.runtime_epoch,
                    serde_json::to_value(&full.export.effect).unwrap(),
                ),
            );
            cursors.push(light.cursor);
            messages.extend(
                light
                    .effect
                    .inbox
                    .iter()
                    .map(|entry| entry.message.id.clone()),
            );
        }
        let Some(after) = page.next_after else {
            break page.durable_through;
        };
        query.after = after;
        query.through = Some(page.durable_through);
    };
    assert_eq!(cursors, (1..=durable_through).collect::<Vec<_>>());
    assert_eq!(messages, ["one", "two"]);
}

#[tokio::test]
async fn cancelled_cold_query_keeps_its_lease_until_sqlite_returns() {
    let root = tempfile::tempdir().unwrap();
    let stores = Arc::new(SessionStores::new(root.path().to_owned()));
    let id = AgentId::new_v4();
    let (lease, agent) = start(&stores, id).await;
    send(&agent, "archived").await;
    lease.close().await.unwrap();

    let reader = stores.read(id).await.unwrap();
    let (started, issued) = oneshot::channel();
    let (finish, blocked) = std::sync::mpsc::channel();
    let query = tokio::spawn(async move {
        reader
            .run(move |paths| {
                let db = Connection::open_with_flags(
                    paths.archive(),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                db.execute_batch("BEGIN; SELECT count(*) FROM events;")?;
                started.send(()).unwrap();
                // 测试发出释放信号或失败后丢弃发送端，再结束 SQLite 读事务。
                let _ = blocked.recv();
                drop(db);
                Ok(())
            })
            .await
    });
    issued.await.unwrap();
    query.abort();
    assert!(query.await.unwrap_err().is_cancelled());

    let deleting = Arc::clone(&stores);
    let mut deletion = tokio::spawn(async move {
        deleting
            .delete(id, crate::SessionRemoval::ExpiredSession)
            .await
    });
    assert!(
        timeout(Duration::from_millis(30), &mut deletion)
            .await
            .is_err()
    );
    timeout(Duration::from_secs(15), async {
        let other = stores.open(AgentId::new_v4()).await.unwrap();
        other.close().await.unwrap();
    })
    .await
    .expect("另一个会话应能在被取消的读事务持有租约时打开和关闭");
    finish.send(()).unwrap();
    assert!(
        timeout(Duration::from_secs(15), deletion)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    );
    assert!(!paths(root.path(), id).agent().exists());
}

#[tokio::test]
async fn shutdown_rejects_admission_and_drains_read_and_write_obligations() {
    let root = tempfile::tempdir().unwrap();
    let stores = Arc::new(SessionStores::new(root.path().to_owned()));
    let id = AgentId::new_v4();
    let (_writer, agent) = start(&stores, id).await;
    send(&agent, "persist-on-shutdown").await;
    let reader = stores.read(id).await.unwrap();
    let shutdown = Arc::clone(&stores);
    let mut shutdown = tokio::spawn(async move { shutdown.shutdown().await });
    assert!(
        timeout(Duration::from_millis(30), &mut shutdown)
            .await
            .is_err()
    );
    assert!(matches!(
        stores.open(AgentId::new_v4()).await,
        Err(SessionStoreError::Stopped)
    ));
    reader.release();
    assert!(
        timeout(Duration::from_secs(15), shutdown)
            .await
            .unwrap()
            .unwrap()
            .is_empty()
    );
    let reopened = SessionStores::new(root.path().to_owned());
    let lease = reopened.open(id).await.unwrap();
    let current = lease.load_state().await.unwrap().unwrap().into_current();
    assert_eq!(
        current.state.inbox.iter().next().unwrap().message.id,
        "persist-on-shutdown"
    );
    lease.close().await.unwrap();
}

#[tokio::test]
async fn sqlite_write_fault_preserves_owner_and_current_receipt_then_retries() {
    let root = tempfile::tempdir().unwrap();
    let stores = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let (lease, agent) = start(&stores, id).await;
    let db = Connection::open(paths(root.path(), id).archive()).unwrap();
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    send(&agent, "held-by-writer").await;
    assert!(matches!(
        lease.flush_history().await,
        Err(SessionStoreError::Write(_))
    ));
    let receipt = lease.save_current().await.unwrap();
    assert_eq!(receipt.runtime_epoch, agent.host().runtime_epoch());
    assert!(matches!(
        lease.close().await,
        Err(SessionStoreError::Write(_))
    ));
    assert!(matches!(
        stores.open(id).await,
        Err(SessionStoreError::Busy(_))
    ));
    db.execute_batch("ROLLBACK").unwrap();
    drop(db);
    lease.close().await.unwrap();
    let history = stores.history(id, HistoryQuery::default()).await.unwrap();
    let messages: Vec<_> = history
        .events
        .iter()
        .flat_map(|entry| entry.export.effect.inbox.iter())
        .map(|entry| entry.message.id.as_str())
        .collect();
    assert_eq!(messages, ["held-by-writer"]);
    let lease = stores.open(id).await.unwrap();
    assert!(lease.load_state().await.unwrap().is_some());
    lease.close().await.unwrap();
}

#[tokio::test]
async fn current_file_fault_does_not_acknowledge_or_block_history() {
    let root = tempfile::tempdir().unwrap();
    let stores = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let (lease, agent) = start(&stores, id).await;
    let path = paths(root.path(), id).current();
    let original = path.with_extension("previous");
    fs::rename(&path, &original).unwrap();
    fs::create_dir(&path).unwrap();
    send(&agent, "committed-history").await;
    assert!(matches!(
        lease.save_current().await,
        Err(SessionStoreError::Io(_))
    ));
    lease.flush_history().await.unwrap();
    let history = stores.history(id, HistoryQuery::default()).await.unwrap();
    assert_eq!(
        history.events[0].export.effect.inbox[0].message.id,
        "committed-history"
    );
    assert!(matches!(lease.close().await, Err(SessionStoreError::Io(_))));
    assert!(matches!(
        stores.open(id).await,
        Err(SessionStoreError::Busy(_))
    ));
    fs::remove_dir(&path).unwrap();
    lease.close().await.unwrap();
    let recovered = stores.open(id).await.unwrap();
    let state = recovered
        .load_state()
        .await
        .unwrap()
        .unwrap()
        .into_current();
    assert_eq!(
        state.state.inbox.iter().next().unwrap().message.id,
        "committed-history"
    );
    recovered.close().await.unwrap();
}

#[tokio::test]
async fn corrupt_new_state_and_unrelated_sqlite_are_rejected_without_touching_legacy() {
    let root = tempfile::tempdir().unwrap();
    let stores = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let legacy = root.path().join(id.to_string());
    fs::create_dir(&legacy).unwrap();
    let old = legacy.join("history.sqlite");
    fs::write(&old, b"old session backup sentinel").unwrap();
    assert!(
        stores
            .history(id, HistoryQuery::default())
            .await
            .unwrap()
            .events
            .is_empty()
    );
    assert!(!root.path().join(LAYOUT).exists());
    let (lease, _) = start(&stores, id).await;
    lease.close().await.unwrap();
    let new_paths = paths(root.path(), id);
    fs::write(new_paths.current(), b"not current JSON").unwrap();
    let lease = stores.open(id).await.unwrap();
    assert!(matches!(
        lease.load_state().await,
        Err(SessionStoreError::Current(_))
    ));
    lease.close().await.unwrap();
    fs::remove_file(new_paths.archive()).unwrap();
    let db = Connection::open(new_paths.archive()).unwrap();
    db.execute_batch("CREATE TABLE unrelated (payload TEXT)")
        .unwrap();
    drop(db);
    assert!(matches!(
        stores.open(id).await,
        Err(SessionStoreError::Invalid(_))
    ));
    assert!(matches!(
        stores.history(id, HistoryQuery::default()).await,
        Err(SessionStoreError::Invalid(_))
    ));
    assert!(
        stores
            .delete(id, crate::SessionRemoval::ExpiredSession)
            .await
            .unwrap()
    );
    assert_eq!(fs::read(old).unwrap(), b"old session backup sentinel");
}

#[tokio::test]
async fn durable_indexes_find_original_tool_resources_and_turns_and_expire_billing() {
    let root = tempfile::tempdir().unwrap();
    let stores = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let paths = paths(root.path(), id);
    let lock = paths.writer().unwrap();
    archive::initialize(&paths).unwrap();
    let epoch = RuntimeEpoch::new();
    // 旧归档中的 TaskRecord 没有新版的进程观察或调度字段。
    let task: TaskRecord = serde_json::from_value(serde_json::json!({
        "id": "task:original", "callId": "original", "toolId": "exec",
        "turnId": "turn", "revision": 2, "status": "succeeded", "startedSequence": 1
    }))
    .unwrap();
    let delivery = ToolDelivery {
        target: ToolDeliveryTarget::CallResult,
        call_id: task.call_id.clone(),
        tool_id: task.tool_id.clone(),
        output: ToolOutput::text("preview".into()),
        delivered_context: Vec::new(),
        outcome: ToolOutcome::Succeeded,
        cancellation_cause: None,
    };
    let turn = TurnRecord {
        turn_id: task.turn_id.clone(),
        state: TurnState::Cancelled,
        input_id: Some("input".into()),
        model_steps: 1,
        elapsed_ms: Some(42),
    };
    let reference = ResourceReference::new("full-output".into(), 25, "text/plain".into()).unwrap();
    let receipt = serde_json::json!({
        "inferenceId": "sub-attempt:3:aux:0", "accountId": "frozen-account", "modelId": "frozen-model",
        "attempt": {
            "logicalRequestId": "original-request", "coreAttemptId": "aux",
            "generation": 0, "stage": "stream", "outcome": "cancelled", "usageIsTerminal": false
        },
        "accounting": { "usage": {}, "costs": {
                        "standard": {"value": {"kind": "unknown", "reason": "missingPrice"}},
                        "actual": {"value": {"kind": "unknown", "reason": "missingPrice"}}
                    } }, "recordedAt": 42,
    });
    let settlement = any_agent::model::ApiCallEvent {
        turn_id: Some(turn.turn_id.clone()),
        attempt_id: "aux".into(),
        generation: 0,
        payload: OpaquePayload::new(
            "pl.model.sub-attempt-settlement",
            pl_model_runtime::runtime::SETTLEMENT_VERSION,
            serde_json::json!({
                "turnId": turn.turn_id, "attemptId": "aux", "logicalRequestId": "original-request",
                "generation": 0, "retry": 0, "billing": receipt,
            })
            .to_string(),
        )
        .unwrap(),
    };
    let receipt: InferenceBillingRecord = serde_json::from_value(receipt).unwrap();
    let commit = HistoryExport::new(
        Arc::new(ThreadEffectBatch {
            thread_id: id.to_string(),
            sequence: 1,
            tasks: vec![task.clone()].into(),
            deliveries: vec![delivery].into(),
            auxiliary_settlements: vec![settlement].into(),
            turn: Some(turn.clone()),
            ..Default::default()
        }),
        ThreadSnapshot {
            commit_sequence: 1,
            ..Default::default()
        },
        None,
    );
    let mut db = None;
    let fault = Connection::open(paths.archive()).unwrap();
    fault.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(archive::append(&mut db, &paths, epoch, 0, &commit).is_err());
    assert_eq!(
        stores.billing(id).await.unwrap().as_slice(),
        std::slice::from_ref(&receipt)
    );
    fault.execute_batch("ROLLBACK").unwrap();
    drop(fault);
    archive::append(&mut db, &paths, epoch, 0, &commit).unwrap();
    let repair = HistoryExport::new(
        Arc::new(ThreadEffectBatch {
            thread_id: id.to_string(),
            sequence: 2,
            delivery_repairs: vec![OutputRepair {
                call_id: task.call_id.clone(),
                reference: reference.clone(),
            }]
            .into(),
            ..Default::default()
        }),
        ThreadSnapshot {
            commit_sequence: 2,
            ..Default::default()
        },
        None,
    );
    archive::append(&mut db, &paths, epoch, 0, &repair).unwrap();
    let later = TurnRecord {
        turn_id: "later-turn".into(),
        input_id: Some("later-input".into()),
        ..turn.clone()
    };
    archive::append(
        &mut db,
        &paths,
        epoch,
        0,
        &HistoryExport::new(
            Arc::new(ThreadEffectBatch {
                thread_id: id.to_string(),
                sequence: 3,
                turn: Some(later.clone()),
                ..Default::default()
            }),
            ThreadSnapshot {
                commit_sequence: 3,
                ..Default::default()
            },
            None,
        ),
    )
    .unwrap();
    drop(db);
    drop(lock);

    let result = stores.tool_task(id, &task.call_id).await.unwrap().unwrap();
    assert_eq!(result.task, task);
    assert_eq!(
        result.delivery.unwrap().delivered_context,
        [ContextContent::Resource {
            reference: reference.clone()
        }]
    );
    assert_eq!(
        stores
            .tool_resource(id, &task.id, reference.id())
            .await
            .unwrap(),
        Some(reference)
    );
    assert_eq!(stores.latest_completed_turn(id).await.unwrap(), Some(later));
    assert_eq!(
        stores.completed_turn(id, &turn.turn_id).await.unwrap(),
        Some(turn.clone())
    );
    let reader = stores.read(id).await.unwrap();
    assert_eq!(
        reader.completed_turn_for_input("input").await.unwrap(),
        Some(turn.clone())
    );
    assert_eq!(
        reader
            .completed_turn_for_input(&turn.turn_id)
            .await
            .unwrap(),
        None
    );
    drop(reader);
    assert_eq!(
        stores.billing(id).await.unwrap().as_slice(),
        std::slice::from_ref(&receipt)
    );
    assert_eq!(
        stores.billing_page(BillingQuery::default()).await.unwrap(),
        [crate::BillingEntry {
            cursor: 1,
            agent_id: id,
            turn_id: Some(turn.turn_id),
            record: receipt
        }]
    );
    assert_eq!(
        stores
            .billing_before(crate::BillingBefore {
                agent_id: id,
                input_id: "input".into(),
                before: None,
                limit: 1,
            })
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.cursor)
            .collect::<Vec<_>>(),
        [1]
    );
    assert!(
        stores
            .billing_before(crate::BillingBefore {
                agent_id: id,
                input_id: "in".into(),
                before: None,
                limit: 1,
            })
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        stores
            .delete(id, crate::SessionRemoval::ArchivedExecution)
            .await
            .unwrap()
    );
    assert!(!paths.agent().exists());
    assert_eq!(stores.billing(id).await.unwrap().len(), 1);
    assert!(
        !stores
            .delete(id, crate::SessionRemoval::ExpiredSession)
            .await
            .unwrap()
    );
    assert!(
        !stores
            .delete(id, crate::SessionRemoval::ExpiredSession)
            .await
            .unwrap()
    );
    assert!(stores.billing(id).await.unwrap().is_empty());
    assert!(
        stores
            .billing_page(BillingQuery::default())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn archive_writer_keeps_wal_open_across_commits_until_lease_close() {
    let root = tempfile::tempdir().unwrap();
    let stores = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let (lease, agent) = start(&stores, id).await;
    let wal = paths(root.path(), id)
        .archive()
        .with_extension("sqlite3-wal");
    for message in ["first", "second"] {
        send(&agent, message).await;
        lease.flush_history().await.unwrap();
        assert!(
            wal.is_file(),
            "独占写端存活时不应在每次提交后关闭最后一个连接"
        );
        let page = stores.history(id, HistoryQuery::default()).await.unwrap();
        assert!(page.durable_through > 0);
    }
    lease.close().await.unwrap();
    assert!(!wal.exists(), "释放写租约前应关闭归档连接");
}
