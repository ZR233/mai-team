use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn closed_and_draft_prs_only_read_detail() {
    let project_id = Uuid::new_v4();
    for (state, draft, reason) in [
        ("closed", false, ProjectReviewSkipReason::PullRequestClosed),
        ("open", true, ProjectReviewSkipReason::Draft),
    ] {
        let ops = FakeEligibilityOps::new(vec![(
            "/repos/owner/repo/pulls/42".to_string(),
            json!({"number": 42, "state": state, "draft": draft, "head": {"sha": "current"}}),
        )]);

        assert_eq!(
            EvaluatedProjectReviewPr {
                pr: 42,
                head_sha: Some("current".to_string()),
                skip_reason: Some(reason),
            },
            evaluate_project_review_pr(&ops, project_id, 42, Some("old-hint".to_string()))
                .await
                .expect("评估终态 PR")
        );
        assert!(ops.responses.lock().await.is_empty());
    }
}

#[tokio::test]
async fn pending_checks_skip_status_reviews_and_commit_requests() {
    let project_id = Uuid::new_v4();
    let ops = FakeEligibilityOps::new(vec![
        (
            "/repos/owner/repo/pulls/42".to_string(),
            pr_detail(42, false, "current"),
        ),
        (
            "/repos/owner/repo/commits/current/check-runs?per_page=100".to_string(),
            json!({"check_runs": [{"status": "in_progress"}]}),
        ),
    ]);

    assert_eq!(
        EvaluatedProjectReviewPr {
            pr: 42,
            head_sha: Some("current".to_string()),
            skip_reason: Some(ProjectReviewSkipReason::CiPending),
        },
        evaluate_project_review_pr(&ops, project_id, 42, None)
            .await
            .expect("评估 pending CI")
    );
    assert!(ops.responses.lock().await.is_empty());
}

#[tokio::test]
async fn pending_legacy_status_skips_reviews_and_commit_requests() {
    let project_id = Uuid::new_v4();
    let ops = FakeEligibilityOps::new(vec![
        (
            "/repos/owner/repo/pulls/42".to_string(),
            pr_detail(42, false, "current"),
        ),
        (
            "/repos/owner/repo/commits/current/check-runs?per_page=100".to_string(),
            json!({"check_runs": [{"status": "completed", "conclusion": "failure"}]}),
        ),
        (
            "/repos/owner/repo/commits/current/status".to_string(),
            json!({"state": "pending", "statuses": [{"state": "pending"}]}),
        ),
    ]);

    assert_eq!(
        EvaluatedProjectReviewPr {
            pr: 42,
            head_sha: Some("current".to_string()),
            skip_reason: Some(ProjectReviewSkipReason::CiPending),
        },
        evaluate_project_review_pr(&ops, project_id, 42, None)
            .await
            .expect("评估 legacy CI")
    );
    assert!(ops.responses.lock().await.is_empty());
}

#[tokio::test]
async fn check_details_include_pending_runs_beyond_first_page() {
    let ops = FakeEligibilityOps::new(vec![
        (
            "/repos/owner/repo/commits/current/check-runs?per_page=100".into(),
            json!({"total_count":101,"check_runs":vec![json!({"status":"completed"});100]}),
        ),
        (
            "/repos/owner/repo/commits/current/check-runs?per_page=100&page=2".into(),
            json!({"total_count":101,"check_runs":[{"name":"Board","status":"queued"}]}),
        ),
    ]);
    assert_eq!(
        vec![mai_protocol::PendingReviewCheck {
            name: "Board".into(),
            status: "queued".into()
        }],
        pending_checks(&ops, Uuid::new_v4(), "current")
            .await
            .unwrap()
    );
    assert!(ops.responses.lock().await.is_empty());
}
