//! 用持久化边界复现启动清理旧 Reviewer 后的领取与提交对账。

use super::*;
use pretty_assertions::assert_eq;

async fn start_with_reviewer(
    store: &MaiStore,
    project_id: Uuid,
) -> (ProjectReviewJobSummary, Uuid, Uuid) {
    if !store
        .load_projects()
        .await
        .unwrap()
        .iter()
        .any(|p| p.id == project_id)
    {
        store
            .insert_project(&test_project_summary(project_id, Uuid::new_v4()))
            .await
            .unwrap();
    }
    let mut job = test_review_job(project_id, 3156, "head", None);
    let now = job.created_at;
    let reviewer = Uuid::new_v4();
    let mut agent = test_agent_summary(reviewer, Some(job.id), now);
    agent.project_id = Some(project_id);
    store.insert_agent(&agent, None).await.unwrap();
    let id = job.id;
    store.enqueue_project_review_job(job).await.unwrap();
    store
        .claim_due_project_review_job(
            project_id,
            "old-worker".into(),
            now,
            now + chrono::TimeDelta::minutes(1),
        )
        .await
        .unwrap()
        .unwrap();
    let run = Uuid::new_v4();
    job = store
        .begin_claimed_project_review_attempt(id, "old-worker".into(), run, now)
        .await
        .unwrap();
    job.status = ProjectReviewJobStatus::Running;
    job.reviewer_agent_id = Some(reviewer);
    assert!(
        store
            .save_claimed_project_review_job(job.clone(), "old-worker".into())
            .await
            .unwrap()
    );
    store
        .bind_active_project_review_run_input(project_id, run, reviewer, "old-input".into())
        .await
        .unwrap();
    (job, reviewer, run)
}

#[tokio::test]
async fn deleting_singleton_reviewer_releases_job_for_a_new_attempt() {
    let (_dir, store) = store().await;
    let project = Uuid::new_v4();
    store
        .insert_project(&test_project_summary(project, Uuid::new_v4()))
        .await
        .unwrap();
    let (job, reviewer, run_id) = start_with_reviewer(&store, project).await;
    let expired_at = job.lease_expires_at.unwrap() + chrono::TimeDelta::seconds(1);

    // 启动 singleton 先结束旧 Run，再删除 Reviewer；活动 Job 仍等租约恢复。
    let mut old_run = store
        .load_project_review_run(project, run_id)
        .await
        .unwrap()
        .unwrap();
    old_run.summary.finished_at = Some(expired_at);
    old_run.summary.status = ProjectReviewRunStatus::Cancelled;
    store
        .finish_expired_project_review_run(&old_run)
        .await
        .unwrap();
    store.delete_agent(reviewer).await.unwrap();

    let mut detached = job.clone();
    detached.reviewer_agent_id = None;
    assert_eq!(
        store
            .load_project_review_job(project, job.id)
            .await
            .unwrap(),
        Some(detached)
    );
    assert_eq!(
        store
            .recover_expired_project_review_jobs(project, expired_at)
            .await
            .unwrap(),
        1
    );
    let deadline = expired_at + chrono::TimeDelta::minutes(1);
    let claimed = store
        .claim_due_project_review_job(project, "new-worker".into(), expired_at, deadline)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, job.id);

    // Worker 从 begin 返回的持久状态选择 fresh prepare，而不是 resume。
    let new_run = Uuid::new_v4();
    let mut attempt = store
        .begin_claimed_project_review_attempt(job.id, "new-worker".into(), new_run, expired_at)
        .await
        .unwrap();
    assert_eq!(
        (
            attempt.reviewer_agent_id,
            attempt.attempt_count,
            attempt.failure.as_ref()
        ),
        (None, 2, None)
    );

    let new_reviewer = Uuid::new_v4();
    store
        .insert_agent(
            &test_agent_summary(new_reviewer, Some(job.id), expired_at),
            None,
        )
        .await
        .unwrap();
    attempt.reviewer_agent_id = Some(new_reviewer);
    attempt.status = ProjectReviewJobStatus::Running;
    assert!(
        store
            .save_claimed_project_review_job(attempt.clone(), "new-worker".into())
            .await
            .unwrap()
    );
    store
        .bind_active_project_review_run_input(project, new_run, new_reviewer, "new-input".into())
        .await
        .unwrap();
    assert_eq!(
        store
            .load_project_review_job(project, job.id)
            .await
            .unwrap(),
        Some(attempt)
    );
    assert_eq!(
        store
            .load_project_review_run(project, run_id)
            .await
            .unwrap(),
        Some(old_run)
    );
}

#[tokio::test]
async fn deleting_reviewer_preserves_submission_admission_and_receipt() {
    let (_dir, store) = store().await;
    let project = Uuid::new_v4();
    store
        .insert_project(&test_project_summary(project, Uuid::new_v4()))
        .await
        .unwrap();
    let (job, reviewer, run_id) = start_with_reviewer(&store, project).await;
    let caller = ReviewSubmissionCaller {
        project_id: project,
        run_id,
        reviewer_id: reviewer,
        owner: "old-worker".into(),
        identity: ReviewSubmissionRunIdentity::Input("old-input".into()),
    };
    let expired_at = job.lease_expires_at.unwrap() + chrono::TimeDelta::seconds(1);
    let intent = ProjectReviewSubmissionIntent {
        job_id: job.id,
        head_sha: job.head_sha,
        event: ProjectReviewDecision::Approve,
        body_hash: "sha256:body".into(),
        comment_count: 0,
        created_at: job.created_at,
    };

    assert_eq!(
        store
            .record_project_review_submission_intent(caller.clone(), intent.clone())
            .await
            .unwrap(),
        ProjectReviewSubmissionAdmission::Send,
    );
    let mut archived = store
        .load_project_review_run(project, run_id)
        .await
        .unwrap()
        .unwrap();
    archived.summary.finished_at = Some(expired_at);
    archived.summary.status = ProjectReviewRunStatus::Interrupted;
    store.finish_project_review_run(&archived).await.unwrap();
    store.delete_agent(reviewer).await.unwrap();
    store
        .recover_expired_project_review_jobs(project, expired_at)
        .await
        .unwrap();
    let claimed = store
        .claim_due_project_review_job(
            project,
            "reconciler".into(),
            expired_at,
            expired_at + chrono::TimeDelta::minutes(1),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            claimed.status,
            claimed.reviewer_agent_id,
            claimed.submission_intent
        ),
        (
            ProjectReviewJobStatus::Reconciling,
            None,
            Some(intent.clone())
        ),
    );
    assert!(
        store
            .begin_claimed_project_review_attempt(
                job.id,
                "reconciler".into(),
                Uuid::new_v4(),
                expired_at
            )
            .await
            .is_err()
    );
    assert!(
        store
            .record_project_review_submission_intent(caller.clone(), intent.clone())
            .await
            .is_err()
    );

    let receipt = ProjectReviewSubmissionReceipt {
        github_review_id: 3156,
        event: intent.event.clone(),
        head_sha: intent.head_sha.clone(),
        html_url: None,
        submitted_at: expired_at,
    };
    store
        .record_project_review_submission_receipt(job.id, receipt.clone())
        .await
        .unwrap();
    // 后续清理和恢复也不能令同一份提交再获得 Send 许可。
    store.delete_agent(reviewer).await.unwrap();
    store
        .recover_expired_project_review_jobs(project, expired_at)
        .await
        .unwrap();
    assert!(
        store
            .record_project_review_submission_intent(caller.clone(), intent.clone())
            .await
            .is_err()
    );

    let submitted = store
        .load_project_review_job(project, job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (submitted.submission_intent, submitted.submission_receipt),
        (Some(intent), Some(receipt))
    );
}

#[tokio::test]
async fn claim_ignores_the_reservation_of_a_reviewer_missing_from_legacy_data() {
    let (_dir, store) = store().await;
    let project = Uuid::new_v4();
    store
        .insert_project(&test_project_summary(project, Uuid::new_v4()))
        .await
        .unwrap();
    let mut delayed = test_review_job(project, 3156, "old-head", None);
    delayed.status = ProjectReviewJobStatus::RetryWaiting;
    delayed.next_attempt_at = Some(delayed.created_at + chrono::TimeDelta::hours(1));
    delayed.reviewer_agent_id = Some(Uuid::new_v4());
    store
        .save_project_review_job(delayed.clone())
        .await
        .unwrap();
    let due = test_review_job(project, 3157, "new-head", None);
    let now = due.created_at;
    store.enqueue_project_review_job(due.clone()).await.unwrap();
    let claimed = store
        .claim_due_project_review_job(
            project,
            "worker".into(),
            now,
            now + chrono::TimeDelta::minutes(1),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, due.id);
    delayed.reviewer_agent_id = None;
    assert_eq!(
        store
            .load_project_review_job(project, delayed.id)
            .await
            .unwrap(),
        Some(delayed)
    );
}
