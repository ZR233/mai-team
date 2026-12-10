use std::future::Future;

use mai_docker::ExecOutput;
use mai_store::{MaiStore, ProjectReviewSubmissionAdmission, ReviewSubmissionCaller};

use super::validation::{github_review_validation_failure, github_review_validation_rejection};
use super::*;

/// 只有持久化 Send 可以轮询写请求；对账分支仅调用只读 transport。
pub(super) async fn dispatch_review_submission<F>(
    store: &MaiStore,
    caller: ReviewSubmissionCaller,
    intent: ProjectReviewSubmissionIntent,
    secret: &str,
    admission_open: impl Fn() -> bool,
    send: impl Future<Output = Result<ExecOutput>>,
    reconcile: impl FnOnce(ProjectReviewSubmissionIntent) -> F,
) -> Result<GithubApiExecution>
where
    F: Future<Output = Result<Option<ProjectReviewSubmissionReceipt>>>,
{
    if !admission_open() {
        return Err(RuntimeError::TurnCancelled);
    }
    match store
        .record_project_review_submission_intent(caller, intent.clone())
        .await?
    {
        ProjectReviewSubmissionAdmission::Send => {}
        ProjectReviewSubmissionAdmission::Submitted(receipt) => {
            return github_receipt_execution(&receipt);
        }
        ProjectReviewSubmissionAdmission::Reconcile(pending) => {
            if let Some(receipt) = reconcile(pending).await? {
                return github_receipt_execution(&receipt);
            }
            return Err(RuntimeError::InvalidInput(format!(
                "GitHub review submission for job {} remains uncertain; reconciliation found no receipt yet",
                intent.job_id,
            )));
        }
    }
    if !admission_open() {
        // SQLite 写请求在停服前已进入等待；确定未发送也不另开第二次 POST。
        return Err(RuntimeError::TurnCancelled);
    }
    let output = match send.await {
        Ok(output) => output,
        Err(error) => {
            store
                .mark_project_review_submission_reconciling(intent.job_id, now())
                .await?;
            return Err(error);
        }
    };
    if output.status != 0 {
        let message = redact_secret(&format!("{}{}", output.stdout, output.stderr), secret);
        if github_inline_position_is_invalid(&output.stdout, &output.stderr)
            && intent.comment_count > 0
        {
            store
                .record_project_review_submission_rejection(
                    intent,
                    invalid_inline_position_failure(message.clone()),
                    now(),
                )
                .await?;
        } else if github_review_validation_rejection(&output.stdout, &output.stderr) {
            store
                .record_project_review_submission_rejection(
                    intent,
                    github_review_validation_failure(message.clone()),
                    now(),
                )
                .await?;
        } else {
            store
                .mark_project_review_submission_reconciling(intent.job_id, now())
                .await?;
        }
        return Err(RuntimeError::InvalidInput(format!(
            "GitHub review submit failed: {message}"
        )));
    }
    let receipt = match review_submission_receipt_from_response(&intent, &output.stdout) {
        Ok(receipt) => receipt,
        Err(error) => {
            store
                .mark_project_review_submission_reconciling(intent.job_id, now())
                .await?;
            return Err(error);
        }
    };
    store
        .record_project_review_submission_receipt(intent.job_id, receipt)
        .await?;
    Ok(GithubApiExecution::new(
        output.stdout,
        GithubOutputKind::Json,
    ))
}

/// Per-page GET 返回内容只在 marker 和 commit 同时匹配时才可作为持久化回执。
pub(super) async fn reconcile_review_receipt<F>(
    store: &MaiStore,
    intent: &ProjectReviewSubmissionIntent,
    fetch_page: impl Fn(u8) -> F,
) -> Result<Option<ProjectReviewSubmissionReceipt>>
where
    F: Future<Output = Result<Value>>,
{
    let marker = review_job_marker(intent.job_id);
    for page in 1..=10 {
        let reviews = fetch_page(page).await?;
        let reviews = reviews.as_array().ok_or_else(|| {
            RuntimeError::InvalidInput("GitHub reviews response is not an array".into())
        })?;
        if let Some(found) = reviews.iter().find(|review| {
            review
                .get("body")
                .and_then(Value::as_str)
                .is_some_and(|body| body.contains(&marker))
                && review.get("commit_id").and_then(Value::as_str) == Some(intent.head_sha.as_str())
        }) {
            let receipt = review_submission_receipt_from_value(intent, found)?;
            store
                .record_project_review_submission_receipt(intent.job_id, receipt.clone())
                .await?;
            return Ok(Some(receipt));
        }
        if reviews.len() < 100 {
            break;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
