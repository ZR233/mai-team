use super::*;

impl MaiStore {
    /// 加载所有非终态 Job，以及仍持有执行租约或等待清理的终态 Job，避免孤儿扫描越过清理任务的重试期限。
    pub async fn load_project_review_ownership_jobs(
        &self,
        project_id: ProjectId,
        now: DateTime<Utc>,
    ) -> Result<Vec<ProjectReviewJobSummary>> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let connection = open_review_job_connection(&path)?;
            let mut stmt = connection.prepare(&format!(
                "SELECT {PROJECT_REVIEW_JOB_COLUMNS} FROM project_review_jobs WHERE project_id=?1 AND (
                    status IN ('queued','preparing','running','retry_waiting','submission_pending','reconciling')
                    OR active_run_id IS NOT NULL
                    OR (lease_owner IS NOT NULL AND julianday(lease_expires_at)>julianday(?2))
                    OR id IN (SELECT job_id FROM project_review_cleanup_tasks
                              WHERE project_id=?1 AND resource_kind='reviewer_agent'
                              AND status IN ('pending','running','retry_waiting'))
                 )"
            ))?;
            let rows = stmt.query_map(params![project_id.to_string(), now.to_rfc3339()], project_review_job_record)?;
            rows.map(|row| row?.into_summary()).collect()
        }).await.map_err(|error| StoreError::InvalidConfig(format!("review ownership query failed: {error}")))?
    }
}
