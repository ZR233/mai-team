use super::*;

/// 服务端从本机领取与 SDK 工具调用身份构造，不接受模型参数。
#[derive(Debug, Clone)]
pub struct ReviewSubmissionCaller {
    pub project_id: ProjectId,
    pub run_id: Uuid,
    pub reviewer_id: AgentId,
    pub owner: String,
    pub identity: ReviewSubmissionRunIdentity,
}

/// Run 持久化的是普通轮的受理输入，或 SDK 恢复轮的真实 Turn。
#[derive(Debug, Clone)]
pub enum ReviewSubmissionRunIdentity {
    Input(String),
    Turn(String),
}

impl MaiStore {
    pub async fn record_project_review_submission_intent(
        &self,
        caller: ReviewSubmissionCaller,
        intent: ProjectReviewSubmissionIntent,
    ) -> Result<ProjectReviewSubmissionAdmission> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || record_submission_intent_on_path(&path, caller, intent))
            .await
            .map_err(|error| {
                StoreError::InvalidConfig(format!("review submission intent task failed: {error}"))
            })?
    }

    pub async fn record_project_review_submission_receipt(
        &self,
        job_id: Uuid,
        receipt: ProjectReviewSubmissionReceipt,
    ) -> Result<ProjectReviewJobSummary> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            record_submission_receipt_on_path(&path, job_id, receipt)
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!("review submission receipt task failed: {error}"))
        })?
    }

    /// GitHub 确认拒绝此次提交后，让同一作业可以重新提交，保留诊断。
    pub async fn record_project_review_submission_rejection(
        &self,
        intent: ProjectReviewSubmissionIntent,
        failure: ProjectReviewFailure,
        updated_at: DateTime<Utc>,
    ) -> Result<()> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = open_review_job_connection(&path)?;
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let existing = load_job(&transaction, intent.job_id)?
                .ok_or_else(|| StoreError::InvalidConfig("review job not found".to_string()))?;
            let current = existing
                .submission_intent_json
                .as_deref()
                .map(serde_json::from_str::<ProjectReviewSubmissionIntent>)
                .transpose()?;
            if current.as_ref() != Some(&intent)
                || existing.submission_receipt_json.is_some()
                || existing.status != ProjectReviewJobStatus::SubmissionPending.to_string()
                || existing
                    .lease_expires_at
                    .as_deref()
                    .map(parse_utc)
                    .transpose()?
                    .is_none_or(|expires| expires <= Utc::now())
            {
                return Err(StoreError::InvalidConfig(
                    "review submission failure requires an unresolved intent".to_string(),
                ));
            }
            transaction.execute(
                "UPDATE project_review_jobs SET status = 'running', submission_intent_json = NULL, \
                 failure_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![
                    serde_json::to_string(&failure)?,
                    updated_at.to_rfc3339(),
                    intent.job_id.to_string()
                ],
            )?;
            transaction.commit()?;
            Ok(())
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!(
                "review submission failure persistence task failed: {error}"
            ))
        })?
    }

    pub async fn mark_project_review_submission_reconciling(
        &self,
        job_id: Uuid,
        updated_at: DateTime<Utc>,
    ) -> Result<()> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let connection = open_review_job_connection(&path)?;
            connection.execute(
                "UPDATE project_review_jobs SET status = 'reconciling', updated_at = ?1 \
                 WHERE id = ?2 AND submission_intent_json IS NOT NULL \
                 AND submission_receipt_json IS NULL AND status='submission_pending'",
                params![updated_at.to_rfc3339(), job_id.to_string()],
            )?;
            Ok(())
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!("review reconciliation task failed: {error}"))
        })?
    }
}

fn record_submission_intent_on_path(
    path: &Path,
    caller: ReviewSubmissionCaller,
    intent: ProjectReviewSubmissionIntent,
) -> Result<ProjectReviewSubmissionAdmission> {
    let mut connection = open_review_job_connection(path)?;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let existing = load_job(&transaction, intent.job_id)?
        .filter(|job| {
            job.project_id == caller.project_id.to_string() && job.head_sha == intent.head_sha
        })
        .ok_or_else(|| StoreError::InvalidConfig("review job not found".to_string()))?;
    let (input, turn) = match &caller.identity {
        ReviewSubmissionRunIdentity::Input(input) => (Some(input.as_str()), None),
        ReviewSubmissionRunIdentity::Turn(turn) => (None, Some(turn.as_str())),
    };
    // 身份先于任何授权结果核对；不以数据库当前 owner 替代工具调用者所属 owner。
    let owned: bool = transaction.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM project_review_jobs job
           JOIN project_review_runs run ON run.id=job.active_run_id AND run.job_id=job.id
           JOIN agents reviewer ON reviewer.id=job.reviewer_agent_id AND reviewer.project_id=job.project_id
             AND reviewer.role='reviewer' AND reviewer.resource_state='ready' 
           WHERE job.id=?1 AND job.project_id=?2 AND job.reviewer_agent_id=?3
             AND job.lease_owner=?4 AND julianday(job.lease_expires_at)>julianday('now')
             AND run.id=?5 AND run.project_id=job.project_id AND run.reviewer_agent_id=?3
             AND run.attempt_index=job.attempt_count AND run.pr=job.pr
             AND run.status='running' AND run.finished_at IS NULL
             AND ((?6 IS NOT NULL AND run.input_id=?6) OR
                  (?7 IS NOT NULL AND run.input_id IS NULL AND run.turn_id=?7))
         )",
        params![intent.job_id.to_string(), caller.project_id.to_string(), caller.reviewer_id.to_string(),
            caller.owner, caller.run_id.to_string(), input, turn],
        |row| row.get(0),
    )?;
    if !owned {
        return Err(StoreError::InvalidConfig(
            "review submission caller does not own the live attempt".into(),
        ));
    }
    if let Some(receipt) = existing.submission_receipt_json.as_deref() {
        return Ok(ProjectReviewSubmissionAdmission::Submitted(
            serde_json::from_str(receipt)?,
        ));
    }
    if let Some(pending) = existing.submission_intent_json.as_deref() {
        return Ok(ProjectReviewSubmissionAdmission::Reconcile(
            serde_json::from_str(pending)?,
        ));
    }
    let can_send: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND status='ready'
                       AND clone_status='ready' AND (auto_review_enabled OR ?2='manual'))",
        params![existing.project_id, existing.source],
        |row| row.get(0),
    )?;
    if !can_send || existing.status != "running" {
        return Err(StoreError::InvalidConfig(
            "review submission is no longer eligible to send".into(),
        ));
    }
    transaction.execute(
        "UPDATE project_review_jobs SET status = 'submission_pending', \
         submission_intent_json = ?1, failure_json = NULL, updated_at = ?2 WHERE id = ?3",
        params![
            serde_json::to_string(&intent)?,
            intent.created_at.to_rfc3339(),
            intent.job_id.to_string()
        ],
    )?;
    transaction.commit()?;
    Ok(ProjectReviewSubmissionAdmission::Send)
}

fn record_submission_receipt_on_path(
    path: &Path,
    job_id: Uuid,
    receipt: ProjectReviewSubmissionReceipt,
) -> Result<ProjectReviewJobSummary> {
    let mut connection = open_review_job_connection(path)?;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let existing = load_job(&transaction, job_id)?
        .ok_or_else(|| StoreError::InvalidConfig("review job not found".to_string()))?;
    if let Some(existing_receipt) = existing.submission_receipt_json.as_deref() {
        let existing_receipt =
            serde_json::from_str::<ProjectReviewSubmissionReceipt>(existing_receipt)?;
        if existing_receipt != receipt {
            return Err(StoreError::InvalidConfig(
                "review job already has a different submission receipt".to_string(),
            ));
        }
        let job = existing.into_summary()?;
        ensure_project_review_cleanup_tasks(&transaction, job_id, receipt.submitted_at)?;
        transaction.commit()?;
        return Ok(job);
    }
    let intent = existing
        .submission_intent_json
        .as_deref()
        .ok_or_else(|| {
            StoreError::DataIntegrity(format!(
                "review job {job_id} received a submission receipt without an intent"
            ))
        })
        .and_then(|intent| {
            serde_json::from_str::<ProjectReviewSubmissionIntent>(intent).map_err(Into::into)
        })?;
    if intent.job_id != job_id
        || intent.head_sha != receipt.head_sha
        || intent.event != receipt.event
    {
        return Err(StoreError::DataIntegrity(format!(
            "review job {job_id} submission receipt does not match its intent"
        )));
    }
    if !matches!(
        existing.status.as_str(),
        "submission_pending" | "reconciling" | "cancelled" | "superseded" | "failed"
    ) {
        return Err(StoreError::DataIntegrity(format!(
            "review job {job_id} cannot accept a receipt while {}",
            existing.status
        )));
    }
    if existing.active_run_id.is_none() {
        let archived_run = transaction
            .query_row(
                "SELECT id, reviewer_agent_id, turn_id, finished_at, history_json, history_status
                 FROM project_review_runs WHERE job_id = ?1
                 ORDER BY attempt_index DESC, started_at DESC, id DESC LIMIT 1",
                params![job_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;
        if let Some((run_id, reviewer, turn, finished, history, status)) = archived_run
            && finished.is_some()
            && !(reviewer.is_some() && turn.is_some() && status == "available" && history.is_none())
        {
            transaction.execute(
                "UPDATE project_review_runs SET status='succeeded', outcome='review_submitted',
                 review_event=?1, summary=COALESCE(summary,'GitHub review submission recorded.'),
                 error=NULL, failure_json=NULL WHERE id=?2 AND finished_at IS NOT NULL",
                params![receipt.event.to_string(), run_id],
            )?;
        }
    }
    transaction.execute(
        "UPDATE project_review_jobs SET status = 'succeeded', submission_receipt_json = ?1, \
         finished_at = ?2, updated_at = ?2, next_attempt_at = NULL, \
         failure_json = NULL, skip_reason = NULL \
         WHERE id = ?3",
        params![
            serde_json::to_string(&receipt)?,
            receipt.submitted_at.to_rfc3339(),
            job_id.to_string()
        ],
    )?;
    let job = load_job(&transaction, job_id)?
        .ok_or_else(|| StoreError::InvalidConfig("review job vanished".to_string()))?
        .into_summary()?;
    ensure_project_review_cleanup_tasks(&transaction, job_id, receipt.submitted_at)?;
    transaction.commit()?;
    Ok(job)
}
