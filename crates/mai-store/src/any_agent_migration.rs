//! any-agent 升级只处理编排器创建的一致副本，绝不负责打开源数据目录。

use crate::{Result, StoreError};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

/// 产品副本的迁移收据；不包含账号、配置或提交内容。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnyAgentProductMigration {
    pub schema_before: String,
    pub schema_after: String,
    pub archive_id: String,
    pub table_rows: BTreeMap<String, u64>,
    pub cancelled_tasks: usize,
    pub cancelled_review_jobs: usize,
    pub interrupted_review_runs: usize,
    pub pending_submission_intents: u64,
    pub paused_auto_review_projects: Vec<String>,
}

/// 将私有 schema 38 一致副本升级到 39。
///
/// 调用方必须先用 SQLite backup 创建副本并保护原件归档。该函数只接受已存在的文件，
/// 在一个事务内停止旧执行及资源回收，不发送提交，也不修改任何 intent/receipt 内容。
pub fn migrate_any_agent_product_copy(
    copy: &Path,
    archive_id: &str,
) -> Result<AnyAgentProductMigration> {
    if archive_id.is_empty() || archive_id.contains(['/', '\\']) {
        return Err(StoreError::InvalidConfig(
            "归档 ID 必须是单个非空名称".into(),
        ));
    }
    let mut connection = Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=DELETE;")?;
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Exclusive)?;
    let schema: String = tx.query_row(
        "SELECT value FROM settings WHERE key='toasty_schema_version'",
        [],
        |row| row.get(0),
    )?;
    if schema != "38" {
        return Err(StoreError::InvalidConfig(format!(
            "any-agent 副本升级只接受 schema 38，当前为 {schema}"
        )));
    }
    check_integrity(&tx)?;
    let before = table_rows(&tx)?;
    let timestamp = chrono::Utc::now().to_rfc3339();
    let reason = "any-agent 升级：旧执行已停止；原件及资源身份见受保护归档";
    // 将用户原先启用的开关一并交付，部署负责人可以在完成对账后显式恢复。
    let paused_auto_review_projects = tx
        .prepare("SELECT id FROM projects WHERE auto_review_enabled<>0 ORDER BY id")?
        .query_map([], |row| row.get(0))?
        .collect::<std::result::Result<Vec<String>, _>>()?;
    let cancelled_tasks = tx.execute(
        "UPDATE tasks SET status='cancelled', current_agent_id=NULL, last_error=?1,
         updated_at=?2 WHERE status IN ('planning','awaiting_approval','executing','reviewing')",
        params![reason, timestamp],
    )?;
    let cancelled_review_jobs = tx.execute(
        "UPDATE project_review_jobs SET status='cancelled', next_attempt_at=NULL,
         lease_owner=NULL, lease_expires_at=NULL, finished_at=?1, updated_at=?1
         WHERE status IN ('queued','preparing','running','retry_waiting',
                          'submission_pending','reconciling')",
        [&timestamp],
    )?;
    let interrupted_review_runs = tx.execute(
        "UPDATE project_review_runs SET status='interrupted', finished_at=?1, error=?2
         WHERE status IN ('syncing','running')",
        params![timestamp, reason],
    )?;
    // 沿用产品现有的归档指示形状；终态结果、用量与提交回执不变。
    tx.execute(
        "UPDATE project_review_runs SET history_status='pl_v2_archived',
         history_archive_id=?1, history_archived_at=?2
         WHERE history_status='available'",
        params![archive_id, timestamp],
    )?;
    tx.execute(
        "UPDATE projects SET auto_review_enabled=0, review_status='disabled',
         current_reviewer_agent_id=NULL, next_review_at=NULL",
        [],
    )?;
    tx.execute(
        "UPDATE agents SET resource_state='failed', resource_error=?1, container_id=NULL",
        [reason],
    )?;
    // 旧回收队列和物理绑定不能在新执行环境中继续执行；原件仍完整存在于归档。
    tx.execute(
        "UPDATE project_review_cleanup_tasks SET status='cancelled', next_attempt_at=NULL,
         lease_owner=NULL, lease_expires_at=NULL, last_error=?1, finished_at=?2, updated_at=?2
         WHERE status IN ('pending','running','retry_waiting')",
        params![reason, timestamp],
    )?;
    tx.execute("DELETE FROM project_review_ci_watches", [])?;
    tx.execute("DELETE FROM agent_reference_bindings", [])?;
    tx.execute(
        "UPDATE reference_apply_operations SET phase='superseded', updated_at=?1
         WHERE phase NOT IN ('succeeded','failed','superseded')",
        [&timestamp],
    )?;
    let pending_submission_intents: i64 = tx.query_row(
        "SELECT COUNT(*) FROM project_review_jobs
         WHERE submission_intent_json IS NOT NULL AND submission_receipt_json IS NULL",
        [],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO settings(key,value) VALUES('any_agent_archive_id',?1)",
        [archive_id],
    )?;
    tx.execute(
        "UPDATE settings SET value='39' WHERE key='toasty_schema_version'",
        [],
    )?;
    let after = table_rows(&tx)?;
    for (table, rows) in &before {
        let expected = match table.as_str() {
            "settings" => rows + 1,
            "project_review_ci_watches" | "agent_reference_bindings" => 0,
            _ => *rows,
        };
        if after.get(table) != Some(&expected) {
            return Err(StoreError::DataIntegrity(format!(
                "迁移改变了 {table} 行数"
            )));
        }
    }
    check_integrity(&tx)?;
    tx.commit()?;
    drop(connection);
    std::fs::File::open(copy)?.sync_all()?;
    Ok(AnyAgentProductMigration {
        schema_before: schema,
        schema_after: "39".into(),
        archive_id: archive_id.into(),
        table_rows: after,
        cancelled_tasks,
        cancelled_review_jobs,
        interrupted_review_runs,
        pending_submission_intents: u64::try_from(pending_submission_intents)
            .map_err(|error| StoreError::DataIntegrity(error.to_string()))?,
        paused_auto_review_projects,
    })
}

fn table_rows(connection: &Connection) -> Result<BTreeMap<String, u64>> {
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'
         ORDER BY name",
    )?;
    let mut counts = BTreeMap::new();
    for name in statement.query_map([], |row| row.get::<_, String>(0))? {
        let name = name?;
        let escaped = name.replace('"', "\"\"");
        let count: i64 =
            connection.query_row(&format!("SELECT COUNT(*) FROM \"{escaped}\""), [], |row| {
                row.get(0)
            })?;
        counts.insert(
            name,
            u64::try_from(count).map_err(|error| StoreError::DataIntegrity(error.to_string()))?,
        );
    }
    Ok(counts)
}

fn check_integrity(connection: &Connection) -> Result<()> {
    let integrity: String = connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    let foreign_keys: i64 =
        connection.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    if integrity != "ok" || foreign_keys != 0 {
        return Err(StoreError::DataIntegrity(format!(
            "完整性检查：{integrity}；外键异常：{foreign_keys}"
        )));
    }
    Ok(())
}
