use std::collections::HashMap;
use std::sync::Mutex;

use any_agent::tool::opaque::CallContext;
use mai_protocol::{AgentId, ProjectId, ProjectReviewJobStatus, ProjectReviewRunStatus};
use mai_store::{ReviewSubmissionCaller, ReviewSubmissionRunIdentity};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::projects::review::context::ProjectReviewContext;
use crate::{AgentRuntime, Result, RuntimeError};

#[derive(Default)]
pub(crate) struct LocalReviewAttempts(Mutex<HashMap<Uuid, (String, CancellationToken)>>);

pub(crate) struct LocalReviewClaim<'a> {
    attempts: &'a LocalReviewAttempts,
    job: Uuid,
}

impl LocalReviewAttempts {
    pub(crate) fn register(
        &self,
        job: Uuid,
        owner: &str,
        cancellation: CancellationToken,
    ) -> Result<LocalReviewClaim<'_>> {
        let mut attempts = self.0.lock().unwrap();
        if attempts.contains_key(&job) {
            return Err(RuntimeError::InvalidInput(
                "review job already has a local attempt".into(),
            ));
        }
        attempts.insert(job, (owner.to_owned(), cancellation));
        Ok(LocalReviewClaim {
            attempts: self,
            job,
        })
    }

    fn current(&self, job: Uuid) -> Option<(String, CancellationToken)> {
        self.0.lock().unwrap().get(&job).cloned()
    }
}

impl Drop for LocalReviewClaim<'_> {
    fn drop(&mut self) {
        self.attempts.0.lock().unwrap().remove(&self.job);
    }
}

impl AgentRuntime {
    /// 从当前 SDK 调用和本机持有的持久 Job/Run 事实校验 GitHub 写入身份。
    pub(crate) async fn review_github_write_caller(
        &self,
        project_id: ProjectId,
        reviewer_id: AgentId,
        context: &ProjectReviewContext,
        call: &CallContext,
    ) -> Result<ReviewSubmissionCaller> {
        let invalid = || {
            RuntimeError::InvalidInput(
                "GitHub 写入未授权：调用不属于当前持有租约的 Review Job 与 SDK Turn".into(),
            )
        };
        if call.thread_id != reviewer_id.to_string()
            || context.target_is_stale()
            || context.repository_is_released()
        {
            return Err(invalid());
        }
        let job_id = context.run_id;
        let (owner, attempt) = self
            .local_review_attempts
            .current(job_id)
            .ok_or_else(invalid)?;
        let job = self
            .deps
            .store
            .load_project_review_job(project_id, job_id)
            .await?
            .ok_or_else(invalid)?;
        if job.project_id != project_id
            || job.reviewer_agent_id != Some(reviewer_id)
            || job.pr != context.target.pr
            || job.head_sha != context.target.head_sha
            || job.lease_owner.as_deref() != Some(owner.as_str())
            || job
                .lease_expires_at
                .is_none_or(|expires| expires <= mai_protocol::now())
            || !matches!(
                job.status,
                ProjectReviewJobStatus::Running
                    | ProjectReviewJobStatus::SubmissionPending
                    | ProjectReviewJobStatus::Reconciling
            )
        {
            return Err(invalid());
        }
        let run_id = job.active_run_id.ok_or_else(invalid)?;
        let run = self
            .deps
            .store
            .load_project_review_run(project_id, run_id)
            .await?
            .ok_or_else(invalid)?
            .summary;
        if run.job_id != Some(job_id)
            || run.project_id != project_id
            || run.reviewer_agent_id != Some(reviewer_id)
            || run.attempt_index != job.attempt_count
            || run.pr != Some(job.pr)
            || run.status != ProjectReviewRunStatus::Running
            || run.finished_at.is_some()
        {
            return Err(invalid());
        }
        let identity = if let Some(input) = run.input_id {
            // 工具入口已等待 history fence。仅使用 SDK 持久化的 input→turn 关系。
            let reader = self.session_history.read(reviewer_id).await?;
            let matches_turn = reader.turn_for_input(&input).await?.as_deref()
                == Some(call.turn_id.as_str())
                || reader
                    .load_state()
                    .await?
                    .as_ref()
                    .and_then(|state| {
                        crate::session_continuation::input_for_turn(state, &call.turn_id)
                    })
                    .as_deref()
                    == Some(input.as_str());
            if !matches_turn {
                return Err(invalid());
            }
            ReviewSubmissionRunIdentity::Input(input)
        } else if run.turn_id.as_deref() == Some(call.turn_id.as_str()) {
            ReviewSubmissionRunIdentity::Turn(call.turn_id.clone())
        } else {
            return Err(invalid());
        };
        if attempt.is_cancelled()
            || call.cancellation.is_cancelled()
            || self.is_review_shutdown_requested()
        {
            return Err(RuntimeError::TurnCancelled);
        }
        Ok(ReviewSubmissionCaller {
            project_id,
            run_id,
            reviewer_id,
            owner,
            identity,
        })
    }
}
