use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::records::{ProjectReviewJobRecord, ProjectReviewRunSummaryRecord};
use crate::*;

pub(super) const PROJECT_REVIEW_JOB_COLUMNS: &str = "id, project_id, pr, head_sha, source, delivery_id, reason, status, \
     attempt_count, max_attempts, first_retryable_failure_at, next_attempt_at, \
     reviewer_agent_id, active_run_id, lease_owner, lease_expires_at, failure_json, \
     environment_warning_json, skip_reason, submission_intent_json, submission_receipt_json, \
     created_at, updated_at, finished_at";
const ACTIVE_JOB_STATUSES: [&str; 6] = [
    "queued",
    "preparing",
    "running",
    "retry_waiting",
    "submission_pending",
    "reconciling",
];

pub(super) fn load_job(
    connection: &Connection,
    job_id: Uuid,
) -> Result<Option<ProjectReviewJobRecord>> {
    let sql = format!("SELECT {PROJECT_REVIEW_JOB_COLUMNS} FROM project_review_jobs WHERE id = ?1");
    Ok(connection
        .query_row(&sql, params![job_id.to_string()], project_review_job_record)
        .optional()?)
}

pub(super) fn load_job_by_delivery(
    connection: &Connection,
    project_id: ProjectId,
    pr: u64,
    delivery_id: &str,
) -> Result<Option<ProjectReviewJobRecord>> {
    let sql = format!(
        "SELECT {PROJECT_REVIEW_JOB_COLUMNS} FROM project_review_jobs \
         WHERE project_id = ?1 AND pr = ?2 AND delivery_id = ?3 LIMIT 1"
    );
    Ok(connection
        .query_row(
            &sql,
            params![project_id.to_string(), u64_to_i64(pr), delivery_id],
            project_review_job_record,
        )
        .optional()?)
}

pub(super) fn load_active_job(
    connection: &Connection,
    project_id: ProjectId,
    pr: u64,
) -> Result<Option<ProjectReviewJobRecord>> {
    let placeholders = ACTIVE_JOB_STATUSES
        .map(|status| format!("'{status}'"))
        .join(",");
    let sql = format!(
        "SELECT {PROJECT_REVIEW_JOB_COLUMNS} FROM project_review_jobs \
         WHERE project_id = ?1 AND pr = ?2 AND status IN ({placeholders}) \
         ORDER BY created_at DESC LIMIT 1"
    );
    Ok(connection
        .query_row(
            &sql,
            params![project_id.to_string(), u64_to_i64(pr)],
            project_review_job_record,
        )
        .optional()?)
}

pub(super) fn load_first_active_job(
    connection: &Connection,
    project_id: ProjectId,
) -> Result<Option<ProjectReviewJobRecord>> {
    let placeholders = ACTIVE_JOB_STATUSES
        .map(|status| format!("'{status}'"))
        .join(",");
    let sql = format!(
        "SELECT {PROJECT_REVIEW_JOB_COLUMNS} FROM project_review_jobs \
         WHERE project_id = ?1 AND status IN ({placeholders}) \
         ORDER BY CASE status \
             WHEN 'reconciling' THEN 0 \
             WHEN 'submission_pending' THEN 1 \
             WHEN 'running' THEN 2 \
             WHEN 'preparing' THEN 3 \
             WHEN 'queued' THEN 4 \
             WHEN 'retry_waiting' THEN 5 \
             ELSE 6 END, created_at ASC LIMIT 1"
    );
    Ok(connection
        .query_row(
            &sql,
            params![project_id.to_string()],
            project_review_job_record,
        )
        .optional()?)
}

pub(super) fn load_first_reviewer_owned_active_job(
    connection: &Connection,
    project_id: ProjectId,
) -> Result<Option<ProjectReviewJobRecord>> {
    let placeholders = ACTIVE_JOB_STATUSES
        .map(|status| format!("'{status}'"))
        .join(",");
    let sql = format!(
        "SELECT {PROJECT_REVIEW_JOB_COLUMNS} FROM project_review_jobs \
         WHERE project_id = ?1 AND reviewer_agent_id IS NOT NULL \
             AND status IN ({placeholders}) \
         ORDER BY CASE status \
             WHEN 'reconciling' THEN 0 \
             WHEN 'submission_pending' THEN 1 \
             WHEN 'running' THEN 2 \
             WHEN 'preparing' THEN 3 \
             WHEN 'queued' THEN 4 \
             WHEN 'retry_waiting' THEN 5 \
             ELSE 6 END, created_at ASC LIMIT 1"
    );
    Ok(connection
        .query_row(
            &sql,
            params![project_id.to_string()],
            project_review_job_record,
        )
        .optional()?)
}

/// 旧版本可能留下已经不存在的 reviewer。只修复本项目无有效租约的活动任务，
/// 不清除历史 Run 的身份，不写提交意图或回执，也不推进任务状态。
pub(super) fn detach_missing_reviewers(
    connection: &Connection,
    project_id: ProjectId,
    now: &str,
) -> Result<()> {
    connection.execute(
        "UPDATE project_review_jobs AS job SET reviewer_agent_id = NULL
         WHERE project_id = ?1 AND reviewer_agent_id IS NOT NULL
           AND (lease_expires_at IS NULL OR lease_expires_at <= ?2)
           AND status IN ('queued','preparing','running','retry_waiting','submission_pending','reconciling')
           AND NOT EXISTS (SELECT 1 FROM agents WHERE id = job.reviewer_agent_id)",
        params![project_id.to_string(), now],
    )?;
    Ok(())
}

/// reviewer 的 Job 归属与 Agent 删除在同一事务移除；Run 保留用于计费和历史。
pub(crate) fn detach_deleted_reviewer(connection: &Connection, reviewer_id: &str) -> Result<()> {
    connection.execute(
        "UPDATE project_review_jobs SET reviewer_agent_id = NULL WHERE reviewer_agent_id = ?1
         AND status IN ('queued','preparing','running','retry_waiting','submission_pending','reconciling')",
        [reviewer_id],
    )?;
    Ok(())
}

pub(super) fn project_review_job_record(row: &Row<'_>) -> rusqlite::Result<ProjectReviewJobRecord> {
    Ok(ProjectReviewJobRecord {
        id: row.get(0)?,
        project_id: row.get(1)?,
        pr: row.get(2)?,
        head_sha: row.get(3)?,
        source: row.get(4)?,
        delivery_id: row.get(5)?,
        reason: row.get(6)?,
        status: row.get(7)?,
        attempt_count: row.get(8)?,
        max_attempts: row.get(9)?,
        first_retryable_failure_at: row.get(10)?,
        next_attempt_at: row.get(11)?,
        reviewer_agent_id: row.get(12)?,
        active_run_id: row.get(13)?,
        lease_owner: row.get(14)?,
        lease_expires_at: row.get(15)?,
        failure_json: row.get(16)?,
        environment_warning_json: row.get(17)?,
        skip_reason: row.get(18)?,
        submission_intent_json: row.get(19)?,
        submission_receipt_json: row.get(20)?,
        created_at: row.get(21)?,
        updated_at: row.get(22)?,
        finished_at: row.get(23)?,
    })
}

pub(crate) fn project_review_run_summary_record(
    row: &Row<'_>,
) -> rusqlite::Result<ProjectReviewRunSummaryRecord> {
    Ok(ProjectReviewRunSummaryRecord {
        id: row.get(0)?,
        project_id: row.get(1)?,
        job_id: row.get(2)?,
        attempt_index: row.get(3)?,
        reviewer_agent_id: row.get(4)?,
        turn_id: row.get(5)?,
        started_at: row.get(6)?,
        finished_at: row.get(7)?,
        status: row.get(8)?,
        outcome: row.get(9)?,
        review_event: row.get(10)?,
        pr: row.get(11)?,
        summary: row.get(12)?,
        error: row.get(13)?,
        failure_json: row.get(14)?,
        usage_json: row.get(15)?,
        history_status: row.get(16)?,
        history_archive_id: row.get(17)?,
        history_archived_at: row.get(18)?,
        input_id: row.get(19)?,
    })
}

pub(crate) fn open_review_job_connection(path: &Path) -> Result<Connection> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(
        super::REVIEW_JOB_SQLITE_BUSY_TIMEOUT_SECS,
    ))?;
    Ok(connection)
}
