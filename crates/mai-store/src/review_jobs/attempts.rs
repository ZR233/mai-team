use chrono::{DateTime, Utc};
use mai_protocol::{
    ProjectId, ProjectReviewJobStatus, ProjectReviewJobSummary, ProjectReviewRunDetail,
    ProjectReviewRunSummary,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use super::storage::{load_job, open_review_job_connection, project_review_run_summary_record};
use crate::{MaiStore, Result, StoreError, u64_to_i64};

#[derive(Clone, Copy)]
enum ReviewRunFinalizationMode {
    ActiveAttempt,
    ExpiredOwnedAttempt(DateTime<Utc>),
    ExpiredRecovery,
}

impl MaiStore {
    pub async fn load_expired_unfinished_active_project_review_attempts(
        &self,
        project_id: ProjectId,
        recovered_at: DateTime<Utc>,
    ) -> Result<Vec<(ProjectReviewJobSummary, ProjectReviewRunSummary)>> {
        self.load_expired_unfinished_project_review_attempts(
            project_id,
            "AND job.active_run_id = run.id AND job.status IN \
             ('preparing','running','submission_pending','reconciling')",
            recovered_at,
        )
        .await
    }

    pub async fn load_expired_unfinished_terminal_project_review_attempts(
        &self,
        project_id: ProjectId,
        recovered_at: DateTime<Utc>,
    ) -> Result<Vec<(ProjectReviewJobSummary, ProjectReviewRunSummary)>> {
        self.load_expired_unfinished_project_review_attempts(
            project_id,
            "AND job.active_run_id = run.id AND job.status IN \
             ('succeeded','failed','cancelled','superseded','skipped')",
            recovered_at,
        )
        .await
    }

    async fn load_expired_unfinished_project_review_attempts(
        &self,
        project_id: ProjectId,
        scope_clause: &'static str,
        recovered_at: DateTime<Utc>,
    ) -> Result<Vec<(ProjectReviewJobSummary, ProjectReviewRunSummary)>> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let connection = open_review_job_connection(&path)?;
            let runs = {
                let mut statement = connection.prepare(&format!(
                    "SELECT run.id, run.project_id, run.job_id, run.attempt_index, \
                     run.reviewer_agent_id, run.turn_id, run.started_at, run.finished_at, \
                     run.status, run.outcome, run.review_event, run.pr, run.summary, run.error, \
                     run.failure_json, run.usage_json, \
                     run.history_status, run.history_archive_id, run.history_archived_at, run.input_id \
                     FROM project_review_runs run JOIN project_review_jobs job ON job.id = run.job_id \
                     WHERE run.project_id = ?2 AND job.project_id = ?2 AND run.finished_at IS NULL {scope_clause} AND ( \
                     job.lease_expires_at IS NULL OR job.lease_expires_at <= ?1) \
                     ORDER BY run.started_at ASC, run.id ASC"
                ))?;
                statement
                    .query_map(
                        params![recovered_at.to_rfc3339(), project_id.to_string()],
                        project_review_run_summary_record,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut attempts = Vec::with_capacity(runs.len());
            for run in runs {
                let run = run.into_summary()?;
                let job_id = run.job_id.ok_or_else(|| {
                    StoreError::DataIntegrity(format!(
                        "review run {} has no owning job",
                        run.id
                    ))
                })?;
                let job = load_job(&connection, job_id)?
                    .ok_or_else(|| {
                        StoreError::DataIntegrity(format!(
                            "review run {} references missing job {job_id}",
                            run.id
                        ))
                    })?
                    .into_summary()?;
                attempts.push((job, run));
            }
            Ok(attempts)
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!(
                "unfinished review attempt lookup failed: {error}"
            ))
        })?
    }

    pub async fn load_project_review_job_attempts(
        &self,
        job_id: Uuid,
        expected_attempt_count: u32,
    ) -> Result<Vec<ProjectReviewRunSummary>> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let connection = open_review_job_connection(&path)?;
            let mut statement = connection.prepare(
                "SELECT id, project_id, job_id, attempt_index, reviewer_agent_id, turn_id, \
                 started_at, finished_at, status, outcome, review_event, pr, summary, error, \
                 failure_json, usage_json, history_status, history_archive_id, \
                 history_archived_at, input_id \
                 FROM project_review_runs WHERE job_id = ?1 ORDER BY attempt_index ASC, started_at ASC",
            )?;
            let rows = statement.query_map(
                params![job_id.to_string()],
                project_review_run_summary_record,
            )?;
            let mut attempts = Vec::new();
            for row in rows {
                attempts.push(row?.into_summary()?);
            }
            let actual_attempt_count = attempts.len();
            if actual_attempt_count != expected_attempt_count as usize {
                return Err(StoreError::DataIntegrity(format!(
                    "review job {job_id} declares {expected_attempt_count} attempts but stores {actual_attempt_count} runs"
                )));
            }
            Ok(attempts)
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!("review job attempts task failed: {error}"))
        })?
    }

    pub async fn release_expired_archived_terminal_project_review_ownership(
        &self,
        project_id: ProjectId,
        recovered_at: DateTime<Utc>,
    ) -> Result<usize> {
        let path = self.path.clone();
        crate::sqlite_busy::retry_sqlite_busy(|| {
            let path = path.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let connection = open_review_job_connection(&path)?;
                    Ok(connection.execute(
                        "UPDATE project_review_jobs AS job
                         SET active_run_id = NULL, lease_owner = NULL, lease_expires_at = NULL
                         WHERE job.project_id = ?2 AND job.status IN
                         ('succeeded','failed','cancelled','superseded','skipped')
                         AND job.active_run_id IS NOT NULL
                         AND (job.lease_expires_at IS NULL OR job.lease_expires_at <= ?1)
                         AND EXISTS (
                             SELECT 1 FROM project_review_runs run
                             WHERE run.id = job.active_run_id AND run.job_id = job.id
                             AND run.project_id = job.project_id
                             AND run.finished_at IS NOT NULL
                         )",
                        params![recovered_at.to_rfc3339(), project_id.to_string()],
                    )?)
                })
                .await
                .map_err(|error| {
                    StoreError::InvalidConfig(format!(
                        "archived review ownership release task failed: {error}"
                    ))
                })?
            }
        })
        .await
    }

    pub async fn begin_claimed_project_review_attempt(
        &self,
        job_id: Uuid,
        owner: String,
        run_id: Uuid,
        started_at: DateTime<Utc>,
    ) -> Result<ProjectReviewJobSummary> {
        let path = self.path.clone();
        crate::sqlite_busy::retry_sqlite_busy(|| {
            let path = path.clone();
            let owner = owner.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let mut connection = open_review_job_connection(&path)?;
                    let transaction =
                        connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    let mut job = load_job(&transaction, job_id)?
                        .ok_or_else(|| {
                            StoreError::InvalidConfig("review job not found".to_string())
                        })?
                        .into_summary()?;
                    if job.status != ProjectReviewJobStatus::Preparing
                        || job.lease_owner.as_deref() != Some(owner.as_str())
                        || job.lease_expires_at.is_none_or(|expiry| expiry <= started_at)
                        || job.active_run_id.is_some()
                    {
                        return Err(StoreError::InvalidConfig(format!(
                            "review job {job_id} is not an unstarted attempt owned by {owner}"
                        )));
                    }
                    if job.attempt_count >= job.max_attempts {
                        return Err(StoreError::InvalidConfig(format!(
                            "review job {job_id} reached its maximum of {} attempts",
                            job.max_attempts
                        )));
                    }
                    job.attempt_count = job.attempt_count.checked_add(1).ok_or_else(|| {
                        StoreError::DataIntegrity(format!(
                            "review job {job_id} attempt count overflow"
                        ))
                    })?;
                    job.active_run_id = Some(run_id);
                    job.failure = None;
                    job.updated_at = started_at;
                    super::upsert_job(&transaction, &job)?;
                    transaction.execute(
                        "INSERT INTO project_review_runs (
                    id, project_id, job_id, attempt_index, reviewer_agent_id, turn_id,
                    started_at, finished_at, status, outcome, review_event, pr, summary, error,
                    failure_json, usage_json, history_json, history_status,
                    history_archive_id, history_archived_at
                 ) VALUES (?1,?2,?3,?4,?5,NULL,?6,NULL,'syncing',NULL,NULL,?7,NULL,NULL,NULL,?8,NULL,'available',NULL,NULL)",
                params![
                    run_id.to_string(),
                    job.project_id.to_string(),
                    job.id.to_string(),
                    i64::from(job.attempt_count),
                    job.reviewer_agent_id.map(|id| id.to_string()),
                    started_at.to_rfc3339(),
                    u64_to_i64(job.pr),
                    serde_json::to_string(&mai_protocol::RuntimeUsageSnapshot::default())?,
                ],
                    )?;
                    transaction.commit()?;
                    Ok(job)
                })
                .await
                .map_err(|error| {
                    StoreError::InvalidConfig(format!(
                        "review attempt start task failed: {error}"
                    ))
                })?
            }
        })
        .await
    }

    /// 绑定 SDK 续跑轮的真实 turn 身份；不写 input_id，避免把 turn 当成受理输入。
    pub async fn bind_active_project_review_run_turn(
        &self,
        project_id: Uuid,
        run_id: Uuid,
        reviewer_agent_id: Uuid,
        turn_id: mai_protocol::TurnId,
    ) -> Result<()> {
        let path = self.path.clone();
        crate::sqlite_busy::retry_sqlite_busy(|| {
            let path = path.clone();
            let turn_id = turn_id.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let connection = open_review_job_connection(&path)?;
                    let changed = connection.execute(
                        "UPDATE project_review_runs AS run SET reviewer_agent_id = ?1,
                         turn_id = ?2, status = 'running'
                         WHERE run.id = ?3 AND run.project_id = ?4 AND run.finished_at IS NULL
                         AND EXISTS (
                             SELECT 1 FROM project_review_jobs job
                             WHERE job.id = run.job_id AND job.active_run_id = run.id
                             AND job.status IN
                             ('preparing','running','submission_pending','reconciling')
                         )",
                        params![
                            reviewer_agent_id.to_string(),
                            turn_id,
                            run_id.to_string(),
                            project_id.to_string(),
                        ],
                    )?;
                    if changed != 1 {
                        return Err(StoreError::DataIntegrity(format!(
                            "review run {run_id} is no longer the active unfinished attempt"
                        )));
                    }
                    Ok(())
                })
                .await
                .map_err(|error| {
                    StoreError::InvalidConfig(format!(
                        "review run turn update task failed: {error}"
                    ))
                })?
            }
        })
        .await
    }

    pub async fn bind_active_project_review_run_input(
        &self,
        project_id: Uuid,
        run_id: Uuid,
        reviewer_agent_id: Uuid,
        input_id: mai_protocol::InputId,
    ) -> Result<()> {
        let path = self.path.clone();
        crate::sqlite_busy::retry_sqlite_busy(|| {
            let path = path.clone();
            let input_id = input_id.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let connection = open_review_job_connection(&path)?;
                    let changed = connection.execute(
                        "UPDATE project_review_runs AS run SET reviewer_agent_id = ?1,
                         input_id = ?2, status = 'running'
                         WHERE run.id = ?3 AND run.project_id = ?4 AND run.finished_at IS NULL
                         AND EXISTS (
                             SELECT 1 FROM project_review_jobs job
                             WHERE job.id = run.job_id AND job.active_run_id = run.id
                             AND job.status IN
                             ('preparing','running','submission_pending','reconciling')
                         )",
                        params![
                            reviewer_agent_id.to_string(),
                            input_id,
                            run_id.to_string(),
                            project_id.to_string(),
                        ],
                    )?;
                    if changed != 1 {
                        return Err(StoreError::DataIntegrity(format!(
                            "review run {run_id} is no longer the active unfinished attempt"
                        )));
                    }
                    Ok(())
                })
                .await
                .map_err(|error| {
                    StoreError::InvalidConfig(format!(
                        "review run turn update task failed: {error}"
                    ))
                })?
            }
        })
        .await
    }

    pub async fn finish_project_review_run(&self, run: &ProjectReviewRunDetail) -> Result<()> {
        self.finish_project_review_run_with_mode(run, ReviewRunFinalizationMode::ActiveAttempt)
            .await
    }

    /// 回收仍由过期租约指向的轮次，事务内重新核对租约，业务完成时间不变。
    pub async fn finish_expired_owned_review_run(
        &self,
        run: &ProjectReviewRunDetail,
        recovered_at: DateTime<Utc>,
    ) -> Result<()> {
        self.finish_project_review_run_with_mode(
            run,
            ReviewRunFinalizationMode::ExpiredOwnedAttempt(recovered_at),
        )
        .await
    }

    /// 归档已经失去 Job 指针且 lease 失效的遗留 Run。
    ///
    /// 该入口只用于启动恢复；若 Job 已指向另一个 Run 或仍持有有效 lease，操作会失败。
    pub async fn finish_expired_project_review_run(
        &self,
        run: &ProjectReviewRunDetail,
    ) -> Result<()> {
        self.finish_project_review_run_with_mode(run, ReviewRunFinalizationMode::ExpiredRecovery)
            .await
    }

    async fn finish_project_review_run_with_mode(
        &self,
        run: &ProjectReviewRunDetail,
        mode: ReviewRunFinalizationMode,
    ) -> Result<()> {
        let path = self.path.clone();
        crate::sqlite_busy::retry_sqlite_busy(|| {
            let path = path.clone();
            let run = run.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let mut connection = open_review_job_connection(&path)?;
                    let transaction =
                        connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    let finished_at = run.summary.finished_at.ok_or_else(|| {
                        StoreError::DataIntegrity(format!(
                            "review run {} finalization has no finished_at",
                            run.summary.id
                        ))
                    })?;
                    let stored = transaction
                        .query_row(
                            "SELECT project_id, job_id, finished_at FROM project_review_runs WHERE id = ?1",
                            params![run.summary.id.to_string()],
                            |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, Option<String>>(1)?,
                                    row.get::<_, Option<String>>(2)?,
                                ))
                            },
                        )
                        .optional()?
                        .ok_or_else(|| {
                            StoreError::DataIntegrity(format!(
                                "review run {} does not exist before finalization",
                                run.summary.id
                            ))
                        })?;
                    if stored.0 != run.summary.project_id.to_string()
                        || stored.1 != run.summary.job_id.map(|job_id| job_id.to_string())
                    {
                        return Err(StoreError::DataIntegrity(format!(
                            "review run {} ownership changed before finalization",
                            run.summary.id
                        )));
                    }
                    if stored.2.is_some() {
                        transaction.commit()?;
                        return Ok(());
                    }
                    let lease_cutoff = match mode {
                        ReviewRunFinalizationMode::ExpiredOwnedAttempt(at) => at,
                        ReviewRunFinalizationMode::ActiveAttempt | ReviewRunFinalizationMode::ExpiredRecovery => finished_at,
                    };
                    let terminal_job = if let Some(job_id) = run.summary.job_id {
                        let mut job = load_job(&transaction, job_id)?
                            .ok_or_else(|| {
                                StoreError::DataIntegrity(format!(
                                    "review run {} references missing job {job_id}",
                                    run.summary.id
                                ))
                            })?
                            .into_summary()?;
                        let owns_run = job.active_run_id == Some(run.summary.id);
                        if matches!(mode, ReviewRunFinalizationMode::ExpiredOwnedAttempt(_))
                            && job.lease_expires_at.is_some_and(|expiry| expiry > lease_cutoff) {
                            return Err(StoreError::DataIntegrity(format!("审查任务 {job_id} 已续租，放弃旧恢复请求")));
                        }
                        if !owns_run {
                            let detached_recovery_is_safe = matches!(
                                mode,
                                ReviewRunFinalizationMode::ExpiredRecovery
                            ) && job.active_run_id.is_none()
                                && job
                                    .lease_expires_at
                                    .is_none_or(|lease_expires_at| lease_expires_at <= finished_at);
                            if !detached_recovery_is_safe {
                                return Err(StoreError::DataIntegrity(format!(
                                    "review job {job_id} owns run {:?}, not {}",
                                    job.active_run_id, run.summary.id
                                )));
                            }
                        }
                        if owns_run && matches!(mode, ReviewRunFinalizationMode::ActiveAttempt) {
                            super::business::finish_business_outcome(&transaction, &mut job, &run.summary, finished_at)?;
                        }
                        (owns_run && job.status.is_terminal()).then_some(job_id)
                    } else {
                        None
                    };
                    let changed = transaction.execute(
                        "UPDATE project_review_runs SET reviewer_agent_id = ?1, turn_id = ?2,
                            finished_at = ?3, status = ?4, outcome = ?5, review_event = ?6,
                            pr = ?7, summary = ?8, error = ?9, failure_json = ?10,
                            usage_json = ?11,
                            history_json = COALESCE(?12, history_json), history_status = ?14,
                            input_id = COALESCE(?15, input_id)
                         WHERE id = ?13 AND finished_at IS NULL",
                        params![
                            run.summary.reviewer_agent_id.map(|id| id.to_string()),
                            run.summary.turn_id,
                            finished_at.to_rfc3339(),
                            run.summary.status.to_string(),
                            run.summary.outcome.map(|outcome| outcome.to_string()),
                            run.summary.review_event.map(|event| event.to_string()),
                            run.summary.pr.map(u64_to_i64),
                            run.summary.summary,
                            run.summary.error,
                            run.summary.failure.map(|failure| serde_json::to_string(&failure)).transpose()?,
                            serde_json::to_string(&run.summary.usage)?,
                            run.history.map(|history| serde_json::to_string(&history)).transpose()?,
                            run.summary.id.to_string(),
                            run.summary.history_status.to_string(),
                            run.summary.input_id,
                        ],
                    )?;
                    if changed != 1 {
                        return Err(StoreError::DataIntegrity(format!(
                            "review run {} changed concurrently during finalization",
                            run.summary.id
                        )));
                    }
                    if let Some(job_id) = terminal_job {
                        transaction.execute(
                            "UPDATE project_review_jobs SET active_run_id=NULL,
                              lease_owner=CASE WHEN julianday(lease_expires_at)>julianday(?2) THEN lease_owner END,
                              lease_expires_at=CASE WHEN julianday(lease_expires_at)>julianday(?2) THEN lease_expires_at END
                             WHERE id=?1",
                            params![job_id.to_string(), lease_cutoff.to_rfc3339()],
                        )?;
                    }
                    transaction.commit()?;
                    Ok(())
                })
                .await
                .map_err(|error| {
                    StoreError::InvalidConfig(format!(
                        "review run finalization task failed: {error}"
                    ))
                })?
            }
        })
        .await
    }
}
