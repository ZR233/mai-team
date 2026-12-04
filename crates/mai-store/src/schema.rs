use crate::records::*;
use crate::*;
use rusqlite::{Connection, OptionalExtension, params};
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
pub(crate) const SCHEMA_VERSION: &str = "39";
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

/// 只读取 schema 标记；生产运行期不得在这里执行任何迁移或修复。
pub(crate) fn database_schema_version(path: &Path) -> Result<Option<String>> {
    let connection = Connection::open(path)?;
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

/// 为 schema 39 增加兼容的可空列；不重写旧记录或放行其他 schema 版本。
pub(crate) fn ensure_review_run_input_column(path: &Path) -> Result<()> {
    let mut connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(SQLITE_POOL_WAIT_TIMEOUT_SECS))?;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let exists: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('project_review_runs') WHERE name = 'input_id')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        transaction.execute(
            "ALTER TABLE project_review_runs ADD COLUMN input_id TEXT",
            [],
        )?;
    }
    transaction.commit()?;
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
