use super::*;
use pretty_assertions::assert_eq;
use rusqlite::Connection;

const ROWS: &str = r#"
UPDATE settings SET value='38' WHERE key='toasty_schema_version';
ALTER TABLE projects DROP COLUMN max_concurrent_reviews;
ALTER TABLE projects DROP COLUMN current_reviewer_agent_ids_json;
ALTER TABLE projects ADD COLUMN current_reviewer_agent_id TEXT;
INSERT INTO settings VALUES('fixture_account','{"token_ref":"fixture-only"}');
INSERT INTO tasks(id,title,status,planner_agent_id,created_at,updated_at,plan_status,plan_version)
 VALUES('task','保留计划','executing','agent','2026-01-01','2026-01-01','approved',3);
INSERT INTO projects(id,name,status,owner,repo,repository_full_name,repository_id,installation_id,
 installation_account,branch,docker_image,clone_status,maintainer_agent_id,created_at,updated_at,
 auto_review_enabled,review_status)
 VALUES('project','仓库','ready','owner','repo','owner/repo',42,0,'owner','main','fixture:image',
 'ready','agent','2026-01-01','2026-01-01',1,'running');
INSERT INTO agents(id,name,resource_state,container_id,docker_image,provider_id,provider_name,
 model,created_at,updated_at) VALUES('agent','旧身份','ready','protected-container','fixture:image',
 'provider','Provider','model','2026-01-01','2026-01-01');
INSERT INTO project_review_jobs(id,project_id,pr,head_sha,source,reason,status,attempt_count,
 max_attempts,submission_intent_json,created_at,updated_at)
 VALUES('pending','project',42,'head','poll','旧提交待对账','submission_pending',1,3,
 '{"intent":"must-survive"}','2026-01-01','2026-01-01');
INSERT INTO project_review_jobs(id,project_id,pr,head_sha,source,reason,status,attempt_count,
 max_attempts,submission_intent_json,submission_receipt_json,created_at,updated_at,finished_at)
 VALUES('done','project',43,'head2','poll','已完成','succeeded',1,3,
 '{"intent":"done"}','{"receipt":"never-resubmit"}','2026-01-01','2026-01-01','2026-01-02');
INSERT INTO project_review_runs(id,project_id,attempt_index,started_at,finished_at,status,
 outcome,review_event,summary,usage_json,history_json,history_status)
 VALUES('done-run','project',1,'2026-01-01','2026-01-02','succeeded','review_submitted',
 'approve','旧结论','{"total_tokens":123}','{"original":"history"}','available');
INSERT INTO project_review_runs(id,project_id,attempt_index,started_at,status,usage_json,history_status)
 VALUES('live-run','project',1,'2026-01-01','running','{}','available');
INSERT INTO project_review_cleanup_tasks(id,job_id,project_id,resource_kind,resource_id,status,
 attempt_count,created_at,updated_at) VALUES('cleanup','done','project','reviewer_agent',
 'protected-container','pending',0,'2026-01-01','2026-01-01');
INSERT INTO project_review_ci_watches(id,project_id,pr,head_sha,reason,next_check_at,created_at,updated_at)
 VALUES('watch','project',42,'head','CI','2026-01-01','2026-01-01','2026-01-01');
"#;

async fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let writer = root.path().join("writer");
    fs::create_dir(&writer).unwrap();
    let store = mai_store::MaiStore::open_in_data_dir(&writer)
        .await
        .unwrap();
    drop(store);
    let connection = Connection::open(writer.join("mai-team.sqlite3")).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    connection.execute_batch(ROWS).unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    // 模拟已完成的一致快照；已提交行只在 WAL 内，迁移不打开这个源库。
    for suffix in ["", "-wal", "-shm"] {
        fs::copy(
            writer.join(format!("mai-team.sqlite3{suffix}")),
            source.join(format!("mai-team.sqlite3{suffix}")),
        )
        .unwrap();
    }
    drop(connection);
    fs::write(
        source.join("config.toml"),
        "schema_version = 10\nfixture = 'secret-sentinel'\n",
    )
    .unwrap();
    fs::create_dir_all(source.join("sessions/old/resources/empty")).unwrap();
    fs::write(
        source.join("sessions/old/resources/raw"),
        b"\0\xfforiginal resource",
    )
    .unwrap();
    let session = Connection::open(source.join("sessions/old/history.sqlite")).unwrap();
    session
        .execute_batch(
            "PRAGMA user_version=12; CREATE TABLE history(value BLOB);
        INSERT INTO history VALUES(x'00ff1234');",
        )
        .unwrap();
    drop(session);
    let target = root.path().join("target");
    (root, source, target)
}

fn convert(source: &Path, destination: &Path) -> Result<()> {
    assert!(fs::read_to_string(source)?.contains("secret-sentinel"));
    archive_files::private_file(destination)?;
    fs::write(
        destination,
        "schema_version = 11\nfixture = 'converted-sentinel'\n",
    )?;
    Ok(())
}

fn row(connection: &Connection, sql: &str) -> Vec<rusqlite::types::Value> {
    let mut statement = connection.prepare(sql).unwrap();
    let columns = statement.column_count();
    statement
        .query_row([], |row| {
            (0..columns).map(|column| row.get(column)).collect()
        })
        .unwrap()
}

fn text(value: &str) -> rusqlite::types::Value {
    rusqlite::types::Value::Text(value.into())
}

#[tokio::test]
async fn publishes_consistent_product_copy_and_protects_every_original() {
    let (_root, source, target) = fixture().await;
    let before = archive_files::inventory(&source).unwrap();
    let manifest = migrate_any_agent_data(
        &source,
        &target,
        MigrationSourceState::ConsistentSnapshot,
        convert,
    )
    .unwrap();
    assert_eq!(archive_files::inventory(&source).unwrap(), before);
    assert!(!source.join(".mai-server.lock").exists());
    assert!(!target.join("sessions").exists());
    assert_eq!(manifest.source_files, before);
    assert_eq!(
        manifest.product.paused_auto_review_projects,
        vec!["project".to_string()]
    );
    assert_eq!(verify_any_agent_target(&target).unwrap(), manifest);
    let again = migrate_any_agent_data(
        &source,
        &target,
        MigrationSourceState::ConsistentSnapshot,
        |_, _| panic!("重复执行不应再次转换配置"),
    )
    .unwrap();
    assert_eq!(again, manifest);
    assert_eq!(
        (
            manifest.product.cancelled_tasks,
            manifest.product.cancelled_review_jobs,
            manifest.product.interrupted_review_runs,
            manifest.product.pending_submission_intents
        ),
        (1, 1, 1, 1)
    );
    let product_backup = manifest
        .sqlite
        .iter()
        .find(|entry| entry.original == Path::new("mai-team.sqlite3"))
        .unwrap();
    let original = Connection::open(target.join(&product_backup.backup)).unwrap();
    let upgraded = Connection::open(target.join("mai-team.sqlite3")).unwrap();
    for sql in [
        "SELECT value FROM settings WHERE key='fixture_account'",
        "SELECT id,title,planner_agent_id,plan_status,plan_version FROM tasks",
        "SELECT id,name,owner,repo,branch,maintainer_agent_id FROM projects",
        "SELECT status,submission_intent_json,submission_receipt_json,finished_at
         FROM project_review_jobs WHERE id='done'",
        "SELECT submission_intent_json,submission_receipt_json FROM project_review_jobs WHERE id='pending'",
        "SELECT status,outcome,review_event,summary,usage_json,history_json,finished_at
         FROM project_review_runs WHERE id='done-run'",
    ] {
        assert_eq!(row(&upgraded, sql), row(&original, sql));
    }
    assert_eq!(
        row(&upgraded, "SELECT status,current_agent_id FROM tasks"),
        vec![text("cancelled"), rusqlite::types::Value::Null]
    );
    assert_eq!(
        row(&upgraded, "SELECT resource_state,container_id FROM agents"),
        vec![text("failed"), rusqlite::types::Value::Null]
    );
    assert_eq!(
        row(
            &upgraded,
            "SELECT status FROM project_review_jobs WHERE id='pending'"
        ),
        vec![text("cancelled")]
    );
    assert_eq!(
        row(&upgraded, "SELECT status FROM project_review_cleanup_tasks"),
        vec![text("cancelled")]
    );
    assert_eq!(manifest.sqlite.len(), 2);
    assert_eq!(
        fs::read(target.join("archive/original/sessions/old/resources/raw")).unwrap(),
        b"\0\xfforiginal resource"
    );
    drop(upgraded);
    drop(original);
    mai_store::MaiStore::open_in_data_dir(&target)
        .await
        .unwrap();
}

#[tokio::test]
async fn configuration_failure_keeps_source_and_retry_publishes_fresh_copy() {
    let (root, source, target) = fixture().await;
    let before = archive_files::inventory(&source).unwrap();
    let result = migrate_any_agent_data(
        &source,
        &target,
        MigrationSourceState::ConsistentSnapshot,
        |_, output| {
            fs::write(output, "partial")?;
            anyhow::bail!("注入配置失败")
        },
    );
    assert!(result.is_err());
    assert!(!target.exists());
    assert_eq!(archive_files::inventory(&source).unwrap(), before);
    let failed: Vec<_> = fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("failure.json").exists())
        .collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(
        fs::read(failed[0].join("archive/original/config.toml")).unwrap(),
        fs::read(source.join("config.toml")).unwrap()
    );
    migrate_any_agent_data(
        &source,
        &target,
        MigrationSourceState::ConsistentSnapshot,
        convert,
    )
    .unwrap();
    assert!(failed[0].join("failure.json").exists());
}

#[tokio::test]
async fn sqlite_failure_rolls_back_the_entire_product_transaction() {
    let (_root, source, target) = fixture().await;
    // 先备份 fixture，再只在产品副本注入最终版本写入失败。
    archive_files::private_directory(&target).unwrap();
    let files = archive_files::inventory(&source).unwrap();
    archive_files::private_directory(&target.join("archive")).unwrap();
    archive_files::copy_tree(&source, &target.join("archive/original"), &files).unwrap();
    let sqlite = archive_sqlite::backup_databases(&target, &files).unwrap();
    let product = sqlite
        .iter()
        .find(|entry| entry.original == Path::new("mai-team.sqlite3"))
        .unwrap();
    let copy = target.join("copy.sqlite3");
    archive_files::copy_file(&target.join(&product.backup), &copy).unwrap();
    let connection = Connection::open(&copy).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_upgrade BEFORE UPDATE ON settings
        WHEN NEW.value='39' BEGIN SELECT RAISE(ABORT,'注入事务失败'); END;",
        )
        .unwrap();
    assert!(migrate_any_agent_product_copy(&copy, "fixture-archive").is_err());
    assert_eq!(
        row(
            &connection,
            "SELECT value FROM settings WHERE key='toasty_schema_version'"
        ),
        vec![text("38")]
    );
    assert_eq!(
        row(&connection, "SELECT status FROM tasks"),
        vec![text("executing")]
    );
    assert_eq!(
        row(
            &connection,
            "SELECT resource_state,container_id FROM agents"
        ),
        vec![text("ready"), text("protected-container")]
    );
    assert_eq!(
        row(
            &connection,
            "SELECT COUNT(*) FROM settings WHERE key='any_agent_archive_id'"
        ),
        vec![0_i64.into()]
    );
}

#[tokio::test]
async fn source_changes_or_target_tampering_are_rejected() {
    let (_root, source, target) = fixture().await;
    assert!(
        migrate_any_agent_data(
            &source,
            &target,
            MigrationSourceState::ConsistentSnapshot,
            |input, output| {
                convert(input, output)?;
                fs::write(source.join("external-change"), b"changed")?;
                Ok(())
            },
        )
        .is_err()
    );
    assert!(!target.exists());
    migrate_any_agent_data(
        &source,
        &target,
        MigrationSourceState::ConsistentSnapshot,
        convert,
    )
    .unwrap();
    fs::write(
        target.join("config.toml"),
        "schema_version=11\nchanged=true",
    )
    .unwrap();
    assert!(verify_any_agent_target(&target).is_err());
    assert!(
        migrate_any_agent_data(
            &source,
            &target,
            MigrationSourceState::ConsistentSnapshot,
            convert,
        )
        .is_err()
    );
}

#[tokio::test]
async fn damaged_sessions_fail_before_publication() {
    let (_root, source, target) = fixture().await;
    fs::write(source.join("sessions/old/history.sqlite"), b"broken").unwrap();
    let before = archive_files::inventory(&source).unwrap();
    assert!(
        migrate_any_agent_data(
            &source,
            &target,
            MigrationSourceState::ConsistentSnapshot,
            convert,
        )
        .is_err()
    );
    assert!(!target.exists());
    assert_eq!(archive_files::inventory(&source).unwrap(), before);
}

#[tokio::test]
async fn publication_never_replaces_even_an_empty_existing_directory() {
    let (_root, source, target) = fixture().await;
    assert!(
        migrate_any_agent_data(
            &source,
            &target,
            MigrationSourceState::ConsistentSnapshot,
            |input, output| {
                convert(input, output)?;
                fs::create_dir(&target)?;
                Ok(())
            },
        )
        .is_err()
    );
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn links_nested_targets_and_live_source_leases_are_rejected() {
    let (_root, source, target) = fixture().await;
    assert!(
        migrate_any_agent_data(
            &source,
            &source.join("nested"),
            MigrationSourceState::Stopped,
            convert,
        )
        .is_err()
    );
    let lease = super::super::DataDirectoryLease::acquire(&source).unwrap();
    assert!(
        migrate_any_agent_data(&source, &target, MigrationSourceState::Stopped, convert,).is_err()
    );
    drop(lease);
    std::os::unix::fs::symlink("/not-read", source.join("link")).unwrap();
    assert!(
        migrate_any_agent_data(&source, &target, MigrationSourceState::Stopped, convert,).is_err()
    );
    assert!(!target.exists());
}
