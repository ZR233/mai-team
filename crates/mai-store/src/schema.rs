use crate::records::*;
use crate::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::time::Duration;
use toasty_driver_sqlite::Sqlite;

pub(crate) const SETTING_SCHEMA_VERSION: &str = "toasty_schema_version";
// 旧数据不保留：mai-store 只持久化 mai 产品数据。移除旧 pl-core Thread runtime
// canonical document、Turn/Item/Notification、runtime/trace event 与 submission 表后，
// schema 直接升级为新的单一版本，不提供旧 runtime 数据的兼容或迁移路径。
// 版本 34 起 `agents` 增加 `review_run_id`：Review Thread 的产品身份必须随 Agent 持久化，
// 加载时只读取该列，不回退为普通项目 Agent。版本 35 起增加 `profile_id` 和
// `workspace_json`：创建时冻结的 Profile 与 workspace assignment 都是产品事实，不随当前
// 配置或 memory 重建。工作区使用 Mai 的冻结收据 JSON 形状，延续版本 35 已保存的字段。
// 版本 36 记录产品 Agent 删除时间，供 PL 会话历史到期清理；不复制 PL 内容。
// 版本 37 用完整 JSON 保存 Review Run 的 PL 用量投影，避免旧计数字段丢失成本与时间。
// 版本 39 为 any-agent 执行边界；旧活动执行只能经离线副本升级停止并归档。
// 版本 40 要求受理 input_id 与执行 turn_id 分开；旧记录保持原值。
// 版本 41 将执行并发数存到项目，Reviewer 以 Job 集合投影。
pub(crate) const SCHEMA_VERSION: &str = "41";
pub(crate) const UPGRADABLE_SCHEMA_VERSION: &str = "40";
const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";
const SQLITE_POOL_MAX_SIZE: usize = 4;
const SQLITE_POOL_WAIT_TIMEOUT_SECS: u64 = 30;

pub(crate) async fn build_db(path: &Path) -> Result<Db> {
    configure_sqlite_file(path)?;
    let mut builder = Db::builder();
    builder.models(toasty::models!(
        McpServerRecord,
        SettingRecord,
        ProjectRecordRow,
        TaskRecordRow,
        TaskReviewRecord,
        ProjectReviewRunRecord,
        ProjectReviewJobRecord,
        ProjectPullRequestStateRecord,
        ProjectReviewCiWatchRecord,
        ProjectReviewCleanupTaskRecord,
        PlanHistoryRecord,
        AgentRecordRow,
        RetiredAgentSessionRecord,
        MaiProductEventRecord,
        AgentLogRecord,
        ToolTraceRecord,
    ));
    builder.max_pool_size(SQLITE_POOL_MAX_SIZE);
    builder.pool_wait_timeout(Some(Duration::from_secs(SQLITE_POOL_WAIT_TIMEOUT_SECS)));
    Ok(builder.build(Sqlite::open(path)).await?)
}

fn configure_sqlite_file(path: &Path) -> Result<()> {
    let connection = Connection::open(path)?;
    let journal_mode: String =
        connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        connection.pragma_update(None, "journal_mode", "WAL")?;
    }
    Ok(())
}

fn schema_version(connection: &Connection) -> Result<Option<String>> {
    connection
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![SETTING_SCHEMA_VERSION],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(Into::into)
}

pub(crate) fn has_sqlite_header(path: &Path) -> Result<bool> {
    let mut header = [0_u8; 16];
    let bytes_read = std::io::Read::read(&mut std::fs::File::open(path)?, &mut header)?;
    Ok(bytes_read == SQLITE_HEADER.len() && header.as_slice() == SQLITE_HEADER)
}

/// 打开非空库前只接受当前版本，或在一个事务中升级已知旧版本。
pub(crate) fn prepare_existing_schema(path: &Path) -> Result<()> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version = schema_version(&db).map_err(|error| {
        StoreError::InvalidConfig(format!(
            "无法读取数据库 `{}` 的 schema 版本: {error}",
            path.display()
        ))
    })?;
    match version.as_deref() {
        Some(SCHEMA_VERSION) => require_review_run_identity_columns(&db),
        Some("39" | UPGRADABLE_SCHEMA_VERSION) => {
            drop(db);
            upgrade_review_schema(path)
        }
        version => Err(StoreError::InvalidConfig(format!(
            "数据库 schema 为 {}，mai-server 仅支持 {SCHEMA_VERSION}，仅 39 / {UPGRADABLE_SCHEMA_VERSION} 可直接升级；请保留原数据目录",
            version.unwrap_or("未标记")
        ))),
    }
}

fn upgrade_review_schema(path: &Path) -> Result<()> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(SQLITE_POOL_WAIT_TIMEOUT_SECS))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = schema_version(&tx)?;
    match previous.as_deref() {
        // 另一个打开者先提交了升级；只检查已完成的结构。
        Some(SCHEMA_VERSION) => return require_review_run_identity_columns(&tx),
        Some("39" | UPGRADABLE_SCHEMA_VERSION) => {}
        version => {
            return Err(StoreError::InvalidConfig(format!(
                "升级前 schema 发生变化：{}",
                version.unwrap_or("未标记")
            )));
        }
    }
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo('project_review_runs') WHERE name = 'input_id')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        tx.execute(
            "ALTER TABLE project_review_runs ADD COLUMN input_id TEXT",
            [],
        )?;
    }
    require_review_run_identity_columns(&tx)?;
    upgrade_project_review_columns(&tx)?;
    let changed = tx.execute(
        "UPDATE settings SET value = ?1 WHERE key = ?2 AND value = ?3",
        params![SCHEMA_VERSION, SETTING_SCHEMA_VERSION, previous],
    )?;
    if changed != 1 {
        return Err(StoreError::InvalidConfig(
            "未能原子提交产品库 schema 41".into(),
        ));
    }
    tx.commit()?;
    Ok(())
}

fn upgrade_project_review_columns(tx: &Connection) -> Result<()> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo('projects') WHERE name = 'max_concurrent_reviews')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        tx.execute_batch(
            "ALTER TABLE projects ADD COLUMN max_concurrent_reviews INTEGER NOT NULL DEFAULT 1
                 CHECK (typeof(max_concurrent_reviews)='integer' AND max_concurrent_reviews BETWEEN 1 AND 16);
             ALTER TABLE projects ADD COLUMN current_reviewer_agent_ids_json TEXT NOT NULL DEFAULT '[]';
             UPDATE projects SET current_reviewer_agent_ids_json = COALESCE((
                 SELECT json_group_array(reviewer_agent_id) FROM (
                     SELECT DISTINCT job.reviewer_agent_id FROM project_review_jobs job
                     JOIN agents ON agents.id = job.reviewer_agent_id
                     WHERE job.project_id = projects.id
                       AND job.status IN ('queued','preparing','running','retry_waiting','submission_pending','reconciling')
                     ORDER BY job.reviewer_agent_id
                 )
             ), '[]');
             ALTER TABLE projects DROP COLUMN current_reviewer_agent_id;",
        )?;
    }
    Ok(())
}

fn require_review_run_identity_columns(db: &Connection) -> Result<()> {
    let count: u32 = db.query_row(
        "SELECT COUNT(*) FROM pragma_table_xinfo('project_review_runs')
         WHERE name IN ('input_id', 'turn_id') AND upper(type) = 'TEXT'
           AND hidden = 0 AND \"notnull\" = 0 AND pk = 0",
        [],
        |row| row.get(0),
    )?;
    if count != 2 {
        return Err(StoreError::InvalidConfig(
            "project_review_runs 必须具有普通可空 TEXT 列 input_id 和 turn_id；请保留原数据目录"
                .into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn schema_39_without_input_column_reopens_without_rewriting_legacy_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mai.sqlite3");
        let config = dir.path().join("config.toml");
        drop(
            crate::MaiStore::open_with_config_path(&path, &config)
                .await
                .unwrap(),
        );
        let project = uuid::Uuid::new_v4();
        let run = uuid::Uuid::new_v4();
        let db = Connection::open(&path).unwrap();
        db.execute(
            "UPDATE settings SET value = '39' WHERE key = ?1",
            [SETTING_SCHEMA_VERSION],
        )
        .unwrap();
        db.execute("ALTER TABLE project_review_runs DROP COLUMN input_id", [])
            .unwrap();
        db.execute(
            "INSERT INTO project_review_runs (id, project_id, attempt_index, turn_id, started_at, status, usage_json, history_status)
             VALUES (?1, ?2, 1, 'legacy-input', '2026-01-01T00:00:00Z', 'running', ?3, 'available')",
            params![run.to_string(), project.to_string(), serde_json::to_string(&mai_protocol::RuntimeUsageSnapshot::default()).unwrap()],
        ).unwrap();
        drop(db);
        let store = crate::MaiStore::open_with_config_path(&path, &config)
            .await
            .unwrap();
        assert_eq!(
            schema_version(&Connection::open(&path).unwrap())
                .unwrap()
                .as_deref(),
            Some(SCHEMA_VERSION)
        );
        let row = store
            .load_project_review_run(project, run)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                row.summary.input_id.as_deref(),
                row.summary.accepted_input_id()
            ),
            (None, Some("legacy-input"))
        );
    }
}
