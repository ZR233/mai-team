//! 已有审查明确报告缺证据时，只有同一 head 上的新结果才能唤醒它。
//! 普通 CI 观察仍遵循既有规则，已跳过的矩阵项不会阻止首次审查。
use mai_protocol::ProjectReviewSkipReason;
use mai_store::ProjectReviewCiWatch;

use super::{
    CandidateChecks, EvaluatedProjectReviewPr, GithubCheckRun, GithubStatusContext,
    ProjectReviewEligibilityOps, classify, fetch_candidate,
};
use crate::Result;

impl CandidateChecks {
    pub(super) fn observe_run(&mut self, run: GithubCheckRun) {
        if run.status.as_deref() == Some("completed")
            && matches!(
                run.conclusion.as_deref(),
                Some("success" | "failure" | "timed_out")
            )
        {
            self.latest_evidence_at = self.latest_evidence_at.max(run.completed_at);
        }
        self.push(run.name, run.status, run.conclusion);
    }

    pub(super) fn observe_status(&mut self, status: GithubStatusContext) {
        if matches!(
            status.state.as_deref(),
            Some("success" | "failure" | "error")
        ) {
            self.latest_evidence_at = self.latest_evidence_at.max(status.updated_at);
        }
        self.push(status.context, status.state, None);
    }
}

pub(crate) async fn evaluate_watch(
    ops: &impl ProjectReviewEligibilityOps,
    watch: &ProjectReviewCiWatch,
) -> Result<EvaluatedProjectReviewPr> {
    let (candidate, identity) = fetch_candidate(ops, watch.project_id, watch.pr, None).await?;
    if candidate.head_sha.as_deref().is_none_or(str::is_empty)
        && candidate.state.as_deref() == Some("open")
    {
        return Err(crate::RuntimeError::InvalidInput(
            "复核 CI 时 GitHub 未返回当前提交".into(),
        ));
    }
    let latest = candidate.latest_ci_evidence_at;
    let mut evaluated = classify(identity.user_id, candidate);
    if evaluated.skip_reason.is_none()
        && evaluated.head_sha.as_deref() == Some(watch.head_sha.as_str())
        && let Some(since) = watch.evidence_since()
        && latest.is_none_or(|at| at <= since)
    {
        evaluated.skip_reason = Some(ProjectReviewSkipReason::CiPending);
    }
    Ok(evaluated)
}
