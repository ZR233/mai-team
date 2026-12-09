use super::*;
use mai_protocol::{ProjectReviewFailure, ProjectReviewJobStatus};
use mai_protocol::{
    ProjectReviewOutcome, ProjectReviewStatus, ReviewConcurrency, UpdateProjectRequest,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

/// 项目 PATCH 的提交结果；停用标志以同一个 SQLite 事务内读到的旧值为准。
pub struct ProjectSettingsPatch {
    pub summary: ProjectSummary,
    pub review_disabled: bool,
}

impl MaiStore {
    /// PATCH 仅写请求明确指定的属性；过期的项目或投影摘要不能回写审查配置。
    pub async fn patch_project_settings(
        &self,
        project: ProjectSummary,
        request: UpdateProjectRequest,
    ) -> Result<ProjectSettingsPatch> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = open_review_job_connection(&path)?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let previous: bool = tx.query_row(
                "SELECT auto_review_enabled FROM projects WHERE id=?1",
                [project.id.to_string()], |row| row.get(0)
            )?;
            let review_disabled = previous && request.auto_review_enabled == Some(false);
            let prompt_changed = request.reviewer_extra_prompt.is_some();
            let trim = |value: Option<String>| value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
            let changed = tx.execute(
                "UPDATE projects SET name=COALESCE(?2,name), docker_image=COALESCE(?3,docker_image),
                 auto_review_enabled=COALESCE(?4,auto_review_enabled),
                 reviewer_extra_prompt=CASE WHEN ?5 THEN ?6 ELSE reviewer_extra_prompt END,
                 max_concurrent_reviews=COALESCE(?7,max_concurrent_reviews), updated_at=?8
                 WHERE id=?1 AND status<>'deleting'",
                params![
                    project.id.to_string(), trim(request.name), trim(request.docker_image),
                    request.auto_review_enabled, prompt_changed, trim(request.reviewer_extra_prompt),
                    request.max_concurrent_reviews.map(ReviewConcurrency::get), Utc::now().to_rfc3339(),
                ],
            )?;
            if changed != 1 {
                return Err(StoreError::InvalidConfig(format!("项目 {} 不存在或正在删除", project.id)));
            }
            // 停用自动审查和撤销已有自动领取在同一事务内可见。手动重新审查仍可在关闭后发起。
            if review_disabled {
                crate::review_jobs::cancel_review_jobs(&tx, project.id, Utc::now())?;
            }
            let summary = refresh_projection(&tx, project, None)?;
            tx.commit()?;
            Ok(ProjectSettingsPatch { summary, review_disabled })
        }).await.map_err(|error| StoreError::InvalidConfig(format!("project settings task failed: {error}")))?
    }

    /// 在同一个 SQLite 写事务中读取 Job 集合并落盘投影，避免跨实例旧快照反向覆盖。
    pub async fn refresh_project_review_projection(
        &self,
        project: ProjectSummary,
        outcome: Option<ProjectReviewOutcome>,
    ) -> Result<ProjectSummary> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = open_review_job_connection(&path)?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let summary = refresh_projection(&tx, project, outcome)?;
            tx.commit()?;
            Ok(summary)
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!("review projection task failed: {error}"))
        })?
    }
}

fn refresh_projection(
    tx: &Connection,
    mut project: ProjectSummary,
    outcome: Option<ProjectReviewOutcome>,
) -> Result<ProjectSummary> {
    let id = project.id.to_string();
    let (name, image, enabled, prompt, limit, start, finish, last_outcome, updated) = tx
        .query_row(
        "SELECT name,docker_image,auto_review_enabled,reviewer_extra_prompt,max_concurrent_reviews,
         last_review_started_at,last_review_finished_at,last_review_outcome,updated_at
         FROM projects WHERE id=?1",
        [&id],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get::<_, u8>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, String>(8)?,
            ))
        },
    )?;
    project.name = name;
    project.docker_image = image;
    project.auto_review_enabled = enabled;
    project.reviewer_extra_prompt = prompt;
    project.max_concurrent_reviews = limit
        .try_into()
        .map_err(|e: &str| StoreError::InvalidConfig(e.into()))?;
    project.last_review_outcome = outcome
        .clone()
        .or(last_outcome.map(|v| parse_store_enum(&v)).transpose()?);
    project.updated_at = parse_utc(&updated)?;
    let active =
        "('queued','preparing','running','retry_waiting','submission_pending','reconciling')";
    let job = tx
        .query_row(
            &format!(
                "SELECT status, failure_json FROM project_review_jobs
         WHERE project_id=?1 AND status IN {active}
           AND (?2 OR source='manual')
         ORDER BY CASE status WHEN 'running' THEN 0 WHEN 'preparing' THEN 1
           WHEN 'submission_pending' THEN 2 WHEN 'reconciling' THEN 3
           WHEN 'retry_waiting' THEN 4 ELSE 5 END, created_at, id LIMIT 1"
            ),
            params![id, enabled],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    let (status, failure) = job.unzip();
    project.review_status = match status.as_deref().map(parse_store_enum).transpose()? {
        Some(ProjectReviewJobStatus::Running) => ProjectReviewStatus::Running,
        Some(ProjectReviewJobStatus::Preparing) => ProjectReviewStatus::Preparing,
        Some(ProjectReviewJobStatus::Reconciling | ProjectReviewJobStatus::SubmissionPending) => {
            ProjectReviewStatus::Reconciling
        }
        Some(ProjectReviewJobStatus::RetryWaiting) => ProjectReviewStatus::RetryWaiting,
        Some(ProjectReviewJobStatus::Queued) => ProjectReviewStatus::Queued,
        Some(
            ProjectReviewJobStatus::Cancelled
            | ProjectReviewJobStatus::Succeeded
            | ProjectReviewJobStatus::Skipped
            | ProjectReviewJobStatus::Failed
            | ProjectReviewJobStatus::Superseded,
        ) => {
            return Err(StoreError::InvalidConfig(
                "terminal review selected as active".into(),
            ));
        }
        None if enabled => ProjectReviewStatus::Idle,
        None => ProjectReviewStatus::Disabled,
    };
    project.review_last_error = failure
        .flatten()
        .map(|json| serde_json::from_str::<ProjectReviewFailure>(&json))
        .transpose()?
        .map(|failure| failure.message);
    project.current_reviewer_agent_ids = tx
        .prepare(&format!(
            "SELECT DISTINCT job.reviewer_agent_id FROM project_review_jobs job
         JOIN agents ON agents.id=job.reviewer_agent_id AND agents.project_id=job.project_id
         WHERE job.project_id=?1 AND job.status IN {active} AND (?2 OR job.source='manual')
           AND agents.role='reviewer' AND agents.resource_state IN ('provisioning','ready')
         ORDER BY job.reviewer_agent_id"
        ))?
        .query_map(params![id, enabled], |row| row.get::<_, String>(0))?
        .map(|row| parse_agent_id(&row?))
        .collect::<Result<_>>()?;
    let next: Option<String> = tx.query_row(
        &format!(
            "SELECT MIN(next_attempt_at) FROM project_review_jobs
                  WHERE project_id=?1 AND status IN {active} AND (?2 OR source='manual')"
        ),
        params![id, enabled],
        |row| row.get(0),
    )?;
    let (started, finished): (Option<String>, Option<String>) = tx.query_row(
        "SELECT MAX(started_at), MAX(finished_at) FROM project_review_runs WHERE project_id=?1",
        [&id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    project.next_review_at = next.as_deref().map(parse_utc).transpose()?;
    project.last_review_started_at = start
        .as_deref()
        .map(parse_utc)
        .transpose()?
        .max(started.as_deref().map(parse_utc).transpose()?);
    project.last_review_finished_at = finish
        .as_deref()
        .map(parse_utc)
        .transpose()?
        .max(finished.as_deref().map(parse_utc).transpose()?);
    tx.execute(
        "UPDATE projects SET review_status=?2,current_reviewer_agent_ids_json=?3,
         next_review_at=?4,last_review_started_at=?5,last_review_finished_at=?6,
         last_review_outcome=?7,review_last_error=?8 WHERE id=?1",
        params![
            id,
            project.review_status.to_string(),
            serde_json::to_string(&project.current_reviewer_agent_ids)?,
            project.next_review_at.map(|v| v.to_rfc3339()),
            project.last_review_started_at.map(|v| v.to_rfc3339()),
            project.last_review_finished_at.map(|v| v.to_rfc3339()),
            project
                .last_review_outcome
                .as_ref()
                .map(ToString::to_string),
            project.review_last_error
        ],
    )?;
    Ok(project)
}
