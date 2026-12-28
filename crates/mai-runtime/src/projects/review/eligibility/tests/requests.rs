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

#[tokio::test]
async fn evidence_watch_rechecks_only_new_completed_evidence_for_the_same_head() {
    use mai_store::ProjectReviewCiWatch;
    let since: DateTime<Utc> = "2026-12-27T00:00:00Z".parse().unwrap();
    for (head, signal, legacy, wait) in [
        ("current", json!([]), json!([]), true),
        (
            "current",
            json!([{"status":"completed","conclusion":"success","completed_at":"2026-12-26T12:00:00Z"},{"status":"completed","conclusion":"cancelled","completed_at":"2026-12-28T00:00:00Z"}]),
            json!([]),
            true,
        ),
        (
            "current",
            json!([{"status":"completed","conclusion":"skipped","completed_at":"2026-12-28T00:00:00Z"}]),
            json!([]),
            true,
        ),
        (
            "current",
            json!([{"status":"completed","conclusion":"failure","completed_at":"2026-12-28T00:00:00Z"}]),
            json!([]),
            false,
        ),
        (
            "current",
            json!([{"status":"completed","conclusion":"success","completed_at":"2026-12-28T00:00:00Z"}]),
            json!([]),
            false,
        ),
        (
            "current",
            json!([{"status":"completed","conclusion":"success","completed_at":"2026-12-28T00:00:00Z"},{"status":"in_progress"}]),
            json!([]),
            true,
        ),
        (
            "current",
            json!([]),
            json!([{"context":"ci","state":"success","updated_at":"2026-12-28T00:00:00Z"}]),
            false,
        ),
        ("other", json!([]), json!([]), false),
    ] {
        let ops = FakeEligibilityOps::new(vec![
            (
                "/repos/owner/repo/pulls/42".to_string(),
                pr_detail(42, false, "current"),
            ),
            (
                "/repos/owner/repo/commits/current/check-runs?per_page=100".to_string(),
                json!({"check_runs":signal}),
            ),
            (
                "/repos/owner/repo/commits/current/status".to_string(),
                json!({"state":"success","statuses":legacy}),
            ),
            (
                "/repos/owner/repo/pulls/42/reviews?per_page=100&page=1".to_string(),
                json!([]),
            ),
            (
                "/repos/owner/repo/commits/current".to_string(),
                commit("2026-01-01T00:00:00Z"),
            ),
        ]);
        let watch = ProjectReviewCiWatch {
            project_id: Uuid::new_v4(),
            pr: 42,
            head_sha: head.into(),
            delivery_id: None,
            reason: "ci_evidence_incomplete".into(),
            created_at: since,
            updated_at: since,
            next_check_at: since,
        };
        assert_eq!(
            EvaluatedProjectReviewPr {
                pr: 42,
                head_sha: Some("current".into()),
                skip_reason: wait.then_some(ProjectReviewSkipReason::CiPending)
            },
            evaluate_watch(&ops, &watch).await.unwrap()
        );
    }
}

#[tokio::test]
async fn closed_with_comment_requires_the_exact_job_head_actor_and_close_event() {
    use crate::projects::review::{
        closure,
        job::{NewProjectReviewJob, new_project_review_job},
    };
    use mai_protocol::ProjectReviewJobSource;
    let mut job = new_project_review_job(NewProjectReviewJob {
        project_id: Uuid::new_v4(),
        pr: 42,
        head_sha: "current".to_string(),
        source: ProjectReviewJobSource::Automatic,
        delivery_id: None,
        reason: "test".into(),
    });
    job.created_at = "2026-12-27T00:00:00Z".parse().unwrap();
    let mut body = json!({"body":"已按受理规则说明原因"});
    closure::mark_comment(
        "POST",
        "/repos/owner/repo/issues/42/comments",
        42,
        job.id,
        &mut body,
    );
    let expected = format!(
        "已按受理规则说明原因\n\n<!-- mai-review-comment:{} -->",
        job.id
    );
    assert_eq!(json!({"body":expected}), body);
    for (field, expected_ok) in [
        ("valid", true),
        ("wrong_head", false),
        ("merged", false),
        ("open", false),
        ("old_comment", false),
        ("other_job", false),
        ("other_author", false),
        ("other_closer", false),
        ("reopened", false),
    ] {
        let mut detail = json!({"number":42,"head":{"sha":"current"},"state":"closed","merged":false,"closed_at":"2026-12-27T00:00:10Z"});
        let mut comment =
            json!({"body":expected,"user":{"id":42},"created_at":"2026-12-27T00:00:02Z"});
        let mut event =
            json!({"actor":{"id":42},"event":"closed","created_at":"2026-12-27T00:00:10Z"});
        match field {
            "valid" => {}
            "wrong_head" => detail["head"]["sha"] = json!("outdated"),
            "merged" => detail["merged"] = json!(true),
            "open" => detail["state"] = json!("open"),
            "old_comment" => comment["created_at"] = json!("2026-12-26T01:02:03Z"),
            "other_job" => comment["body"] = json!("仅普通评论"),
            "other_author" => comment["user"]["id"] = json!(9),
            "other_closer" => event["actor"]["id"] = json!(9),
            "reopened" => event["created_at"] = json!("2026-12-27T00:00:01Z"),
            key => panic!("{key}"),
        }
        let ops = FakeEligibilityOps::new(vec![
            ("/repos/owner/repo/pulls/42".into(), detail),
            (
                "/repos/owner/repo/issues/42/comments?per_page=100&page=1".into(),
                json!([comment]),
            ),
            (
                "/repos/owner/repo/issues/42/events?per_page=100&page=1".into(),
                json!([event]),
            ),
        ]);
        assert_eq!(
            expected_ok,
            closure::verify(&ops, &job).await.is_ok(),
            "{field}"
        );
    }
}
