use super::*;
use pl_core_legacy::{
    context::{ContextContent, OpaquePayload, ResourceReference, content_hash},
    model::{ModelStepOutput, ModelUsage, ModelUsageBinding},
    persistence::{SessionStoreError, SqliteSessionStore},
    thread::{
        AttemptOutcome, ThreadCheckpoint, ThreadEffectBatch, ThreadSnapshot, ToolDelivery,
        ToolOutcome,
        cold::{ColdStore, ThreadWrite},
        input::{InputChange, InputRecord, InputState, ThreadInput},
        journal::AttemptUpdate,
        task::{TaskRecord, TaskStatus},
    },
    tool::ToolOutput,
};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use std::sync::Arc;
use uuid::Uuid;

const RESOURCE_BYTES: &[u8] = b"archived stdout\0\xff";

fn resource_reference() -> ResourceReference {
    let digest = content_hash(RESOURCE_BYTES);
    let hash = digest.strip_prefix("sha256:").unwrap();
    ResourceReference::new(
        format!("mai.thread.resource:{hash}"),
        digest,
        RESOURCE_BYTES.len() as u64,
        "application/octet-stream".into(),
    )
    .unwrap()
}

fn queued_input() -> InputRecord {
    InputRecord {
        accepted_sequence: 1,
        delivery: Default::default(),
        input: ThreadInput {
            id: "queued-input".into(),
            payload: OpaquePayload::text("尚未消费的原始输入"),
            context: vec![ContextContent::Text {
                text: Arc::from("排队输入正文"),
            }],
        },
        ordinal: 1,
        revision: 1,
        state: InputState::Pending,
    }
}

fn billed_attempt() -> AttemptUpdate {
    let usage = ModelUsage {
        input_tokens: Some(60),
        output_tokens: Some(12),
        cache_read_tokens: Some(10),
        total_tokens: Some(72),
        ..Default::default()
    };
    let frame = serde_json::json!({
        "bindings": [],
        "receipt": {
            "binding": {
                "providerInstanceId": "fixture-provider",
                "requestedModel": "fixture-model",
                "adapter": "openAi",
                "protocol": "responses",
                "isolation": "test",
                "purpose": "review",
                "contextWindow": 1024
            },
            "response": {
                "content": null,
                "model": "fixture-model",
                "accounting": {
                    "usage": usage,
                    "pricing": {"kind": "estimated", "cost": {"currency": "USD", "amount": 0.0012}}
                }
            }
        }
    });
    AttemptUpdate {
        request_metadata: None,
        usage_binding: Some(ModelUsageBinding {
            route_identity: None,
            model: "fixture-model".into(),
            context_window: Some(1024),
        }),
        tool_projection: None,
        turn_id: "turn-1".into(),
        attempt_id: "attempt-1".into(),
        retry_of: None,
        input_revision: 0,
        tools: Default::default(),
        outcome: AttemptOutcome::Committed(ModelStepOutput {
            attempt_id: "attempt-1".into(),
            base_context_revision: 0,
            content: vec![ContextContent::Opaque {
                payload: OpaquePayload::new("pl.model.assistant", 2, frame.to_string()).unwrap(),
            }],
            tool_calls: vec![],
            private_context: None,
            usage,
        }),
        input_estimate: None,
    }
}

async fn old_database(root: &Path, id: Uuid) -> PathBuf {
    let path = root
        .join("sessions")
        .join(id.to_string())
        .join("history.sqlite");
    let owner = id.to_string();
    let reference = resource_reference();
    let hash = reference.content_digest().strip_prefix("sha256:").unwrap();
    let resource_root = root.join("artifacts/files/thread-resources");
    fs::create_dir_all(&resource_root).unwrap();
    fs::write(resource_root.join(hash), RESOURCE_BYTES).unwrap();
    let store = SqliteSessionStore::open(SqliteSessionOptions { path: path.clone() })
        .await
        .unwrap();
    let effect = ThreadEffectBatch {
        thread_id: owner.clone(),
        sequence: 1,
        committed_at: 1_700_000_000,
        attempt: Some(billed_attempt()),
        inputs: Arc::from([InputChange::Accepted(queued_input())]),
        tasks: Arc::from([TaskRecord {
            id: "task:call-1".into(),
            call_id: "call-1".into(),
            tool_id: "exec".into(),
            turn_id: "turn-1".into(),
            revision: 2,
            status: TaskStatus::Succeeded,
            cancel_requested: false,
            acknowledgement: None,
            started_sequence: Some(1),
        }]),
        deliveries: Arc::from([ToolDelivery {
            target: Default::default(),
            call_id: "call-1".into(),
            tool_id: "exec".into(),
            output: ToolOutput::new(
                OpaquePayload::text("原始结果\0完整保留"),
                vec![ContextContent::Resource { reference }],
            ),
            delivered_context: vec![],
            outcome: ToolOutcome::Succeeded,
        }]),
        ..Default::default()
    };
    let mut state = ThreadSnapshot {
        inputs: Arc::from([queued_input()]),
        input_ordinal: 1,
        commit_sequence: 1,
        ..Default::default()
    };
    store.fold_usage(&mut state.usage_summary, &effect);
    store
        .admit(
            &owner,
            ThreadWrite {
                effect: Arc::new(effect),
                checkpoint: ThreadCheckpoint::capture(owner.clone(), 1, state),
                output_claim: None,
            },
        )
        .unwrap();
    store.flush().await.unwrap();
    store.shutdown().await.unwrap();
    Connection::open(&path).unwrap().execute_batch("DROP TABLE thread_tool_task_resources; DROP TABLE thread_tool_tasks; PRAGMA user_version=11").unwrap();
    path
}

#[tokio::test]
async fn uninitialized_empty_database_is_reported_without_migration_or_rebuilding() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let path = data
        .join("sessions")
        .join(Uuid::from_u128(1).to_string())
        .join("history.sqlite");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, []).unwrap();
    let before = check_pl_sessions(&data).unwrap().sessions.remove(0).before;
    assert_eq!(
        before,
        SessionInspection {
            schema: 0,
            original_tables: vec![],
            indexed_tasks: None,
            indexed_resources: None,
        }
    );
    let report = prepare_pl_sessions(&data, &temp.path().join("backup"))
        .await
        .unwrap();
    assert_eq!(
        (
            &report.sessions[0].after,
            &report.sessions[0].backup,
            &report.sessions[0].canonical
        ),
        (&Some(before), &None, &None)
    );
    assert_eq!(fs::read(&path).unwrap(), Vec::<u8>::new());
    let store = SqliteSessionStore::open(SqliteSessionOptions { path: path.clone() })
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    assert_eq!(
        session_database::inspect(&path).unwrap().schema,
        SESSION_SCHEMA_VERSION
    );
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version=0")
        .unwrap();
    assert!(
        check_pl_sessions(&data).is_err(),
        "有业务表的 schema 0 不属于未初始化空库"
    );
}

#[tokio::test]
async fn offline_preparation_preserves_source_and_reads_pending_input_resource_and_bill() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    let id = Uuid::from_u128(1);
    let path = old_database(&data, id).await;
    let product = data.join("mai-team.sqlite3");
    fs::write(&product, b"product schema 38 stays untouched\0\xff").unwrap();
    let original_file = fs::read(&path).unwrap();
    let before = check_pl_sessions(&data).unwrap();
    assert_eq!(before.sessions[0].before.schema, 11);
    assert_eq!(fs::read(&path).unwrap(), original_file);
    assert!(matches!(
        SqliteSessionStore::open(SqliteSessionOptions { path: path.clone() }).await,
        Err(SessionStoreError::UnsupportedSchema { found: 11, .. })
    ));

    let backup = temp.path().join("backup");
    let report = prepare_pl_sessions(&data, &backup).await.unwrap();
    let entry = &report.sessions[0];
    let after = entry.after.as_ref().unwrap();
    assert_eq!(
        (&after.original_tables, after.schema, after.indexed_tasks),
        (
            &entry.before.original_tables,
            SESSION_SCHEMA_VERSION,
            Some(1)
        )
    );
    assert_eq!(
        session_database::inspect(&backup.join(&entry.database)).unwrap(),
        entry.before
    );
    assert_eq!(fs::read(&path).unwrap(), original_file);
    assert_eq!(
        fs::read(&product).unwrap(),
        b"product schema 38 stays untouched\0\xff"
    );
    let persisted: SessionMigrationReport =
        serde_json::from_slice(&fs::read(backup.join("report.json")).unwrap()).unwrap();
    assert_eq!(persisted, report);
    let working_copy = backup.join(entry.working_copy.as_ref().unwrap());
    let extracted = legacy_session::read_working_copy(&working_copy, after)
        .await
        .unwrap();
    assert_eq!(
        entry.canonical,
        Some(LegacySessionReceipt {
            thread_id: id.to_string(),
            state_revision: Some(1),
            history_fence: Some(1),
            effect_count: 1,
            pending_input_count: 1,
        })
    );
    assert_eq!(
        extracted.checkpoint.unwrap().state.inputs.as_ref(),
        &[queued_input()]
    );
    assert_eq!(
        extracted.effects[0].inputs.as_ref(),
        &[InputChange::Accepted(queued_input())]
    );
    assert_eq!(
        serde_json::to_value(extracted.effects[0].attempt.as_ref().unwrap()).unwrap(),
        serde_json::to_value(billed_attempt()).unwrap(),
    );
    let [ContextContent::Resource { reference }] =
        extracted.effects[0].deliveries[0].output.context()
    else {
        panic!("缺少命令归档的外置资源引用");
    };
    assert_eq!(reference, &resource_reference());
    let hash = reference.content_digest().strip_prefix("sha256:").unwrap();
    reference
        .verify(&fs::read(data.join("artifacts/files/thread-resources").join(hash)).unwrap())
        .unwrap();
    let store = SqliteSessionStore::open(SqliteSessionOptions { path: working_copy })
        .await
        .unwrap();
    let fact = ColdStore::read_tool_task(&store, &id.to_string(), "task:call-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fact.task.status, TaskStatus::Succeeded);
    assert!(fact.delivery.is_some());
    store.shutdown().await.unwrap();
    let repeated = prepare_pl_sessions(&data, &temp.path().join("backup-current"))
        .await
        .unwrap();
    assert_eq!(repeated, report);
    assert!(
        prepare_pl_sessions(&data, &backup).await.is_err(),
        "不能覆盖旧备份"
    );
}

#[tokio::test]
async fn migration_reopens_native_current_and_history_beside_legacy_backup() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let id = Uuid::from_u128(1);
    let source = old_database(&data, id).await;
    let original = fs::read(&source)?;
    let backup = temp.path().join("backup");
    let report = migrate_pl_sessions(&data, &backup).await?;
    let entry = &report.sessions[0];
    let native = entry.native.as_ref().context("缺少旁路导入收据")?;
    assert_eq!(
        native.directory,
        Path::new("native/sessions").join(id.to_string())
    );
    let directory = backup.join(&native.directory);
    assert!(directory.join("current.json").is_file());
    assert!(directory.join("history.sqlite").is_file());
    assert_eq!(
        (
            native.receipt.source_fence,
            native.receipt.effect_count,
            native.receipt.pending_input_count,
            native.receipt.resource_count
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(fs::read(&source)?, original);
    let persisted: SessionMigrationReport =
        serde_json::from_slice(&fs::read(backup.join("report.json"))?)?;
    assert_eq!(persisted, report);
    Ok(())
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[tokio::test]
async fn activation_preserves_both_copies_and_restores_a_native_owner() -> Result<()> {
    use pl_studio_runtime::{NativeSessionHost, NativeSessionOptions, NativeSessionStart};

    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let id = Uuid::from_u128(1);
    let thread_id = id.to_string();
    let source = old_database(&data, id).await;
    let original = fs::read(&source)?;
    let backup = temp.path().join("backup");
    let migration = migrate_pl_sessions(&data, &backup).await?;
    let entry = &migration.sessions[0];
    let native = entry.native.as_ref().unwrap();
    let candidate = backup.join(&native.directory);
    let migrated_current = fs::read(candidate.join("current.json"))?;
    let original_backup = fs::read(backup.join(entry.backup.as_ref().unwrap()))?;

    let lease = DataDirectoryLease::acquire(&data)?;
    assert!(activate_pl_sessions(&data, &backup).await.is_err());
    drop(lease);
    assert_eq!(fs::read(&source)?, original);

    let activated = activate_pl_sessions(&data, &backup).await?;
    let switched = &activated.sessions[0];
    assert_eq!(switched.status, activation::ActivationStatus::Activated);
    let retained = data.join(switched.retained_source.as_ref().unwrap());
    assert_eq!(fs::read(retained.join("history.sqlite"))?, original);
    let product = source.parent().unwrap();
    let current = product.join("current.json");
    assert_eq!(fs::read(&current)?, migrated_current);
    assert_eq!(fs::read(candidate.join("current.json"))?, migrated_current);
    assert_eq!(
        fs::read(backup.join(entry.backup.as_ref().unwrap()))?,
        original_backup
    );

    // 模拟交换完成而汇总收据尚未保存。重试只重建汇总，目录仍原位。
    let identity = session_files::directory_identity(product)?;
    fs::remove_file(backup.join("activation.json"))?;
    assert_eq!(activate_pl_sessions(&data, &backup).await?, activated);
    assert_eq!(session_files::directory_identity(product)?, identity);

    let mut changed_current = migrated_current.clone();
    changed_current.push(b'\n');
    fs::write(&current, &changed_current)?;
    assert!(restore_pl_sessions(&data, &backup).await.is_err());
    assert_eq!(fs::read(&current)?, changed_current);
    assert_eq!(fs::read(retained.join("history.sqlite"))?, original);
    fs::write(&current, &migrated_current)?;

    let restored = restore_pl_sessions(&data, &backup).await?;
    assert_eq!(
        restored.sessions[0].status,
        activation::ActivationStatus::Restored
    );
    assert_eq!(fs::read(&source)?, original);
    assert!(!current.exists());
    assert_eq!(activate_pl_sessions(&data, &backup).await?, activated);

    let accounting = temp.path().join("calls");
    fs::create_dir(&accounting)?;
    let host = NativeSessionHost::open(&accounting).await?;
    let session = host
        .open_session(NativeSessionOptions {
            thread_id: thread_id.clone(),
            root_thread_id: thread_id,
            directory: product.to_owned(),
            start: NativeSessionStart::Restore,
            resources: Some(native_import::resource_access(&data)),
        })
        .await?;
    let reader = session.history();
    assert_eq!(
        (
            session.restored(),
            reader.database_id(),
            reader.head().await?
        ),
        (
            true,
            native.receipt.history_database_id.as_str(),
            native.receipt.history_head
        )
    );
    assert_eq!(
        session.thread().snapshot().inputs[0].input.id,
        "queued-input"
    );
    reader.close().await;
    session.close().await?;
    host.close().await?;
    Ok(())
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[tokio::test]
async fn activation_retires_an_initialized_empty_old_database_and_can_restore_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let id = Uuid::from_u128(1);
    let database = data
        .join("sessions")
        .join(id.to_string())
        .join("history.sqlite");
    let store = SqliteSessionStore::open(SqliteSessionOptions {
        path: database.clone(),
    })
    .await?;
    store.shutdown().await?;
    let original = fs::read(&database)?;
    let backup = temp.path().join("backup");
    let report = migrate_pl_sessions(&data, &backup).await?;
    assert!(report.sessions[0].native.is_none());
    assert!(mai_server::maintenance::require_native_sessions(&data).is_err());

    let activated = activate_pl_sessions(&data, &backup).await?;
    assert_eq!(
        activated.sessions[0].status,
        activation::ActivationStatus::Activated
    );
    assert!(!database.exists());
    assert_eq!(
        fs::read(
            data.join(activated.sessions[0].retained_source.as_ref().unwrap())
                .join("history.sqlite")
        )?,
        original
    );
    mai_server::maintenance::require_native_sessions(&data)?;
    assert_eq!(activate_pl_sessions(&data, &backup).await?, activated);

    let restored = restore_pl_sessions(&data, &backup).await?;
    assert_eq!(
        restored.sessions[0].status,
        activation::ActivationStatus::Restored
    );
    assert_eq!(fs::read(database)?, original);
    Ok(())
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[tokio::test]
async fn activation_rejects_incomplete_identity_and_drift_before_any_swap() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let first = old_database(&data, Uuid::from_u128(1)).await;
    let last = old_database(&data, Uuid::from_u128(2)).await;
    let original_first = fs::read(&first)?;
    let original_last = fs::read(&last)?;
    let prepared = temp.path().join("prepared");
    prepare_pl_sessions(&data, &prepared).await?;
    assert!(activate_pl_sessions(&data, &prepared).await.is_err());

    let backup = temp.path().join("backup");
    let mut migration = migrate_pl_sessions(&data, &backup).await?;
    let report_path = backup.join("report.json");
    let original_report = fs::read(&report_path)?;
    let last_entry = &mut migration.sessions[1];
    let native = last_entry.native.as_mut().unwrap();
    let candidate_current = backup.join(&native.directory).join("current.json");
    native.receipt.thread_id = Uuid::from_u128(1).to_string();
    fs::write(&report_path, serde_json::to_vec(&migration)?)?;
    assert!(activate_pl_sessions(&data, &backup).await.is_err());
    fs::write(&report_path, original_report)?;

    let current = fs::read(&candidate_current)?;
    let mut changed = current.clone();
    changed.push(b'\n');
    fs::write(&candidate_current, changed)?;
    assert!(activate_pl_sessions(&data, &backup).await.is_err());
    fs::write(&candidate_current, current)?;

    let reference = resource_reference();
    let hash = reference.content_digest().strip_prefix("sha256:").unwrap();
    let asset = data.join("artifacts/files/thread-resources").join(hash);
    fs::write(&asset, vec![0; RESOURCE_BYTES.len()])?;
    assert!(activate_pl_sessions(&data, &backup).await.is_err());
    fs::write(&asset, RESOURCE_BYTES)?;

    let last_db = Connection::open(&last)?;
    last_db.execute_batch("PRAGMA user_version=12")?;
    drop(last_db);
    let modified_last = fs::read(&last)?;
    assert_ne!(original_last, modified_last);
    assert!(activate_pl_sessions(&data, &backup).await.is_err());
    assert_eq!(fs::read(&first)?, original_first);
    assert_eq!(fs::read(&last)?, modified_last);
    assert!(!first.parent().unwrap().join("current.json").exists());
    assert!(!last.parent().unwrap().join("current.json").exists());
    assert!(!backup.join("activation.json").exists());
    Ok(())
}

#[tokio::test]
async fn schema_twelve_wal_is_copied_and_effects_cross_page_boundary_in_order() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let owner = Uuid::from_u128(1).to_string();
    let path = data.join("sessions").join(&owner).join("history.sqlite");
    let store = SqliteSessionStore::open(SqliteSessionOptions { path: path.clone() })
        .await
        .unwrap();
    let pin = Connection::open(&path).unwrap();
    pin.execute_batch("BEGIN").unwrap();
    assert_eq!(
        pin.query_row("SELECT COUNT(*) FROM session_entries", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let mut state = ThreadSnapshot::default();
    for sequence in 1..=257 {
        let effect = ThreadEffectBatch {
            thread_id: owner.clone(),
            sequence,
            ..Default::default()
        };
        state.commit_sequence = sequence;
        store.fold_usage(&mut state.usage_summary, &effect);
        store
            .admit(
                &owner,
                ThreadWrite {
                    effect: Arc::new(effect),
                    checkpoint: ThreadCheckpoint::capture(owner.clone(), sequence, state.clone()),
                    output_claim: None,
                },
            )
            .unwrap();
    }
    store.shutdown().await.unwrap();
    let wal_path = path.with_extension("sqlite-wal");
    let source = fs::read(&path).unwrap();
    let wal = fs::read(&wal_path).unwrap();
    assert!(wal.len() > 32);

    let backup = temp.path().join("backup");
    let report = prepare_pl_sessions(&data, &backup).await.unwrap();
    let entry = &report.sessions[0];
    assert_eq!(entry.after, Some(entry.before.clone()));
    assert_eq!(entry.before.schema, SESSION_SCHEMA_VERSION);
    assert_eq!(
        entry.canonical,
        Some(LegacySessionReceipt {
            thread_id: owner,
            state_revision: Some(257),
            history_fence: Some(257),
            effect_count: 257,
            pending_input_count: 0,
        })
    );
    let copy = backup.join(entry.working_copy.as_ref().unwrap());
    let effects = legacy_session::read_working_copy(&copy, &entry.before)
        .await
        .unwrap()
        .effects;
    assert_eq!(
        effects
            .iter()
            .map(|effect| effect.sequence)
            .collect::<Vec<_>>(),
        (1..=257).collect::<Vec<_>>(),
    );
    assert_eq!(fs::read(path).unwrap(), source);
    assert_eq!(fs::read(wal_path).unwrap(), wal);
}

#[tokio::test]
async fn typed_checkpoint_identity_is_checked_even_when_row_hash_matches() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let path = old_database(&data, Uuid::from_u128(1)).await;
    let connection = Connection::open(&path).unwrap();
    let envelope: String = connection
        .query_row(
            "SELECT json_set(envelope,'$.threadId',?) FROM thread_checkpoints",
            [Uuid::from_u128(2).to_string()],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "UPDATE thread_checkpoints SET envelope=?,payload_hash=?",
            [&envelope, &content_hash(envelope.as_bytes())],
        )
        .unwrap();
    drop(connection);
    let source = fs::read(&path).unwrap();
    let backup = temp.path().join("backup");
    assert!(prepare_pl_sessions(&data, &backup).await.is_err());
    let report: SessionMigrationReport =
        serde_json::from_slice(&fs::read(backup.join("report.json")).unwrap()).unwrap();
    let entry = &report.sessions[0];
    assert!(
        entry
            .error
            .as_deref()
            .unwrap()
            .contains("checkpoint ownership mismatch")
    );
    assert_eq!((&entry.after, &entry.canonical), (&None, &None));
    assert!(entry.backup.is_some());
    assert!(entry.working_copy.is_some());
    assert_eq!(fs::read(path).unwrap(), source);
}

#[tokio::test]
async fn corrupt_effect_stops_the_batch_and_keeps_failed_step_atomic() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    let first = old_database(&data, Uuid::from_u128(1)).await;
    let broken = old_database(&data, Uuid::from_u128(2)).await;
    let pending = old_database(&data, Uuid::from_u128(3)).await;
    Connection::open(&broken)
        .unwrap()
        .execute("UPDATE session_entries SET payload_hash='damaged'", [])
        .unwrap();
    let backup = temp.path().join("backup");
    assert!(prepare_pl_sessions(&data, &backup).await.is_err());
    let report: SessionMigrationReport =
        serde_json::from_slice(&fs::read(backup.join("report.json")).unwrap()).unwrap();
    assert_eq!(
        report
            .sessions
            .iter()
            .map(|entry| (
                entry.after.is_some(),
                entry.backup.is_some(),
                entry.error.is_some()
            ))
            .collect::<Vec<_>>(),
        vec![
            (true, true, false),
            (false, true, true),
            (false, false, false)
        ]
    );
    assert_eq!(
        (
            session_database::inspect(&first).unwrap().schema,
            session_database::inspect(&broken).unwrap().schema,
            session_database::inspect(&pending).unwrap().schema
        ),
        (11, 11, 11)
    );
    let connection = Connection::open(&broken).unwrap();
    let tables: i64 = connection.query_row("SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('thread_tool_tasks','thread_tool_task_resources')", [], |row| row.get(0)).unwrap();
    assert_eq!(tables, 0);
    let envelope: String = connection
        .query_row("SELECT envelope FROM session_entries", [], |row| row.get(0))
        .unwrap();
    connection
        .execute(
            "UPDATE session_entries SET payload_hash=?",
            [content_hash(envelope.as_bytes())],
        )
        .unwrap();
    drop(connection);
    let resumed = prepare_pl_sessions(&data, &temp.path().join("retry-backup"))
        .await
        .unwrap();
    assert!(
        resumed
            .sessions
            .iter()
            .all(|entry| entry.after.as_ref().unwrap().schema == SESSION_SCHEMA_VERSION)
    );
}

#[tokio::test]
async fn maintenance_rejects_service_ownership_and_the_native_database_lease() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    let path = old_database(&data, Uuid::from_u128(1)).await;
    let service = DataDirectoryLease::acquire(&data).unwrap();
    assert!(check_pl_sessions(&data).is_err());
    assert!(
        prepare_pl_sessions(&data, &temp.path().join("blocked"))
            .await
            .is_err()
    );
    drop(service);
    let native = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("sqlite.lock"))
        .unwrap();
    native.try_lock().unwrap();
    assert!(
        prepare_pl_sessions(&data, &temp.path().join("native-blocked"))
            .await
            .is_err()
    );
    assert_eq!(session_database::inspect(&path).unwrap().schema, 11);
    drop(native);
    prepare_pl_sessions(&data, &temp.path().join("unlocked"))
        .await
        .unwrap();
}

#[tokio::test]
async fn directory_identity_and_supported_schema_are_explicit() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    let path = old_database(&data, Uuid::from_u128(1)).await;
    let renamed = path
        .parent()
        .unwrap()
        .with_file_name(Uuid::from_u128(2).to_string());
    fs::rename(path.parent().unwrap(), &renamed).unwrap();
    assert!(
        check_pl_sessions(&data).is_err(),
        "不能收养其他 Agent 的会话"
    );
    fs::rename(&renamed, path.parent().unwrap()).unwrap();
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version=10")
        .unwrap();
    assert!(
        check_pl_sessions(&data).is_err(),
        "Mai 本次只承诺 11→12，不隐式迁移更旧版本"
    );
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version=11")
        .unwrap();
    #[cfg(unix)]
    {
        let outside = temp.path().join("outside.sqlite");
        fs::rename(&path, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(check_pl_sessions(&data).is_err());
        fs::remove_file(&path).unwrap();
        fs::rename(outside, &path).unwrap();
    }
    assert!(
        prepare_pl_sessions(&data, &data.join("backup"))
            .await
            .is_err()
    );
    assert_eq!(session_database::inspect(&path).unwrap().schema, 11);
}
