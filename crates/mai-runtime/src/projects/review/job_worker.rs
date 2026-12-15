use chrono::{TimeDelta, Utc};
use mai_protocol::{
    ProjectReviewFailure, ProjectReviewFailureCategory, ProjectReviewJobSummary,
    ProjectReviewOutcome,
};
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::{Result, RuntimeError};

use super::job_heartbeat::run_project_review_job_heartbeat;
use super::job_preflight::{ProjectReviewPreflight, preflight_project_review_job};
use super::worker::{ProjectReviewTaskContext, ProjectReviewWorkerOps};

pub(super) async fn run_claimed_project_review_job(
    ops: &ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
    job: ProjectReviewJobSummary,
    owner: String,
) -> Result<bool> {
    with_review_heartbeat(ops, job.id, job.lease_expires_at, owner.clone(), |cancel| {
        execute_claim(ops, job, owner, cancel)
    })
    .await
}

async fn with_review_heartbeat<F: std::future::Future<Output = Result<bool>>>(
    ops: &ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
    job_id: uuid::Uuid,
    lease_expires_at: Option<chrono::DateTime<Utc>>,
    owner: String,
    execute: impl FnOnce(CancellationToken) -> F,
) -> Result<bool> {
    let heartbeat_cancel = CancellationToken::new();
    let attempt_cancel = ops.cancellation_token.child_token();
    // JoinSet 掉落时会中止心跳；正常路径显式停止并等待它，panic 也不会泄漏后台任务。
    let mut heartbeat = tokio::task::JoinSet::new();
    heartbeat.spawn(run_project_review_job_heartbeat(
        ops.ops.clone(),
        ops.project_id,
        job_id,
        lease_expires_at,
        owner,
        heartbeat_cancel.clone(),
        attempt_cancel.clone(),
    ));
    let result = execute(attempt_cancel).await;
    heartbeat_cancel.cancel();
    if let Some(Err(error)) = heartbeat.join_next().await {
        tracing::error!(project_id = %ops.project_id, %error, "审查心跳异常退出");
    }
    result
}

async fn execute_claim(
    ops: &ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
    job: ProjectReviewJobSummary,
    owner: String,
    attempt_cancel: CancellationToken,
) -> Result<bool> {
    project_job_state_projection(ops, &job, None, None).await;
    if job.submission_intent.is_some() && job.submission_receipt.is_none() {
        let result = tokio::select! {
            biased;
            _ = attempt_cancel.cancelled() => None,
            result = run_claimed_project_review_reconciliation(ops, job.clone(), owner.clone()) => Some(result),
        };
        if let Some(result) = result {
            return Ok(result);
        }
        return Ok(settle_cancelled_claim(ops, job.id, &owner).await);
    }
    let job_id = job.id;
    let preflight = tokio::select! {
        biased;
        _ = attempt_cancel.cancelled() => ProjectReviewPreflight::Cancelled,
        preflight = preflight_project_review_job(ops, job, &owner) => preflight,
    };
    let job = match preflight {
        ProjectReviewPreflight::Continue(job) => *job,
        ProjectReviewPreflight::Finished => {
            if let Ok(Some(mut current)) = ops
                .ops
                .load_project_review_job(ops.project_id, job_id)
                .await
                && current.status.is_terminal()
                && current.lease_owner.as_deref() == Some(owner.as_str())
            {
                cleanup_terminal_reviewer(ops, &current).await;
                release_terminal_lease(ops, &mut current, &owner).await;
            }
            return Ok(true);
        }
        ProjectReviewPreflight::Cancelled => {
            return Ok(settle_cancelled_claim(ops, job_id, &owner).await);
        }
    };
    let attempt = ops
        .ops
        .run_project_review_job_attempt(job.clone(), owner.clone(), attempt_cancel)
        .await;
    let attempt = match attempt {
        Err(error @ RuntimeError::ProjectReviewTurnDrain { .. }) => return Err(error),
        result => result,
    };
    let mut current = match ops
        .ops
        .load_project_review_job(ops.project_id, job.id)
        .await
    {
        Ok(Some(job)) => job,
        Ok(None) => {
            tracing::error!(job_id = %job.id, "claimed project review job disappeared");
            return Ok(true);
        }
        Err(error) => {
            tracing::warn!(job_id = %job.id, "failed to reload claimed project review job: {error}");
            return Ok(true);
        }
    };
    if current.submission_receipt.is_some() {
        if let Err(error) = &attempt {
            tracing::warn!(
                job_id = %current.id,
                "submitted review attempt did not finish its archive normally: {error}"
            );
        }
        if current.active_run_id.is_some() {
            if let Err(error) = ops
                .ops
                .finish_owned_terminal_project_review_run(
                    current.clone(),
                    owner.clone(),
                    Utc::now(),
                )
                .await
            {
                tracing::error!(
                    job_id = %current.id,
                    "failed to recover submitted review archive before reviewer cleanup: {error}"
                );
                return Ok(false);
            }
            current = match ops
                .ops
                .load_project_review_job(ops.project_id, current.id)
                .await
            {
                Ok(Some(job)) if job.active_run_id.is_none() => job,
                Ok(Some(_)) => {
                    tracing::error!(
                        job_id = %current.id,
                        "submitted review archive recovery left an active Run"
                    );
                    return Ok(false);
                }
                Ok(None) => {
                    tracing::error!(job_id = %current.id, "submitted review job disappeared");
                    return Ok(false);
                }
                Err(error) => {
                    tracing::error!(
                        job_id = %current.id,
                        "failed to reload submitted review after archive recovery: {error}"
                    );
                    return Ok(false);
                }
            };
        }
        if current.lease_owner.as_deref() == Some(owner.as_str()) {
            cleanup_terminal_reviewer(ops, &current).await;
            release_terminal_lease(ops, &mut current, &owner).await;
        }
        project_job_state_projection(
            ops,
            &current,
            Some(ProjectReviewOutcome::ReviewSubmitted),
            None,
        )
        .await;
        return Ok(true);
    }
    if current.status.is_terminal() && current.lease_owner.as_deref() == Some(owner.as_str()) {
        if current.active_run_id.is_some() {
            if ops
                .ops
                .finish_owned_terminal_project_review_run(
                    current.clone(),
                    owner.clone(),
                    Utc::now(),
                )
                .await
                .is_err()
            {
                return Ok(false);
            }
            let Ok(Some(reloaded)) = ops
                .ops
                .load_project_review_job(ops.project_id, current.id)
                .await
            else {
                return Ok(false);
            };
            current = reloaded;
        }
        cleanup_terminal_reviewer(ops, &current).await;
        release_terminal_lease(ops, &mut current, &owner).await;
        project_job_state_projection(ops, &current, None, None).await;
        return Ok(true);
    }
    if current.lease_owner.as_deref() != Some(owner.as_str()) || current.status.is_terminal() {
        return Ok(true);
    }
    if current.submission_intent.is_some()
        && !matches!(
            attempt,
            Err(crate::RuntimeError::ProjectReviewRunFinalization { .. })
        )
    {
        if current.active_run_id.is_some() {
            // Run 已由本次尝试归档；存储的状态迁移负责移交 active_run 指针。
            begin_review_reconciliation(&mut current, None);
        } else {
            schedule_review_reconciliation(&mut current, None);
        }
        let _ = ops
            .ops
            .save_claimed_project_review_job(current.clone(), owner)
            .await;
        project_job_state_projection(ops, &current, None, None).await;
        return Ok(true);
    }

    let (outcome, summary) = match attempt {
        Ok(result) => apply_review_cycle_result(&mut current, result),
        Err(crate::RuntimeError::ProjectReviewRunFinalization { run_id, source }) => {
            tracing::error!(
                job_id = %current.id,
                %run_id,
                error = %source,
                active_run_id = ?current.active_run_id,
                "review Run finalization failed; preserving Job ownership for lease recovery"
            );
            project_job_state_projection(ops, &current, None, None).await;
            return Ok(true);
        }
        Err(crate::RuntimeError::TurnCancelled)
            if ops.cancellation_token.is_cancelled()
                && current.attempt_count < current.max_attempts =>
        {
            super::job::release_interrupted_claim(&mut current, Utc::now());
            (None, None)
        }
        Err(crate::RuntimeError::TurnCancelled) => {
            apply_review_failure(
                &mut current,
                ProjectReviewFailure {
                    category: ProjectReviewFailureCategory::Internal,
                    code: Some("attempt_interrupted".to_string()),
                    http_status: None,
                    message: "review attempt was interrupted before completion".to_string(),
                    retry: mai_protocol::RetryDisposition::Retryable {
                        retry_after_ms: None,
                    },
                },
            );
            (Some(ProjectReviewOutcome::Failed), None)
        }
        Err(error) => {
            let message = error.to_string();
            if message.contains(super::REVIEW_TARGET_HEAD_CHANGED) {
                super::job::supersede_job(&mut current, Utc::now());
            } else {
                let failure = runtime_failure(&error);
                apply_review_failure(&mut current, failure);
            }
            (Some(ProjectReviewOutcome::Failed), None)
        }
    };
    let saved = ops
        .ops
        .save_claimed_project_review_job(current.clone(), owner.clone())
        .await;
    match saved {
        Ok(true) | Ok(false) => {
            if let Ok(Some(reloaded)) = ops
                .ops
                .load_project_review_job(ops.project_id, current.id)
                .await
            {
                current = reloaded;
            }
        }
        Err(error) => {
            tracing::warn!(job_id = %current.id, "failed to persist project review job transition: {error}");
            return Ok(true);
        }
    }
    if current.status.is_terminal() && current.lease_owner.as_deref() == Some(owner.as_str()) {
        cleanup_terminal_reviewer(ops, &current).await;
        release_terminal_lease(ops, &mut current, &owner).await;
    }
    project_job_state_projection(ops, &current, outcome, summary).await;
    Ok(true)
}

async fn settle_cancelled_claim(
    ops: &ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
    job_id: uuid::Uuid,
    owner: &str,
) -> bool {
    let Ok(Some(mut job)) = ops
        .ops
        .load_project_review_job(ops.project_id, job_id)
        .await
    else {
        return false;
    };
    if job.lease_owner.as_deref() != Some(owner) || job.active_run_id.is_some() {
        return false;
    }
    if job.status.is_terminal() {
        cleanup_terminal_reviewer(ops, &job).await;
        release_terminal_lease(ops, &mut job, owner).await;
    } else {
        // 不重复执行可能已经发出的提交；只释放租约，恢复原 Job 的准备或对账。
        super::job::release_interrupted_claim(&mut job, Utc::now());
        let _ = ops
            .ops
            .save_claimed_project_review_job(job.clone(), owner.to_owned())
            .await;
    }
    project_job_state_projection(ops, &job, None, None).await;
    false
}

fn apply_review_cycle_result(
    job: &mut ProjectReviewJobSummary,
    result: super::ProjectReviewCycleResult,
) -> (Option<ProjectReviewOutcome>, Option<String>) {
    let outcome = Some(result.outcome.clone());
    let summary = result.summary.clone();
    if job.submission_intent.is_some() && job.submission_receipt.is_none() {
        let error = result
            .error
            .clone()
            .or_else(|| {
                result
                    .failure
                    .as_ref()
                    .map(|failure| failure.message.clone())
            })
            .unwrap_or_else(|| {
                "GitHub review submission has no persisted receipt; reconciling the exact Job marker and head"
                    .to_string()
            });
        begin_review_reconciliation(job, Some(error));
        return (outcome, summary);
    }
    match result.outcome {
        ProjectReviewOutcome::ReviewSubmitted if job.submission_receipt.is_some() => {
            super::job::succeed_job(job, Utc::now());
        }
        ProjectReviewOutcome::ReviewSubmitted => {
            super::job::fail_job(
                job,
                ProjectReviewFailure {
                    category: ProjectReviewFailureCategory::Validation,
                    code: Some("missing_submission_receipt".to_string()),
                    http_status: None,
                    message:
                        "reviewer reported a submitted review without a persisted GitHub receipt"
                            .to_string(),
                    retry: mai_protocol::RetryDisposition::Permanent,
                },
                Utc::now(),
            );
        }
        ProjectReviewOutcome::NoEligiblePr => {
            super::job::succeed_job(job, Utc::now());
        }
        ProjectReviewOutcome::Failed => {
            let failure = result.failure.unwrap_or_else(|| {
                permanent_failure(
                    ProjectReviewFailureCategory::Validation,
                    result
                        .error
                        .unwrap_or_else(|| "reviewer reported failure".to_string()),
                )
            });
            apply_review_failure(job, failure);
        }
    }
    (outcome, summary)
}

async fn run_claimed_project_review_reconciliation(
    ops: &ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
    mut job: ProjectReviewJobSummary,
    owner: String,
) -> bool {
    let result = ops.ops.reconcile_project_review_job(job.clone()).await;
    match result {
        Ok(Some(_receipt)) => {
            if let Ok(Some(mut current)) = ops
                .ops
                .load_project_review_job(ops.project_id, job.id)
                .await
            {
                if current.lease_owner.as_deref() == Some(owner.as_str()) {
                    cleanup_terminal_reviewer(ops, &current).await;
                    release_terminal_lease(ops, &mut current, &owner).await;
                }
                project_job_state_projection(
                    ops,
                    &current,
                    Some(ProjectReviewOutcome::ReviewSubmitted),
                    None,
                )
                .await;
            }
        }
        result @ (Ok(None) | Err(_)) => {
            schedule_review_reconciliation(&mut job, result.as_ref().err());
            if let Ok(true) = ops
                .ops
                .save_claimed_project_review_job(job.clone(), owner.clone())
                .await
            {
                if let Ok(Some(mut current)) = ops
                    .ops
                    .load_project_review_job(ops.project_id, job.id)
                    .await
                    && current.status.is_terminal()
                    && current.lease_owner.as_deref() == Some(owner.as_str())
                {
                    cleanup_terminal_reviewer(ops, &current).await;
                    release_terminal_lease(ops, &mut current, &owner).await;
                }
                project_job_state_projection(ops, &job, None, None).await;
            }
        }
    }
    true
}

fn schedule_review_reconciliation(job: &mut ProjectReviewJobSummary, error: Option<&RuntimeError>) {
    let current_time = Utc::now();
    if job.status.is_terminal() {
        // 已撤销的 Job 只允许只读核对，不回到可执行状态；超时仍保留原意图。
        job.next_attempt_at = job
            .submission_intent
            .as_ref()
            .map(|intent| intent.created_at + TimeDelta::minutes(5))
            .filter(|deadline| *deadline > current_time)
            .map(|deadline| (current_time + TimeDelta::seconds(10)).min(deadline));
        job.lease_owner = None;
        job.lease_expires_at = None;
        job.updated_at = current_time;
        return;
    }

    if let Some(error) = error
        && let Some(delay) = crate::github::github_rate_limit_delay(error)
        && let Ok(delay) = TimeDelta::from_std(delay)
        && let Some(next_attempt_at) = current_time.checked_add_signed(delay)
    {
        begin_review_reconciliation(job, None);
        job.next_attempt_at = Some(next_attempt_at);
        job.failure = Some(runtime_failure(error));
        return;
    }
    let deadline = job
        .submission_intent
        .as_ref()
        .map(|intent| intent.created_at + TimeDelta::minutes(5))
        .unwrap_or(current_time);
    if current_time >= deadline {
        super::job::fail_job(
            job,
            permanent_failure(
                ProjectReviewFailureCategory::Github,
                error.map(ToString::to_string).unwrap_or_else(|| {
                    "GitHub review submission could not be reconciled within five minutes"
                        .to_string()
                }),
            ),
            current_time,
        );
        return;
    }
    begin_review_reconciliation(job, error.map(ToString::to_string));
}

fn begin_review_reconciliation(job: &mut ProjectReviewJobSummary, error: Option<String>) {
    let current_time = Utc::now();
    let deadline = job
        .submission_intent
        .as_ref()
        .map(|intent| intent.created_at + TimeDelta::minutes(5))
        .unwrap_or(current_time);
    let next_attempt_at = (current_time + TimeDelta::seconds(10)).min(deadline);
    let retry_after_ms = (next_attempt_at - current_time).num_milliseconds().max(0) as u64;
    job.status = mai_protocol::ProjectReviewJobStatus::Reconciling;
    job.next_attempt_at = Some(next_attempt_at);
    job.active_run_id = None;
    job.lease_owner = None;
    job.lease_expires_at = None;
    job.updated_at = current_time;
    if let Some(error) = error {
        job.failure = Some(ProjectReviewFailure {
            category: ProjectReviewFailureCategory::Github,
            code: None,
            http_status: None,
            message: error,
            retry: mai_protocol::RetryDisposition::Retryable {
                retry_after_ms: Some(retry_after_ms),
            },
        });
    }
}

async fn release_terminal_lease(
    ops: &ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
    job: &mut ProjectReviewJobSummary,
    owner: &str,
) {
    if job.lease_owner.as_deref() != Some(owner) {
        return;
    }
    job.lease_owner = None;
    job.lease_expires_at = None;
    job.updated_at = Utc::now();
    let _ = ops
        .ops
        .save_claimed_project_review_job(job.clone(), owner.to_string())
        .await;
}

pub(super) fn apply_review_failure(
    job: &mut ProjectReviewJobSummary,
    failure: ProjectReviewFailure,
) {
    if failure.retry.is_retryable() {
        super::job::schedule_retry(job, failure, Utc::now());
    } else {
        super::job::fail_job(job, failure, Utc::now());
    }
}

pub(super) fn runtime_failure(error: &RuntimeError) -> ProjectReviewFailure {
    let (category, code, http_status, retry) = match error {
        RuntimeError::Reference(error) => (
            ProjectReviewFailureCategory::Workspace,
            Some(error.code().to_string()),
            Some(error.http_status()),
            if error.retryable() {
                retryable_disposition(None)
            } else {
                mai_protocol::RetryDisposition::Permanent
            },
        ),
        RuntimeError::GithubUnavailable {
            status,
            retry_after,
            ..
        } => (
            ProjectReviewFailureCategory::Github,
            Some(
                if crate::github::github_rate_limit_delay(error).is_some() {
                    super::job::GITHUB_RATE_LIMIT_FAILURE
                } else {
                    "github_unavailable"
                }
                .to_string(),
            ),
            Some(status.as_u16()),
            retryable_disposition(retry_after.map(duration_millis)),
        ),
        RuntimeError::Http(error)
            if error.is_timeout()
                || error.is_connect()
                || error.is_request()
                || error.is_body() =>
        {
            (
                ProjectReviewFailureCategory::Github,
                Some("http_transport".to_string()),
                error.status().map(|status| status.as_u16()),
                retryable_disposition(None),
            )
        }
        RuntimeError::Docker(error) => match error {
            mai_docker::DockerError::NotAvailable(_)
            | mai_docker::DockerError::CommandFailed(_)
            | mai_docker::DockerError::Io(_)
            | mai_docker::DockerError::Cancelled => (
                ProjectReviewFailureCategory::Workspace,
                Some("docker_unavailable".to_string()),
                None,
                retryable_disposition(None),
            ),
            mai_docker::DockerError::Utf8(_)
            | mai_docker::DockerError::Json(_)
            | mai_docker::DockerError::InvalidImage(_)
            | mai_docker::DockerError::InvalidMount(_)
            | mai_docker::DockerError::UnsupportedCapability(_)
            | mai_docker::DockerError::EnvironmentReconfigurationRequired(_)
            | mai_docker::DockerError::UnexpectedExistingMount(_)
            | mai_docker::DockerError::EnvironmentNameConflict(_)
            | mai_docker::DockerError::EnvironmentStateMismatch(_)
            | mai_docker::DockerError::UnknownContainer(_)
            | mai_docker::DockerError::ProtectedContainer(_)
            | mai_docker::DockerError::InvalidWorkspaceExport(_) => (
                ProjectReviewFailureCategory::Validation,
                Some("invalid_workspace_configuration".to_string()),
                None,
                mai_protocol::RetryDisposition::Permanent,
            ),
        },
        RuntimeError::Model(error) => model_runtime_failure(error),
        RuntimeError::Store(_)
        | RuntimeError::Thread(_)
        | RuntimeError::SessionStore(_)
        | RuntimeError::ProjectReviewRunFinalization { .. }
        | RuntimeError::ProjectReviewTurnDrain { .. }
        | RuntimeError::PullRequestStateRefresh(_) => (
            ProjectReviewFailureCategory::Internal,
            Some("store_unavailable".to_string()),
            None,
            retryable_disposition(None),
        ),
        RuntimeError::Io(error) if io_error_is_retryable(error.kind()) => (
            ProjectReviewFailureCategory::Workspace,
            Some("workspace_io_unavailable".to_string()),
            None,
            retryable_disposition(None),
        ),
        RuntimeError::AgentBusy(_) | RuntimeError::TaskBusy(_) => (
            ProjectReviewFailureCategory::Internal,
            Some("runtime_busy".to_string()),
            None,
            retryable_disposition(None),
        ),
        RuntimeError::ProjectReviewerBusy(_) => (
            ProjectReviewFailureCategory::Internal,
            Some("reviewer_slot_busy".to_string()),
            None,
            retryable_disposition(None),
        ),
        RuntimeError::MissingContainer(_) => (
            ProjectReviewFailureCategory::Workspace,
            Some("workspace_container_missing".to_string()),
            None,
            retryable_disposition(None),
        ),
        RuntimeError::TurnCancelled => (
            ProjectReviewFailureCategory::Internal,
            Some("attempt_interrupted".to_string()),
            None,
            retryable_disposition(None),
        ),
        RuntimeError::InvalidInput(message)
            if super::project_review_error_is_retryable(message) =>
        {
            (
                ProjectReviewFailureCategory::Github,
                Some("transient_integration_error".to_string()),
                None,
                retryable_disposition(None),
            )
        }
        RuntimeError::AgentNotFound(_)
        | RuntimeError::TaskNotFound(_)
        | RuntimeError::ProjectNotFound(_)
        | RuntimeError::TimelineSourceChanged
        | RuntimeError::ProjectReviewRunNotFound(_)
        | RuntimeError::ProjectReviewJobNotFound(_)
        | RuntimeError::PullRequestNotOpen { .. }
        | RuntimeError::ThreadNotFound(_)
        | RuntimeError::ToolTraceNotFound { .. }
        | RuntimeError::TurnNotFound { .. }
        | RuntimeError::InvalidInput(_)
        | RuntimeError::Io(_)
        | RuntimeError::Http(_)
        | RuntimeError::Jwt(_) => (
            ProjectReviewFailureCategory::Validation,
            Some("permanent_runtime_error".to_string()),
            None,
            mai_protocol::RetryDisposition::Permanent,
        ),
    };
    ProjectReviewFailure {
        category,
        code,
        http_status,
        message: error.to_string(),
        retry,
    }
}

fn model_runtime_failure(
    error: &any_agent::model::PureError,
) -> (
    ProjectReviewFailureCategory,
    Option<String>,
    Option<u16>,
    mai_protocol::RetryDisposition,
) {
    match error {
        any_agent::model::PureError::Provider(failure) => (
            ProjectReviewFailureCategory::Provider,
            failure.code.clone(),
            failure.http_status,
            match failure.retry {
                any_agent::model::RetryDisposition::Retryable { retry_after_ms } => {
                    retryable_disposition(retry_after_ms)
                }
                any_agent::model::RetryDisposition::Permanent
                | any_agent::model::RetryDisposition::WaitUnrepresentable => {
                    mai_protocol::RetryDisposition::Permanent
                }
            },
        ),
        any_agent::model::PureError::ProviderCapacity { .. } => (
            ProjectReviewFailureCategory::ProviderCapacity,
            Some("provider_capacity".to_string()),
            None,
            retryable_disposition(None),
        ),
        any_agent::model::PureError::Io(_) | any_agent::model::PureError::HttpError(_) => (
            ProjectReviewFailureCategory::Provider,
            Some("provider_transport".to_string()),
            None,
            retryable_disposition(None),
        ),
        any_agent::model::PureError::Protocol(_) => (
            ProjectReviewFailureCategory::Protocol,
            Some("model_protocol_error".to_string()),
            None,
            mai_protocol::RetryDisposition::Permanent,
        ),
        any_agent::model::PureError::LlmError(_)
        | any_agent::model::PureError::ContextOverflow(_)
        | any_agent::model::PureError::ToolNotFound(_)
        | any_agent::model::PureError::ToolExecutionFailed { .. }
        | any_agent::model::PureError::AgentLimitReached { .. }
        | any_agent::model::PureError::AgentDepthLimitReached { .. }
        | any_agent::model::PureError::PermissionDenied(_)
        | any_agent::model::PureError::SandboxError(_)
        | any_agent::model::PureError::MemoryError(_)
        | any_agent::model::PureError::ConfigError(_)
        | any_agent::model::PureError::SerdeJson(_) => (
            ProjectReviewFailureCategory::Validation,
            Some("permanent_model_error".to_string()),
            None,
            mai_protocol::RetryDisposition::Permanent,
        ),
    }
}

fn retryable_disposition(retry_after_ms: Option<u64>) -> mai_protocol::RetryDisposition {
    mai_protocol::RetryDisposition::Retryable { retry_after_ms }
}

fn duration_millis(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

fn io_error_is_retryable(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::BrokenPipe
    )
}

fn permanent_failure(
    category: ProjectReviewFailureCategory,
    message: String,
) -> ProjectReviewFailure {
    ProjectReviewFailure {
        category,
        code: None,
        http_status: None,
        message,
        retry: mai_protocol::RetryDisposition::Permanent,
    }
}

async fn cleanup_terminal_reviewer(
    ops: &ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
    job: &ProjectReviewJobSummary,
) {
    let reviewer_id = match ops.ops.find_project_review_job_reviewer(job.clone()).await {
        Ok(reviewer_id) => reviewer_id,
        Err(error) => {
            tracing::warn!(job_id = %job.id, "failed to locate terminal reviewer's owner: {error}");
            return;
        }
    };
    if let Some(reviewer_id) = reviewer_id {
        match tokio::time::timeout(
            Duration::from_secs(2 * 60),
            ops.ops.delete_agent(reviewer_id),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(job_id = %job.id, reviewer_id = %reviewer_id, "failed to clean up terminal reviewer: {error}");
            }
            Err(_) => {
                tracing::warn!(job_id = %job.id, reviewer_id = %reviewer_id, "terminal reviewer cleanup exceeded two minutes");
            }
        }
    }
}

pub(super) async fn project_job_state_projection(
    ops: &ProjectReviewTaskContext<impl ProjectReviewWorkerOps>,
    job: &ProjectReviewJobSummary,
    outcome: Option<ProjectReviewOutcome>,
    summary: Option<String>,
) {
    refresh_project_review_job_projection(&ops.ops, ops.project_id, job, outcome, summary).await;
}

pub(crate) async fn refresh_project_review_job_projection(
    ops: &impl ProjectReviewWorkerOps,
    project_id: mai_protocol::ProjectId,
    changed_job: &ProjectReviewJobSummary,
    outcome: Option<ProjectReviewOutcome>,
    _summary: Option<String>,
) {
    if let Err(error) = ops
        .refresh_project_review_projection(project_id, outcome)
        .await
    {
        tracing::warn!(%project_id, job_id = %changed_job.id, %error, "无法刷新项目审查投影");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use mai_protocol::{
        ProjectReviewDecision, ProjectReviewJobStatus, ProjectReviewSubmissionIntent,
        ProjectReviewSubmissionReceipt,
    };
    use pretty_assertions::assert_eq;
    use reqwest::StatusCode;

    use super::*;

    #[test]
    fn submitted_result_requires_a_persisted_github_receipt() {
        let mut job = job();

        apply_review_cycle_result(&mut job, submitted_result());

        assert_eq!(ProjectReviewJobStatus::Failed, job.status);
        assert_eq!(
            Some("missing_submission_receipt"),
            job.failure
                .as_ref()
                .and_then(|failure| failure.code.as_deref())
        );
    }

    #[test]
    fn unresolved_submission_intent_reconciles_instead_of_trusting_agent_outcome() {
        let mut job = job_with_submission_intent();

        apply_review_cycle_result(&mut job, submitted_result());

        assert_eq!(ProjectReviewJobStatus::Reconciling, job.status);
        assert_eq!(None, job.active_run_id);
        assert_eq!(None, job.lease_owner);
        assert_eq!(None, job.lease_expires_at);
        assert!(job.next_attempt_at.is_some());
        assert_eq!(
            Some(mai_protocol::RetryDisposition::Retryable {
                retry_after_ms: Some(10_000),
            }),
            job.failure.as_ref().map(|failure| failure.retry.clone())
        );
    }

    #[test]
    fn unresolved_submission_intent_reconciles_after_reported_failure() {
        let mut job = job_with_submission_intent();
        let mut result = submitted_result();
        result.outcome = ProjectReviewOutcome::Failed;
        result.review_event = None;
        result.error = Some("sidecar timed out after sending the request".to_string());

        apply_review_cycle_result(&mut job, result);

        assert_eq!(ProjectReviewJobStatus::Reconciling, job.status);
        assert_eq!(
            Some((
                "sidecar timed out after sending the request".to_string(),
                mai_protocol::RetryDisposition::Retryable {
                    retry_after_ms: Some(10_000),
                },
            )),
            job.failure.map(|failure| (failure.message, failure.retry))
        );
    }

    #[test]
    fn expired_unresolved_submission_intent_still_gets_one_reconciliation_attempt() {
        let mut job = job_with_submission_intent();
        job.submission_intent
            .as_mut()
            .expect("submission intent")
            .created_at = Utc::now() - chrono::TimeDelta::minutes(10);

        apply_review_cycle_result(&mut job, submitted_result());

        assert_eq!(ProjectReviewJobStatus::Reconciling, job.status);
        assert_eq!(None, job.finished_at);
        assert!(job.next_attempt_at.is_some_and(|next| next <= Utc::now()));
    }

    #[test]
    fn persisted_receipt_makes_submitted_result_succeed() {
        let mut job = job();
        job.submission_receipt = Some(ProjectReviewSubmissionReceipt {
            github_review_id: 42,
            event: ProjectReviewDecision::Approve,
            head_sha: job.head_sha.clone(),
            html_url: None,
            submitted_at: Utc::now(),
        });

        apply_review_cycle_result(&mut job, submitted_result());

        assert_eq!(ProjectReviewJobStatus::Succeeded, job.status);
    }

    #[test]
    fn runtime_failure_preserves_structured_provider_capacity_retry() {
        let mut failure = any_agent::model::ProviderFailure::new(
            any_agent::model::ProviderFailureKind::ServiceBusy,
            "server is overloaded",
            any_agent::model::RetryDisposition::Retryable {
                retry_after_ms: Some(12_000),
            },
        );
        failure.code = Some("server_is_overloaded".to_owned());
        failure.http_status = Some(503);
        let error = RuntimeError::Model(failure.into());

        assert_eq!(
            ProjectReviewFailure {
                category: ProjectReviewFailureCategory::Provider,
                code: Some("server_is_overloaded".to_string()),
                http_status: Some(503),
                message: "model error: LLM provider error: server is overloaded".to_string(),
                retry: mai_protocol::RetryDisposition::Retryable {
                    retry_after_ms: Some(12_000),
                },
            },
            runtime_failure(&error)
        );
    }

    #[test]
    fn runtime_failure_preserves_model_protocol_category() {
        let error = RuntimeError::Model(any_agent::model::PureError::Protocol(
            "response.failed is missing error.message".to_string(),
        ));

        assert_eq!(
            ProjectReviewFailure {
                category: ProjectReviewFailureCategory::Protocol,
                code: Some("model_protocol_error".to_string()),
                http_status: None,
                message: "model error: protocol error: response.failed is missing error.message"
                    .to_string(),
                retry: mai_protocol::RetryDisposition::Permanent,
            },
            runtime_failure(&error)
        );
    }

    #[test]
    fn runtime_failure_preserves_github_retry_after() {
        let error = RuntimeError::GithubUnavailable {
            operation: "submit review".to_string(),
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "temporarily unavailable".to_string(),
            retry_after: Some(StdDuration::from_secs(9)),
        };

        let failure = runtime_failure(&error);

        assert_eq!(ProjectReviewFailureCategory::Github, failure.category);
        assert_eq!(Some(503), failure.http_status);
        assert_eq!(
            mai_protocol::RetryDisposition::Retryable {
                retry_after_ms: Some(9_000),
            },
            failure.retry
        );
    }

    #[test]
    fn runtime_failure_keeps_invalid_workspace_input_permanent() {
        let failure = runtime_failure(&RuntimeError::InvalidInput(
            "workspace source must be resolved before container startup".to_string(),
        ));

        assert_eq!(ProjectReviewFailureCategory::Validation, failure.category);
        assert_eq!(mai_protocol::RetryDisposition::Permanent, failure.retry);
    }

    #[test]
    fn runtime_failure_retries_occupied_reviewer_slot() {
        let reviewer_id = uuid::Uuid::new_v4();

        assert_eq!(
            ProjectReviewFailure {
                category: ProjectReviewFailureCategory::Internal,
                code: Some("reviewer_slot_busy".to_string()),
                http_status: None,
                message: format!("project reviewer slot is still occupied by agent: {reviewer_id}"),
                retry: mai_protocol::RetryDisposition::Retryable {
                    retry_after_ms: None,
                },
            },
            runtime_failure(&RuntimeError::ProjectReviewerBusy(reviewer_id))
        );
    }

    fn job() -> ProjectReviewJobSummary {
        super::super::job::new_project_review_job(super::super::job::NewProjectReviewJob {
            project_id: uuid::Uuid::new_v4(),
            pr: 42,
            head_sha: "head".to_string(),
            source: mai_protocol::ProjectReviewJobSource::Manual,
            delivery_id: None,
            reason: "test".to_string(),
        })
    }

    fn job_with_submission_intent() -> ProjectReviewJobSummary {
        let mut job = job();
        job.status = ProjectReviewJobStatus::SubmissionPending;
        job.submission_intent = Some(ProjectReviewSubmissionIntent {
            job_id: job.id,
            head_sha: job.head_sha.clone(),
            event: ProjectReviewDecision::Approve,
            body_hash: "sha256:body".to_string(),
            comment_count: 0,
            created_at: Utc::now(),
        });
        job
    }

    fn submitted_result() -> super::super::ProjectReviewCycleResult {
        super::super::ProjectReviewCycleResult {
            outcome: ProjectReviewOutcome::ReviewSubmitted,
            review_event: Some(ProjectReviewDecision::Approve),
            pr: Some(42),
            summary: Some("submitted".to_string()),
            error: None,
            failure: None,
        }
    }
}

#[cfg(test)]
mod shutdown_tests;

#[cfg(test)]
mod result_tests;
