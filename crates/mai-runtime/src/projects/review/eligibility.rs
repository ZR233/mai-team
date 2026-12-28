use std::future::Future;

use chrono::{DateTime, Utc};
use mai_protocol::{ProjectId, ProjectReviewSkipReason, ProjectSummary};
use serde::Deserialize;
use serde_json::Value;

mod evidence;
pub(crate) use evidence::evaluate_watch;

use super::selection::{
    CheckSignal, PullRequestCandidate, PullRequestReview, ReviewEligibilityDecision,
    is_pending_ci_state, review_eligibility,
};
use crate::github::github_path_segment;
use crate::{Result, RuntimeError};

pub(crate) const SELECTOR_PAGE_SIZE: u64 = 20;
const REVIEW_PAGE_SIZE: u64 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectReviewIdentity {
    pub(crate) user_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedProjectReviewPr {
    pub(crate) pr: u64,
    pub(crate) head_sha: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EvaluatedProjectReviewPr {
    pub(crate) pr: u64,
    pub(crate) head_sha: Option<String>,
    pub(crate) skip_reason: Option<ProjectReviewSkipReason>,
}

/// 提供判断项目 PR 是否满足自动审查条件所需的只读 GitHub 数据。
///
/// 实现方只能读取项目和 GitHub 信息，不能入队审查、创建 agent、提交 GitHub
/// review 或修改仓库。调用方在共享 selector 规则完成后自行决定如何处理合格 PR。
pub(crate) trait ProjectReviewEligibilityOps: Send + Sync {
    fn project_summary(
        &self,
        project_id: ProjectId,
    ) -> impl Future<Output = Result<ProjectSummary>> + Send;

    fn project_review_identity(
        &self,
        project_id: ProjectId,
    ) -> impl Future<Output = Result<ProjectReviewIdentity>> + Send;

    fn github_api_get_json(
        &self,
        project_id: ProjectId,
        path: String,
    ) -> impl Future<Output = Result<Value>> + Send;
}

#[cfg(test)]
pub(crate) async fn select_project_review_pr(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    pr: u64,
    head_sha_hint: Option<String>,
) -> Result<Option<SelectedProjectReviewPr>> {
    let evaluated = evaluate_project_review_pr(ops, project_id, pr, head_sha_hint).await?;
    Ok(evaluated
        .skip_reason
        .is_none()
        .then_some(SelectedProjectReviewPr {
            pr: evaluated.pr,
            head_sha: evaluated.head_sha,
        }))
}

pub(crate) async fn evaluate_project_review_pr(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    pr: u64,
    head_sha_hint: Option<String>,
) -> Result<EvaluatedProjectReviewPr> {
    let (candidate, identity) = fetch_candidate(ops, project_id, pr, head_sha_hint).await?;
    Ok(classify(identity.user_id, candidate))
}

async fn fetch_candidate(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    pr: u64,
    head_sha_hint: Option<String>,
) -> Result<(PullRequestCandidate, ProjectReviewIdentity)> {
    if pr == 0 {
        return Err(RuntimeError::InvalidInput(
            "pull request number must be greater than zero".to_string(),
        ));
    }
    let summary = ops.project_summary(project_id).await?;
    let identity = ops.project_review_identity(project_id).await?;
    let owner = github_path_segment(&summary.owner);
    let repo = github_path_segment(&summary.repo);
    let pull_request = GithubPullRequest {
        number: pr,
        state: None,
        draft: false,
        user: None,
        head: head_sha_hint.map(|sha| GithubPullRequestHead { sha: Some(sha) }),
    };
    let candidate = pull_request_candidate(ops, project_id, &owner, &repo, &pull_request).await?;
    Ok((candidate, identity))
}

pub(super) async fn list_open_pull_requests(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    owner: &str,
    repo: &str,
    page: u64,
) -> Result<Vec<GithubPullRequest>> {
    let path = format!(
        "/repos/{owner}/{repo}/pulls?state=open&sort=created&direction=asc&per_page={SELECTOR_PAGE_SIZE}&page={page}"
    );
    let value = ops.github_api_get_json(project_id, path).await?;
    decode_github_json(value, "list open pull requests")
}

pub(super) async fn pull_request_candidate(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    owner: &str,
    repo: &str,
    pull_request: &GithubPullRequest,
) -> Result<PullRequestCandidate> {
    let detail = pull_request_detail(ops, project_id, owner, repo, pull_request.number).await?;
    let number = detail.number;
    let head_sha = detail.head_sha().or_else(|| pull_request.head_sha());
    if detail.draft
        || detail
            .state
            .as_deref()
            .is_some_and(|state| !state.eq_ignore_ascii_case("open"))
    {
        return Ok(PullRequestCandidate {
            number,
            author_login: detail.author_login(),
            state: detail.state.clone(),
            draft: detail.draft,
            head_sha,
            latest_commit_at: None,
            reviews: Vec::new(),
            latest_ci_evidence_at: None,
            check_signals: Vec::new(),
            combined_status_state: None,
        });
    }
    let checks = match head_sha.as_deref() {
        Some(head_sha) => check_signals(ops, project_id, owner, repo, head_sha).await?,
        None => CandidateChecks::default(),
    };
    let ci_pending = checks.has_running_ci();
    let mut candidate = PullRequestCandidate {
        number,
        author_login: detail.author_login(),
        state: detail.state.clone(),
        draft: false,
        head_sha,
        latest_commit_at: None,
        reviews: Vec::new(),
        latest_ci_evidence_at: checks.latest_evidence_at,
        check_signals: checks.signals,
        combined_status_state: checks.combined_status_state,
    };
    // 沿用 selector 的 CI 规则；待定时无需读取 reviews 和 commit。
    if ci_pending {
        return Ok(candidate);
    }
    candidate.reviews = pull_request_reviews(ops, project_id, owner, repo, number).await?;
    candidate.latest_commit_at = match candidate.head_sha.as_deref() {
        Some(head_sha) => commit_time(ops, project_id, owner, repo, head_sha).await?,
        None => None,
    };
    Ok(candidate)
}

pub(super) async fn evaluate_project_review_pull_request(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    owner: &str,
    repo: &str,
    reviewer_user_id: u64,
    pull_request: &GithubPullRequest,
) -> Result<EvaluatedProjectReviewPr> {
    let candidate = pull_request_candidate(ops, project_id, owner, repo, pull_request).await?;
    Ok(classify(reviewer_user_id, candidate))
}

fn classify(reviewer_user_id: u64, candidate: PullRequestCandidate) -> EvaluatedProjectReviewPr {
    let pr = candidate.number;
    let head_sha = candidate.head_sha.clone();
    match review_eligibility(reviewer_user_id, candidate) {
        ReviewEligibilityDecision::Eligible(selection) => EvaluatedProjectReviewPr {
            pr: selection.pr,
            head_sha: selection.head_sha,
            skip_reason: None,
        },
        ReviewEligibilityDecision::Ineligible(reason) => EvaluatedProjectReviewPr {
            pr,
            head_sha,
            skip_reason: Some(reason),
        },
    }
}

async fn pull_request_detail(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    owner: &str,
    repo: &str,
    pr: u64,
) -> Result<GithubPullRequest> {
    let path = format!("/repos/{owner}/{repo}/pulls/{pr}");
    let value = ops.github_api_get_json(project_id, path).await?;
    decode_github_json(value, "get pull request")
}

async fn pull_request_reviews(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    owner: &str,
    repo: &str,
    pr: u64,
) -> Result<Vec<PullRequestReview>> {
    let mut page = 1_u64;
    let mut all_reviews = Vec::new();
    loop {
        let path = format!(
            "/repos/{owner}/{repo}/pulls/{pr}/reviews?per_page={REVIEW_PAGE_SIZE}&page={page}"
        );
        let value = ops.github_api_get_json(project_id, path).await?;
        let reviews: Vec<GithubPullRequestReview> =
            decode_github_json(value, "list pull request reviews")?;
        let last_page = reviews.len() < REVIEW_PAGE_SIZE as usize;
        all_reviews.extend(reviews.into_iter().map(|review| PullRequestReview {
            author_user_id: review.user.map(|user| user.id),
            state: review.state,
            submitted_at: review.submitted_at,
            commit_id: review.commit_id,
        }));
        if last_page {
            return Ok(all_reviews);
        }
        page += 1;
    }
}

async fn commit_time(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    owner: &str,
    repo: &str,
    head_sha: &str,
) -> Result<Option<DateTime<Utc>>> {
    let path = format!(
        "/repos/{owner}/{repo}/commits/{}",
        github_path_segment(head_sha)
    );
    let value = ops.github_api_get_json(project_id, path).await?;
    let commit: GithubCommit = decode_github_json(value, "get commit")?;
    Ok(commit
        .commit
        .and_then(|commit| commit.committer.or(commit.author))
        .and_then(|person| person.date))
}

/// 详情按观察记录绑定的提交查询，不接受任意仓库或提交作为代理请求。
pub(crate) async fn pending_checks(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    head: &str,
) -> Result<Vec<mai_protocol::PendingReviewCheck>> {
    let project = ops.project_summary(project_id).await?;
    Ok(check_signals(
        ops,
        project_id,
        &github_path_segment(&project.owner),
        &github_path_segment(&project.repo),
        head,
    )
    .await?
    .pending)
}

async fn check_signals(
    ops: &impl ProjectReviewEligibilityOps,
    project_id: ProjectId,
    owner: &str,
    repo: &str,
    head_sha: &str,
) -> Result<CandidateChecks> {
    let checks_path = format!(
        "/repos/{owner}/{repo}/commits/{}/check-runs?per_page=100",
        github_path_segment(head_sha)
    );
    let mut checks = CandidateChecks::default();
    let mut page = 1;
    loop {
        let path = if page == 1 {
            checks_path.clone()
        } else {
            format!("{checks_path}&page={page}")
        };
        let response = decode_github_json::<GithubCheckRunResponse>(
            ops.github_api_get_json(project_id, path).await?,
            "list check runs",
        )?;
        let count = response.check_runs.len();
        for run in response.check_runs {
            checks.observe_run(run);
        }
        if count < 100 || checks.signals.len() >= response.total_count {
            break;
        }
        page += 1;
    }
    // Check run 已能证明 CI 未完成时，无需再查询 legacy status。
    if checks.has_running_ci() {
        return Ok(checks);
    }
    let status_path = format!(
        "/repos/{owner}/{repo}/commits/{}/status",
        github_path_segment(head_sha)
    );
    let combined_status = decode_github_json::<GithubCombinedStatus>(
        ops.github_api_get_json(project_id, status_path).await?,
        "get combined status",
    )?;
    for status in combined_status.statuses {
        checks.observe_status(status);
    }
    checks.combined_status_state = combined_status.state;
    Ok(checks)
}

fn decode_github_json<T: for<'de> Deserialize<'de>>(value: Value, action: &str) -> Result<T> {
    serde_json::from_value(value).map_err(|err| {
        RuntimeError::InvalidInput(format!("invalid GitHub response for {action}: {err}"))
    })
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct GithubPullRequest {
    pub(super) number: u64,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    user: Option<GithubUser>,
    #[serde(default)]
    head: Option<GithubPullRequestHead>,
}

impl GithubPullRequest {
    fn head_sha(&self) -> Option<String> {
        self.head.as_ref().and_then(|head| head.sha.clone())
    }

    fn author_login(&self) -> Option<String> {
        self.user.as_ref().map(|user| user.login.clone())
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GithubPullRequestHead {
    sha: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubPullRequestReview {
    #[serde(default)]
    user: Option<GithubUser>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    submitted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    commit_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubUser {
    id: u64,
    login: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubCommit {
    #[serde(default)]
    commit: Option<GithubCommitDetail>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubCommitDetail {
    #[serde(default)]
    committer: Option<GithubCommitPerson>,
    #[serde(default)]
    author: Option<GithubCommitPerson>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubCommitPerson {
    #[serde(default)]
    date: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
struct CandidateChecks {
    latest_evidence_at: Option<DateTime<Utc>>,
    pending: Vec<mai_protocol::PendingReviewCheck>,
    signals: Vec<CheckSignal>,
    combined_status_state: Option<String>,
}

impl CandidateChecks {
    fn push(&mut self, name: Option<String>, status: Option<String>, conclusion: Option<String>) {
        if let Some(value) = status.as_ref().filter(|value| is_pending_ci_state(value)) {
            self.pending.push(mai_protocol::PendingReviewCheck {
                name: name.unwrap_or_default(),
                status: value.clone(),
            });
        }
        self.signals.push(CheckSignal { status, conclusion });
    }

    fn has_running_ci(&self) -> bool {
        self.signals
            .iter()
            .any(|signal| signal.status.as_deref().is_some_and(is_pending_ci_state))
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GithubCheckRunResponse {
    #[serde(default)]
    total_count: usize,
    #[serde(default)]
    check_runs: Vec<GithubCheckRun>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubCheckRun {
    completed_at: Option<DateTime<Utc>>,
    name: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubCombinedStatus {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    statuses: Vec<GithubStatusContext>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubStatusContext {
    updated_at: Option<DateTime<Utc>>,
    context: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

#[cfg(test)]
mod tests {
    mod requests;

    use mai_protocol::{
        ProjectCloneStatus, ProjectReviewOutcome, ProjectReviewStatus, ProjectStatus,
        ProjectSummary, now,
    };
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use tokio::sync::Mutex;
    use uuid::Uuid;

    use super::*;

    struct FakeEligibilityOps {
        responses: Mutex<Vec<(String, Value)>>,
    }

    impl FakeEligibilityOps {
        fn new(responses: Vec<(String, Value)>) -> Self {
            Self {
                responses: Mutex::new(responses),
            }
        }
    }

    impl ProjectReviewEligibilityOps for FakeEligibilityOps {
        async fn project_summary(&self, project_id: Uuid) -> crate::Result<ProjectSummary> {
            Ok(test_project_summary(project_id))
        }

        async fn project_review_identity(
            &self,
            _project_id: Uuid,
        ) -> crate::Result<ProjectReviewIdentity> {
            Ok(ProjectReviewIdentity { user_id: 42 })
        }

        async fn github_api_get_json(
            &self,
            _project_id: Uuid,
            path: String,
        ) -> crate::Result<Value> {
            let mut responses = self.responses.lock().await;
            let Some(index) = responses.iter().position(|(expected, _)| *expected == path) else {
                panic!("unexpected GitHub API request: {path}");
            };
            let (_, response) = responses.remove(index);
            Ok(response)
        }
    }

    #[tokio::test]
    async fn single_pr_eligibility_selects_completed_ci() {
        let project_id = Uuid::new_v4();
        let ops = FakeEligibilityOps::new(vec![
            (
                "/repos/owner/repo/pulls/42".to_string(),
                pr_detail(42, false, "head-42"),
            ),
            (
                "/repos/owner/repo/pulls/42/reviews?per_page=100&page=1".to_string(),
                json!([]),
            ),
            (
                "/repos/owner/repo/commits/head%2D42".to_string(),
                commit("2026-01-01T00:00:00Z"),
            ),
            (
                "/repos/owner/repo/commits/head%2D42/check-runs?per_page=100".to_string(),
                json!({"check_runs": [{"status": "completed", "conclusion": "success"}]}),
            ),
            (
                "/repos/owner/repo/commits/head%2D42/status".to_string(),
                json!({"state": "success"}),
            ),
        ]);

        let selected = select_project_review_pr(&ops, project_id, 42, Some("hint-sha".to_string()))
            .await
            .expect("select pr");

        assert_eq!(
            Some(SelectedProjectReviewPr {
                pr: 42,
                head_sha: Some("head-42".to_string()),
            }),
            selected
        );
    }

    #[tokio::test]
    async fn single_pr_eligibility_skips_pending_ci() {
        let project_id = Uuid::new_v4();
        let ops = FakeEligibilityOps::new(vec![
            (
                "/repos/owner/repo/pulls/7".to_string(),
                pr_detail(7, false, "head-7"),
            ),
            (
                "/repos/owner/repo/pulls/7/reviews?per_page=100&page=1".to_string(),
                json!([]),
            ),
            (
                "/repos/owner/repo/commits/head%2D7".to_string(),
                commit("2026-01-01T00:00:00Z"),
            ),
            (
                "/repos/owner/repo/commits/head%2D7/check-runs?per_page=100".to_string(),
                json!({"check_runs": [{"status": "in_progress", "conclusion": null}]}),
            ),
            (
                "/repos/owner/repo/commits/head%2D7/status".to_string(),
                json!({"state": "pending"}),
            ),
        ]);

        let selected = select_project_review_pr(&ops, project_id, 7, None)
            .await
            .expect("select pr");

        assert_eq!(None, selected);
    }

    #[tokio::test]
    async fn invalid_commit_response_is_a_candidate_error() {
        let project_id = Uuid::new_v4();
        let ops = FakeEligibilityOps::new(vec![
            (
                "/repos/owner/repo/pulls/8".to_string(),
                pr_detail(8, false, "head-8"),
            ),
            (
                "/repos/owner/repo/pulls/8/reviews?per_page=100&page=1".to_string(),
                json!([]),
            ),
            (
                "/repos/owner/repo/commits/head%2D8".to_string(),
                json!("invalid"),
            ),
            (
                "/repos/owner/repo/commits/head%2D8/check-runs?per_page=100".to_string(),
                json!({"check_runs": []}),
            ),
            (
                "/repos/owner/repo/commits/head%2D8/status".to_string(),
                json!({"statuses": []}),
            ),
        ]);

        let error = select_project_review_pr(&ops, project_id, 8, None)
            .await
            .expect_err("unknown commit state must not admit review");

        assert!(error.to_string().contains("get commit"));
    }

    #[tokio::test]
    async fn invalid_ci_response_is_a_candidate_error() {
        let project_id = Uuid::new_v4();
        let ops = FakeEligibilityOps::new(vec![
            (
                "/repos/owner/repo/pulls/9".to_string(),
                pr_detail(9, false, "head-9"),
            ),
            (
                "/repos/owner/repo/pulls/9/reviews?per_page=100&page=1".to_string(),
                json!([]),
            ),
            (
                "/repos/owner/repo/commits/head%2D9".to_string(),
                commit("2026-01-01T00:00:00Z"),
            ),
            (
                "/repos/owner/repo/commits/head%2D9/check-runs?per_page=100".to_string(),
                json!({"check_runs": "unknown"}),
            ),
        ]);

        let error = select_project_review_pr(&ops, project_id, 9, None)
            .await
            .expect_err("unknown CI state must not admit review");

        assert!(error.to_string().contains("list check runs"));
    }

    #[tokio::test]
    async fn single_pr_eligibility_allows_rereview_when_review_commit_differs_from_head() {
        let project_id = Uuid::new_v4();
        let ops = FakeEligibilityOps::new(vec![
            (
                "/repos/owner/repo/pulls/616".to_string(),
                pr_detail(616, false, "head-616"),
            ),
            (
                "/repos/owner/repo/pulls/616/reviews?per_page=100&page=1".to_string(),
                json!([
                    {
                        "user": { "id": 42, "login": "mai-bot-renamed" },
                        "submitted_at": "2026-05-16T08:25:36Z",
                        "commit_id": "old-head"
                    }
                ]),
            ),
            (
                "/repos/owner/repo/commits/head%2D616".to_string(),
                commit("2026-05-16T08:00:39Z"),
            ),
            (
                "/repos/owner/repo/commits/head%2D616/check-runs?per_page=100".to_string(),
                json!({"check_runs": [{"status": "completed", "conclusion": "success"}]}),
            ),
            (
                "/repos/owner/repo/commits/head%2D616/status".to_string(),
                json!({"state": "success"}),
            ),
        ]);

        let selected = select_project_review_pr(&ops, project_id, 616, None)
            .await
            .expect("select pr");

        assert_eq!(
            Some(SelectedProjectReviewPr {
                pr: 616,
                head_sha: Some("head-616".to_string()),
            }),
            selected
        );
    }

    #[tokio::test]
    async fn single_pr_eligibility_reads_review_pages_before_rereview() {
        let project_id = Uuid::new_v4();
        let first_review_page = (0..100)
            .map(|index| {
                json!({
                    "user": { "id": 42, "login": "mai-bot-renamed" },
                    "state": "APPROVED",
                    "submitted_at": format!("2026-05-15T{:02}:00:00Z", index % 24),
                    "commit_id": "old-head"
                })
            })
            .collect::<Vec<_>>();
        let ops = FakeEligibilityOps::new(vec![
            (
                "/repos/owner/repo/pulls/777".to_string(),
                pr_detail(777, false, "head-777"),
            ),
            (
                "/repos/owner/repo/pulls/777/reviews?per_page=100&page=1".to_string(),
                Value::Array(first_review_page),
            ),
            (
                "/repos/owner/repo/pulls/777/reviews?per_page=100&page=2".to_string(),
                json!([
                    {
                        "user": { "id": 42, "login": "mai-bot-renamed" },
                        "state": "APPROVED",
                        "submitted_at": "2026-05-16T07:25:36Z",
                        "commit_id": "head-777"
                    }
                ]),
            ),
            (
                "/repos/owner/repo/commits/head%2D777".to_string(),
                commit("2026-05-16T07:00:00Z"),
            ),
            (
                "/repos/owner/repo/commits/head%2D777/check-runs?per_page=100".to_string(),
                json!({"check_runs": [{"status": "completed", "conclusion": "success"}]}),
            ),
            (
                "/repos/owner/repo/commits/head%2D777/status".to_string(),
                json!({"state": "success"}),
            ),
        ]);

        let selected = select_project_review_pr(&ops, project_id, 777, None)
            .await
            .expect("select pr");

        assert_eq!(None, selected);
    }

    #[tokio::test]
    async fn single_pr_eligibility_ignores_later_review_without_new_commit() {
        let project_id = Uuid::new_v4();
        let ops = FakeEligibilityOps::new(vec![
            (
                "/repos/owner/repo/pulls/520".to_string(),
                pr_detail(520, false, "head-520"),
            ),
            (
                "/repos/owner/repo/pulls/520/reviews?per_page=100&page=1".to_string(),
                json!([
                    {
                        "user": { "id": 42, "login": "mai-bot-renamed" },
                        "state": "CHANGES_REQUESTED",
                        "submitted_at": "2026-05-16T06:42:14Z",
                        "commit_id": "head-520"
                    },
                    {
                        "user": { "id": 99, "login": "mai-bot" },
                        "state": "CHANGES_REQUESTED",
                        "submitted_at": "2026-05-19T07:17:18Z",
                        "commit_id": "head-520"
                    }
                ]),
            ),
            (
                "/repos/owner/repo/commits/head%2D520".to_string(),
                commit("2026-05-16T06:00:00Z"),
            ),
            (
                "/repos/owner/repo/commits/head%2D520/check-runs?per_page=100".to_string(),
                json!({"check_runs": [{"status": "completed", "conclusion": "success"}]}),
            ),
            (
                "/repos/owner/repo/commits/head%2D520/status".to_string(),
                json!({"state": "success"}),
            ),
        ]);

        let selected = select_project_review_pr(&ops, project_id, 520, None)
            .await
            .expect("select pr");

        assert_eq!(None, selected);
    }

    fn test_project_summary(project_id: Uuid) -> ProjectSummary {
        ProjectSummary {
            id: project_id,
            name: "owner/repo".to_string(),
            status: ProjectStatus::Ready,
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            repository_full_name: "owner/repo".to_string(),
            git_account_id: Some("account-1".to_string()),
            repository_id: 42,
            installation_id: 0,
            installation_account: "owner".to_string(),
            branch: "main".to_string(),
            docker_image: "unused".to_string(),
            clone_status: ProjectCloneStatus::Ready,
            maintainer_agent_id: Uuid::new_v4(),
            created_at: now(),
            updated_at: now(),
            last_error: None,
            auto_review_enabled: true,
            reviewer_extra_prompt: None,
            review_status: ProjectReviewStatus::Idle,
            current_reviewer_agent_ids: Vec::new(),
            max_concurrent_reviews: Default::default(),
            last_review_started_at: None,
            last_review_finished_at: None,
            next_review_at: None,
            last_review_outcome: Some(ProjectReviewOutcome::NoEligiblePr),
            review_last_error: None,
        }
    }

    fn pr_detail(number: u64, draft: bool, head_sha: &str) -> Value {
        json!({
            "number": number,
            "state": "open",
            "draft": draft,
            "head": { "sha": head_sha },
        })
    }

    fn commit(date: &str) -> Value {
        json!({
            "commit": {
                "committer": {
                    "date": date,
                }
            }
        })
    }
}
