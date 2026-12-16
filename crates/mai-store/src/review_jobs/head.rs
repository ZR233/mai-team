use super::*;

/// 扫描可能持续数分钟。以读取 GitHub 前的时间为界，防止延迟响应覆盖后来已接收的提交。
pub(super) fn newer_head_exists(
    connection: &Connection,
    project_id: ProjectId,
    pr: u64,
    head: &str,
    observed: DateTime<Utc>,
) -> Result<bool> {
    let newer = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_review_ci_watches
          WHERE project_id=?1 AND pr=?2 AND head_sha<>?3 AND created_at>?4
          UNION ALL SELECT 1 FROM project_review_jobs
          WHERE project_id=?1 AND pr=?2 AND head_sha<>?3 AND created_at>?4)",
        params![
            project_id.to_string(),
            u64_to_i64(pr),
            head,
            observed.to_rfc3339()
        ],
        |row| row.get(0),
    )?;
    Ok(newer)
}

/// 新提交与旧任务在同一个写事务内交接。运行中的租约由现有心跳和归档流程排空。
pub(crate) fn accept_pending_head(
    connection: &Connection,
    project_id: ProjectId,
    pr: u64,
    head: &str,
    observed: DateTime<Utc>,
    at: DateTime<Utc>,
) -> Result<bool> {
    if newer_head_exists(connection, project_id, pr, head, observed)? {
        return Ok(false);
    }
    if let Some(existing) = load_active_job(connection, project_id, pr)?
        && existing.head_sha != head
    {
        supersede_job(connection, &existing, at)?;
    }
    Ok(true)
}

pub(super) fn supersede_job(
    connection: &Connection,
    existing: &ProjectReviewJobRecord,
    at: DateTime<Utc>,
) -> Result<()> {
    connection.execute(
            "UPDATE project_review_jobs SET status = 'superseded', finished_at = ?1,
             next_attempt_at=CASE WHEN submission_intent_json IS NOT NULL AND submission_receipt_json IS NULL THEN ?1 END,
             updated_at = ?1 WHERE id = ?2",
            params![at.to_rfc3339(), existing.id],
        )?;
    ensure_project_review_cleanup_tasks(connection, parse_uuid(&existing.id)?, at)?;
    Ok(())
}
