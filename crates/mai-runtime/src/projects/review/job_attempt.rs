use std::future::Future;
use std::time::Duration;

use mai_protocol::{
    AgentId, ProjectReviewJobStatus, ProjectReviewJobSummary, ProjectReviewOutcome,
    ProjectReviewRunStatus, ProjectReviewRunSummary, now,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::ProjectReviewCycleResult;
use super::cycle::{
    ProjectReviewCycleOps, ReviewTimeoutKind, parse_reviewer_final_response,
    retryable_review_timeout_result,
};
use super::reviewer::PreparedProjectReviewer;
use super::reviewer::PreparedProjectReviewerImage;
use super::runs::FinishReviewRun;
use super::target::ProjectReviewRequest;
use crate::{Result, RuntimeError};

const REVIEW_CONTINUATION_PROMPT: &str = "在可重试中断后继续同一个 Pull Request 审查。继续将既有会话笔记作为仅追加的发现台账使用。如果上次生成被截断，先核对已完成的工具结果，分段处理剩余工作，避免重复输出长文本。提交前重新核验固定 PR head，不必重复已完成的调查。仅当某条 GitHub 审查同时指向固定 head 且包含系统提示词指定的精确 `mai-review-job:<current job UUID>` 标记，或者本逻辑 Job 的终审提交调用返回了不确定的网络结果且你正在核对时，才可视为本逻辑 Job 已提交审查。缺少该精确标记的既有审查（包括来自其他 Job 或其他 head 的审查）仅作上下文参考，不能履行本 Job。除非本 Job 已提交审查，或你已核实其精确标记与 head，否则绝不要返回 `review_submitted`。请完成审查并仅返回要求的最终 JSON 对象。";
const REVIEW_PREPARING_TIMEOUT: Duration = Duration::from_secs(16 * 60);
const REVIEW_CLEANUP_TIMEOUT: Duration = Duration::from_secs(2 * 60);

#[derive(Debug, PartialEq)]
struct AttemptCompletion {
    status: ProjectReviewRunStatus,
    outcome: Option<ProjectReviewOutcome>,
    review_event: Option<mai_protocol::ProjectReviewDecision>,
    summary: Option<String>,
    error: Option<String>,
    failure: Option<mai_protocol::ProjectReviewFailure>,
}

fn completion_for_persisted_submission(
    completion: AttemptCompletion,
    receipt: Option<&mai_protocol::ProjectReviewSubmissionReceipt>,
) -> AttemptCompletion {
    let Some(receipt) = receipt else {
        return completion;
    };
    AttemptCompletion {
        status: ProjectReviewRunStatus::Succeeded,
        outcome: Some(ProjectReviewOutcome::ReviewSubmitted),
        review_event: Some(receipt.event.clone()),
        summary: completion
            .summary
            .or_else(|| Some("GitHub review submission recorded.".to_string())),
        error: None,
        failure: None,
    }
}

/// 恢复点是否属于该 Job：按 SDK 记录的 source_turn_id 精确比对本期 Job 的
/// 历史 attempt turn，并要求该 attempt 的 PR 与 Job 一致。共享 reviewer agent
/// 的旧 checkpoint 不得被当前 Job 接管。
/// 恢复点归属判定结果。
pub(crate) enum ReviewerRecovery {
    /// 没有可接管的恢复点。
    None,
    /// 属于当前 Job，可以接管。
    Owned(mai_sessions::SavedRecovery),
    /// 有恢复点但无法证明属于当前 Job：不得静默在其上重发任务。
    Foreign { source_turn_id: String },
}

/// 恢复点是否属于该 Job。
///
/// 归属证据来自 SDK 记录的真实关系：`source_turn_id` 经终态输入的 `Consumed { turn_id }`
/// 映射回真实 input，再与该 Job 持久化的 attempt `input_id`/`turn_id` 比对；
/// 不解析 `input:<id>` 字符串，也不把两个 String 当关系。
pub(crate) fn recovery_ownership(
    job: &ProjectReviewJobSummary,
    reviewer_id: AgentId,
    attempts: &[mai_protocol::ProjectReviewRunSummary],
    state: &any_agent::AgentState,
    recovery: &mai_sessions::SavedRecovery,
) -> ReviewerRecovery {
    let Some(source_turn_id) = recovery.point.source_turn_id.clone() else {
        return ReviewerRecovery::Foreign {
            source_turn_id: String::new(),
        };
    };
    if job.reviewer_agent_id != Some(reviewer_id) {
        return ReviewerRecovery::Foreign { source_turn_id };
    }
    let input_of_turn = crate::session_continuation::input_for_turn(state, &source_turn_id);
    let owned = attempts.iter().any(|attempt| {
        attempt.reviewer_agent_id == Some(reviewer_id)
            && attempt.pr.is_none_or(|pr| pr == job.pr)
            && (attempt.turn_id.as_deref() == Some(source_turn_id.as_str())
                || (input_of_turn.is_some() && attempt.input_id == input_of_turn))
    });
    if owned {
        ReviewerRecovery::Owned(recovery.clone())
    } else {
        ReviewerRecovery::Foreign { source_turn_id }
    }
}

/// 为持久化 review job 执行一次 continuation turn 所需的边界。
pub(crate) trait ProjectReviewJobAttemptOps:
    ProjectReviewCycleOps + super::eligibility::ProjectReviewEligibilityOps
{
    /// 读取审查会话装配前的保存态恢复点；装配会刷新 SDK 的恢复点身份与运行代。
    fn saved_project_reviewer_recovery(
        &self,
        reviewer_id: AgentId,
        job: &ProjectReviewJobSummary,
    ) -> impl Future<Output = Result<ReviewerRecovery>> + Send;

    /// 由持 Job 租约的 worker 接管恢复，返回 SDK 实际新建的续跑 turn 身份。
    fn resume_project_reviewer_turn(
        &self,
        reviewer_id: AgentId,
        recovery: mai_sessions::SavedRecovery,
    ) -> impl Future<Output = Result<Option<mai_protocol::TurnId>>> + Send;

    /// 读取 Job 的最新持久化状态，用于让提交回执覆盖随后到达的取消或关闭结果。
    fn load_project_review_job(
        &self,
        project_id: mai_protocol::ProjectId,
        job_id: Uuid,
    ) -> impl Future<Output = Result<Option<ProjectReviewJobSummary>>> + Send;

    fn save_claimed_project_review_job(
        &self,
        job: ProjectReviewJobSummary,
        owner: String,
    ) -> impl Future<Output = Result<bool>> + Send;

    /// 原子递增不可变 attempt 计数并创建对应的初始 Run。
    fn begin_claimed_project_review_attempt(
        &self,
        job_id: Uuid,
        owner: String,
        run_id: Uuid,
        started_at: chrono::DateTime<chrono::Utc>,
    ) -> impl Future<Output = Result<ProjectReviewJobSummary>> + Send;

    fn resume_project_reviewer(
        &self,
        job: ProjectReviewJobSummary,
        reviewer_id: AgentId,
    ) -> impl Future<Output = Result<PreparedProjectReviewer>> + Send;

    fn prepare_project_reviewer_image(
        &self,
        project_id: mai_protocol::ProjectId,
    ) -> impl Future<Output = Result<PreparedProjectReviewerImage>> + Send;

    fn prepare_project_reviewer_with_image(
        &self,
        project_id: mai_protocol::ProjectId,
        run_id: Uuid,
        request: ProjectReviewRequest,
        docker_image: String,
    ) -> impl Future<Output = Result<PreparedProjectReviewer>> + Send;

    fn cleanup_timed_out_review_preparation(
        &self,
        job: ProjectReviewJobSummary,
    ) -> impl Future<Output = Result<()>> + Send;

    fn refresh_project_review_job_projection(
        &self,
        job: ProjectReviewJobSummary,
    ) -> impl Future<Output = ()> + Send;
}

pub(crate) async fn run_project_review_job_attempt(
    ops: &impl ProjectReviewJobAttemptOps,
    mut job: ProjectReviewJobSummary,
    owner: String,
    cancellation_token: CancellationToken,
) -> Result<ProjectReviewCycleResult> {
    let run_id = Uuid::new_v4();
    job = ops
        .begin_claimed_project_review_attempt(job.id, owner.clone(), run_id, now())
        .await?;

    if cancellation_token.is_cancelled() {
        finish_attempt(
            ops,
            &job,
            run_id,
            None,
            AttemptCompletion {
                status: ProjectReviewRunStatus::Interrupted,
                outcome: None,
                review_event: None,
                summary: None,
                error: Some("review interrupted".to_string()),
                failure: None,
            },
        )
        .await?;
        return Err(RuntimeError::TurnCancelled);
    }

    let continuing = job.reviewer_agent_id.is_some();
    // 恢复点必须在装配前读取：SDK 激活会把 Current 的恢复点刷新成新身份与新运行代。
    // 只有 SDK 明确记录的停服中断才进入接管路径；用户停止、步数上限与失败一律不复活。
    let saved_recovery = match job.reviewer_agent_id {
        Some(reviewer_id) => {
            match ops
                .saved_project_reviewer_recovery(reviewer_id, &job)
                .await?
            {
                ReviewerRecovery::None => None,
                ReviewerRecovery::Owned(recovery)
                    if crate::session_continuation::resumable(&recovery) =>
                {
                    Some(recovery)
                }
                ReviewerRecovery::Owned(_) => None,
                // 有恢复点却无法证明属于本 Job：不得静默在其上重发完整任务。
                ReviewerRecovery::Foreign { source_turn_id } => {
                    return Err(RuntimeError::InvalidInput(format!(
                        "review checkpoint `{source_turn_id}` does not belong to job `{}` (PR #{})",
                        job.id, job.pr
                    )));
                }
            }
        }
        None => None,
    };
    let prepare = async {
        match job.reviewer_agent_id {
            Some(reviewer_id) => ops.resume_project_reviewer(job.clone(), reviewer_id).await,
            None => {
                let image = ops.prepare_project_reviewer_image(job.project_id).await?;
                job.environment_warning = image.environment_warning;
                job.updated_at = now();
                save_claimed_job(ops, &job, &owner).await?;
                ops.prepare_project_reviewer_with_image(
                    job.project_id,
                    job.id,
                    ProjectReviewRequest {
                        pr: job.pr,
                        head_sha_hint: Some(job.head_sha.clone()),
                    },
                    image.docker_image,
                )
                .await
            }
        }
    };
    let prepared = tokio::select! {
        prepared = tokio::time::timeout(REVIEW_PREPARING_TIMEOUT, prepare) => prepared,
        _ = cancellation_token.cancelled() => {
            finish_attempt(
                ops,
                &job,
                run_id,
                job.reviewer_agent_id,
                AttemptCompletion {
                    status: ProjectReviewRunStatus::Interrupted,
                    outcome: None,
                    review_event: None,
                    summary: None,
                    error: Some("review interrupted while preparing".to_string()),
                    failure: None,
                },
            )
            .await?;
            return Err(RuntimeError::TurnCancelled);
        }
    };
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(_) => {
            if job.reviewer_agent_id.is_none() {
                let _ = tokio::time::timeout(
                    REVIEW_CLEANUP_TIMEOUT,
                    ops.cleanup_timed_out_review_preparation(job.clone()),
                )
                .await;
            }
            let result = retryable_review_timeout_result(ReviewTimeoutKind::Preparation);
            finish_attempt(
                ops,
                &job,
                run_id,
                job.reviewer_agent_id,
                AttemptCompletion {
                    status: ProjectReviewRunStatus::RetryableFailed,
                    outcome: Some(result.outcome.clone()),
                    review_event: None,
                    summary: result.summary.clone(),
                    error: result.error.clone(),
                    failure: result.failure.clone(),
                },
            )
            .await?;
            return Ok(result);
        }
    };
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            let failure = super::job_worker::runtime_failure(&error);
            let status = if failure.retry.is_retryable() {
                ProjectReviewRunStatus::RetryableFailed
            } else {
                ProjectReviewRunStatus::PermanentFailed
            };
            finish_attempt(
                ops,
                &job,
                run_id,
                job.reviewer_agent_id,
                AttemptCompletion {
                    status,
                    outcome: Some(ProjectReviewOutcome::Failed),
                    review_event: None,
                    summary: None,
                    error: Some(error.to_string()),
                    failure: Some(failure),
                },
            )
            .await?;
            return Err(error);
        }
    };
    let reviewer_id = prepared.agent.id;
    job.reviewer_agent_id = Some(reviewer_id);
    job.status = ProjectReviewJobStatus::Running;
    job.updated_at = now();
    save_claimed_job(ops, &job, &owner).await?;
    ops.refresh_project_review_job_projection(job.clone()).await;

    let started_at = ops
        .load_project_review_run(job.project_id, run_id)
        .await?
        .map_or_else(now, |run| run.summary.started_at);
    ops.save_project_review_run_status(ProjectReviewRunSummary {
        id: run_id,
        job_id: Some(job.id),
        attempt_index: job.attempt_count,
        project_id: job.project_id,
        reviewer_agent_id: Some(reviewer_id),
        input_id: None,
        turn_id: None,
        started_at,
        finished_at: None,
        status: ProjectReviewRunStatus::Running,
        outcome: None,
        review_event: None,
        pr: Some(job.pr),
        summary: None,
        error: None,
        failure: None,
        usage: Default::default(),
        history_status: Default::default(),
        history_archive_id: None,
        history_archived_at: None,
    })
    .await?;

    let result = execute_turn(
        ops,
        &job,
        run_id,
        reviewer_id,
        prepared,
        continuing,
        saved_recovery,
        &cancellation_token,
    )
    .await;
    if matches!(result, Err(RuntimeError::ProjectReviewTurnDrain { .. })) {
        // 无法证实 SDK 收尾：不归档、不释放 active Run 或租约。
        return result;
    }
    match &result {
        Ok(cycle) => {
            let status = if cycle.outcome == ProjectReviewOutcome::CiEvidenceIncomplete {
                ProjectReviewRunStatus::Completed
            } else if cycle.outcome == ProjectReviewOutcome::Failed {
                if cycle
                    .failure
                    .as_ref()
                    .is_some_and(|failure| failure.retry.is_retryable())
                {
                    ProjectReviewRunStatus::RetryableFailed
                } else {
                    ProjectReviewRunStatus::PermanentFailed
                }
            } else {
                ProjectReviewRunStatus::Succeeded
            };
            finish_attempt(
                ops,
                &job,
                run_id,
                Some(reviewer_id),
                AttemptCompletion {
                    status,
                    outcome: Some(cycle.outcome.clone()),
                    review_event: cycle.review_event.clone(),
                    summary: cycle.summary.clone(),
                    error: cycle.error.clone(),
                    failure: cycle.failure.clone(),
                },
            )
            .await?;
        }
        Err(error) => {
            let failure = (!matches!(error, RuntimeError::TurnCancelled))
                .then(|| super::job_worker::runtime_failure(error));
            let status = match failure.as_ref() {
                None => ProjectReviewRunStatus::Interrupted,
                Some(failure) if failure.retry.is_retryable() => {
                    ProjectReviewRunStatus::RetryableFailed
                }
                Some(_) => ProjectReviewRunStatus::PermanentFailed,
            };
            finish_attempt(
                ops,
                &job,
                run_id,
                Some(reviewer_id),
                AttemptCompletion {
                    status,
                    outcome: Some(ProjectReviewOutcome::Failed),
                    review_event: None,
                    summary: None,
                    error: Some(error.to_string()),
                    failure,
                },
            )
            .await?;
        }
    }
    result
}

/// 无恢复点时按既有规则起一轮：首次尝试发完整审查 prompt，后续尝试只发续接语。
async fn start_reviewer_turn_with_message(
    ops: &impl ProjectReviewJobAttemptOps,
    job: &ProjectReviewJobSummary,
    reviewer_id: AgentId,
    prepared: &PreparedProjectReviewer,
    continuing: bool,
) -> Result<mai_protocol::TurnId> {
    let message = if continuing {
        REVIEW_CONTINUATION_PROMPT.to_string()
    } else {
        ops.project_reviewer_initial_message(
            job.project_id,
            reviewer_id,
            prepared.target.clone(),
            prepared.project_revision.clone(),
        )
        .await?
    };
    ops.start_reviewer_turn(reviewer_id, message).await
}

async fn execute_turn(
    ops: &impl ProjectReviewJobAttemptOps,
    job: &ProjectReviewJobSummary,
    run_id: Uuid,
    reviewer_id: AgentId,
    prepared: PreparedProjectReviewer,
    continuing: bool,
    saved_recovery: Option<mai_sessions::SavedRecovery>,
    cancellation_token: &CancellationToken,
) -> Result<ProjectReviewCycleResult> {
    if cancellation_token.is_cancelled() {
        return Err(RuntimeError::TurnCancelled);
    }
    // 身份沿用产生它的那一层：续跑轮是 SDK 新建的 turn，普通轮是受理输入。
    let identity = match saved_recovery {
        Some(recovery) => match ops
            .resume_project_reviewer_turn(reviewer_id, recovery)
            .await?
        {
            Some(turn_id) => {
                tracing::info!(
                    reviewer_id = %reviewer_id,
                    turn_id = %turn_id,
                    "审查 attempt 由 SDK 恢复点接管，未重发审查 prompt"
                );
                crate::projects::review::identity::ReviewTurnIdentity::Turn(turn_id)
            }
            None => crate::projects::review::identity::ReviewTurnIdentity::Input(
                start_reviewer_turn_with_message(ops, job, reviewer_id, &prepared, continuing)
                    .await?,
            ),
        },
        None => crate::projects::review::identity::ReviewTurnIdentity::Input(
            start_reviewer_turn_with_message(ops, job, reviewer_id, &prepared, continuing).await?,
        ),
    };
    let bound = match &identity {
        crate::projects::review::identity::ReviewTurnIdentity::Input(input_id) => {
            ops.bind_project_review_run_input(job.project_id, run_id, reviewer_id, input_id.clone())
                .await
        }
        crate::projects::review::identity::ReviewTurnIdentity::Turn(turn_id) => {
            ops.bind_project_review_run_turn(job.project_id, run_id, reviewer_id, turn_id.clone())
                .await
        }
    };
    if let Err(error) = bound {
        // 身份即使尚未成功落盘，也已被 SDK 受理；不能丢弃这个已知控制目标。
        ops.cancel_reviewer_turn(reviewer_id, &identity).await?;
        return Err(error);
    }
    let wait_outcome = ops
        .wait_agent_turn(reviewer_id, &identity, cancellation_token)
        .await?;
    if wait_outcome.last_turn_cancelled() && cancellation_token.is_cancelled() {
        return Err(RuntimeError::TurnCancelled);
    }
    let result = match super::project_review_cycle_result_for_wait_outcome(&wait_outcome) {
        Some(result) => result,
        None => {
            parse_reviewer_final_response(ops, reviewer_id, &identity, cancellation_token).await?
        }
    };
    let validated = validate_attempt_result(ops, reviewer_id, job, result).await;
    if cancellation_token.is_cancelled() {
        // 终态读取与停服也可能交错；仍须检查该轮是否留下正在收尾的工具。
        ops.cancel_reviewer_turn(reviewer_id, &identity).await?;
        return Err(RuntimeError::TurnCancelled);
    }
    validated
}

async fn validate_attempt_result(
    ops: &impl ProjectReviewJobAttemptOps,
    reviewer_id: AgentId,
    job: &ProjectReviewJobSummary,
    result: ProjectReviewCycleResult,
) -> Result<ProjectReviewCycleResult> {
    if ops.reviewer_target_is_stale(reviewer_id).await? {
        return Err(RuntimeError::InvalidInput(format!(
            "{} for PR #{}",
            super::REVIEW_TARGET_HEAD_CHANGED,
            job.pr
        )));
    }
    if result.pr.is_some_and(|reported_pr| reported_pr != job.pr) {
        return Err(RuntimeError::InvalidInput(format!(
            "reviewer reported PR #{} while the prepared target is PR #{}",
            result.pr.unwrap_or_default(),
            job.pr
        )));
    }
    if result.outcome == ProjectReviewOutcome::ClosedWithComment {
        super::closure::verify(ops, job).await?;
    }
    Ok(result)
}

async fn save_claimed_job(
    ops: &impl ProjectReviewJobAttemptOps,
    job: &ProjectReviewJobSummary,
    owner: &str,
) -> Result<()> {
    if ops
        .save_claimed_project_review_job(job.clone(), owner.to_string())
        .await?
    {
        return Ok(());
    }
    Err(RuntimeError::InvalidInput(format!(
        "review job {} lease is no longer owned by {owner}",
        job.id
    )))
}

async fn finish_attempt(
    ops: &impl ProjectReviewJobAttemptOps,
    job: &ProjectReviewJobSummary,
    run_id: Uuid,
    reviewer_agent_id: Option<AgentId>,
    completion: AttemptCompletion,
) -> Result<()> {
    finish_attempt_inner(ops, job, run_id, reviewer_agent_id, completion)
        .await
        .map_err(|source| RuntimeError::ProjectReviewRunFinalization {
            run_id,
            source: Box::new(source),
        })
}

async fn finish_attempt_inner(
    ops: &impl ProjectReviewJobAttemptOps,
    job: &ProjectReviewJobSummary,
    run_id: Uuid,
    reviewer_agent_id: Option<AgentId>,
    completion: AttemptCompletion,
) -> Result<()> {
    let receipt = match ops.load_project_review_job(job.project_id, job.id).await {
        Ok(Some(current)) => current.submission_receipt,
        Ok(None) => {
            return Err(RuntimeError::InvalidInput(format!(
                "review job {} disappeared before attempt {run_id} finished",
                job.id
            )));
        }
        Err(error) => return Err(error),
    };
    let completion = completion_for_persisted_submission(completion, receipt.as_ref());
    ops.finish_project_review_run(FinishReviewRun {
        run_id,
        project_id: job.project_id,
        reviewer_agent_id,
        status: completion.status,
        outcome: completion.outcome,
        review_event: completion.review_event,
        pr: Some(job.pr),
        summary_text: completion.summary,
        error: completion.error,
        failure: completion.failure,
    })
    .await
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use mai_protocol::{ProjectReviewDecision, ProjectReviewSubmissionReceipt};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn continuation_requires_the_current_job_marker_before_claiming_submission() {
        assert!(
            REVIEW_CONTINUATION_PROMPT.contains("精确 `mai-review-job:<current job UUID>` 标记")
        );
        assert!(REVIEW_CONTINUATION_PROMPT.contains("缺少该精确标记的既有审查"));
        assert!(REVIEW_CONTINUATION_PROMPT.contains(
            "除非本 Job 已提交审查，或你已核实其精确标记与 head，否则绝不要返回 `review_submitted`"
        ));
    }

    #[test]
    fn persisted_submission_receipt_wins_over_late_agent_close() {
        let receipt = ProjectReviewSubmissionReceipt {
            github_review_id: 42,
            event: ProjectReviewDecision::RequestChanges,
            head_sha: "head".to_string(),
            html_url: Some("https://example.test/review/42".to_string()),
            submitted_at: Utc::now(),
        };
        let interrupted = AttemptCompletion {
            status: ProjectReviewRunStatus::PermanentFailed,
            outcome: Some(ProjectReviewOutcome::Failed),
            review_event: None,
            summary: None,
            error: Some("agent_close_requested".to_string()),
            failure: Some(mai_protocol::ProjectReviewFailure {
                category: mai_protocol::ProjectReviewFailureCategory::Provider,
                code: None,
                http_status: None,
                message: "agent_close_requested".to_string(),
                retry: mai_protocol::RetryDisposition::Permanent,
            }),
        };

        assert_eq!(
            completion_for_persisted_submission(interrupted, Some(&receipt)),
            AttemptCompletion {
                status: ProjectReviewRunStatus::Succeeded,
                outcome: Some(ProjectReviewOutcome::ReviewSubmitted),
                review_event: Some(ProjectReviewDecision::RequestChanges),
                summary: Some("GitHub review submission recorded.".to_string()),
                error: None,
                failure: None,
            }
        );
    }
}
