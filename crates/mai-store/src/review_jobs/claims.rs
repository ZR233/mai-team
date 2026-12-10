use super::*;

pub(super) fn claim_due_job_on_path(
    path: &Path,
    project_id: ProjectId,
    owner: &str,
    now: DateTime<Utc>,
    lease_expires_at: DateTime<Utc>,
) -> Result<Option<ProjectReviewJobSummary>> {
    let mut connection = open_review_job_connection(path)?;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // 旧 Job 的悬空 reviewer 不能作为排他保留项阻挡其他任务。
    detach_missing_reviewers(&transaction, project_id, &now.to_rfc3339())?;
    let candidate_id = transaction
        .query_row(
            "SELECT candidate.id FROM project_review_jobs AS candidate \
             WHERE candidate.project_id = ?1 \
             AND candidate.active_run_id IS NULL
             AND (candidate.status IN ('queued','retry_waiting','reconciling')
                  OR (candidate.status IN ('cancelled','superseded') AND candidate.next_attempt_at IS NOT NULL
                      AND candidate.submission_intent_json IS NOT NULL AND candidate.submission_receipt_json IS NULL)) \
             AND (candidate.next_attempt_at IS NULL OR julianday(candidate.next_attempt_at) <= julianday(?2)) \
             AND (candidate.lease_expires_at IS NULL OR julianday(candidate.lease_expires_at) <= julianday(?2)) \
             AND EXISTS (SELECT 1 FROM projects project WHERE project.id = ?1
                 AND project.status = 'ready' AND project.clone_status = 'ready'
                 AND (project.auto_review_enabled OR candidate.source = 'manual'
                      OR candidate.submission_intent_json IS NOT NULL)
                 AND project.max_concurrent_reviews > (
                     SELECT COUNT(*) FROM project_review_jobs AS leased
                     WHERE leased.project_id = ?1 AND leased.lease_owner IS NOT NULL
                       AND julianday(leased.lease_expires_at) > julianday(?2)
                 ))
             AND NOT EXISTS (SELECT 1 FROM project_review_jobs AS active_lease
                 WHERE active_lease.project_id = ?1 AND active_lease.pr = candidate.pr
                 AND active_lease.id <> candidate.id
                 AND (active_lease.active_run_id IS NOT NULL OR
                      (active_lease.lease_owner IS NOT NULL
                       AND julianday(active_lease.lease_expires_at) > julianday(?2))))
             ORDER BY CASE candidate.status
                 WHEN 'reconciling' THEN 0 WHEN 'retry_waiting' THEN 1 ELSE 2 END, \
                 julianday(COALESCE(candidate.next_attempt_at, candidate.created_at)) ASC, \
                 candidate.created_at ASC, candidate.id ASC LIMIT 1",
            params![project_id.to_string(), now.to_rfc3339()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(candidate_id) = candidate_id else {
        transaction.commit()?;
        return Ok(None);
    };
    let existing = load_job(&transaction, parse_uuid(&candidate_id)?)?
        .ok_or_else(|| StoreError::InvalidConfig("claimed review job vanished".to_string()))?;
    let terminal = matches!(existing.status.as_str(), "cancelled" | "superseded");
    let next_status = if terminal {
        existing.status
    } else if existing.submission_intent_json.is_some() {
        ProjectReviewJobStatus::Reconciling.to_string()
    } else {
        ProjectReviewJobStatus::Preparing.to_string()
    };
    transaction.execute(
        "UPDATE project_review_jobs SET status=?1, next_attempt_at=CASE WHEN ?6 THEN next_attempt_at END,
         lease_owner=?2, lease_expires_at=?3, updated_at=?4 WHERE id=?5",
        params![next_status, owner, lease_expires_at.to_rfc3339(), now.to_rfc3339(), candidate_id, terminal],
    )?;
    let job = load_job(&transaction, parse_uuid(&candidate_id)?)?
        .ok_or_else(|| StoreError::InvalidConfig("claimed review job vanished".to_string()))?
        .into_summary()?;
    transaction.commit()?;
    Ok(Some(job))
}
