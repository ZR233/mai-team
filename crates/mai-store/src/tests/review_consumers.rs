use super::*;
use mai_protocol::{ProjectReviewStatus, UpdateProjectRequest};
use pretty_assertions::assert_eq;

#[tokio::test]
async fn review_consumers_two_connections_enforce_capacity_and_pr_exclusion() {
    let (dir, store) = store().await;
    let second =
        MaiStore::open_with_config_path(store.path.clone(), dir.path().join("config.toml"))
            .await
            .unwrap();
    let project_id = Uuid::new_v4();
    let mut project = test_project_summary(project_id, Uuid::new_v4());
    project.max_concurrent_reviews = 2.try_into().unwrap();
    store.insert_project(&project).await.unwrap();
    let first = test_review_job(project_id, 1, "first", None);
    let old = test_review_job(project_id, 2, "old", None);
    let other = test_review_job(project_id, 3, "other", None);
    for job in [&first, &old, &other] {
        store.enqueue_project_review_job(job.clone()).await.unwrap();
    }
    let now = Utc::now();
    let lease = now + chrono::TimeDelta::minutes(1);
    let (a, b, c) = tokio::join!(
        store.claim_due_project_review_job(project_id, "a".into(), now, lease),
        second.claim_due_project_review_job(project_id, "b".into(), now, lease),
        second.claim_due_project_review_job(project_id, "c".into(), now, lease),
    );
    let mut claimed: Vec<_> = [a, b, c]
        .into_iter()
        .flat_map(|claim| claim.unwrap())
        .collect();
    claimed.sort_by_key(|job| job.pr);
    assert_eq!(claimed.iter().map(|job| job.pr).collect::<Vec<_>>(), [1, 2]);
    assert_ne!(claimed[0].lease_owner, claimed[1].lease_owner);
    let latest = test_review_job(project_id, 2, "new", None);
    store
        .enqueue_project_review_job(latest.clone())
        .await
        .unwrap();
    let mut old_owner = store
        .load_project_review_job(project_id, old.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (&old_owner.status, old_owner.lease_expires_at),
        (&ProjectReviewJobStatus::Superseded, Some(lease))
    );
    assert_eq!(
        second
            .claim_due_project_review_job(project_id, "full".into(), now, lease)
            .await
            .unwrap(),
        None
    );

    let shrink = UpdateProjectRequest {
        max_concurrent_reviews: Some(1.try_into().unwrap()),
        ..Default::default()
    };
    second
        .patch_project_settings(project.clone(), shrink)
        .await
        .unwrap();
    // 普通项目状态保存仍可能携带旧上限，但不能修改数据库的准入值。
    store.save_project(&project).await.unwrap();
    let mut completed = claimed.remove(0);
    let owner = completed.lease_owner.take().unwrap();
    completed.lease_expires_at = None;
    completed.status = ProjectReviewJobStatus::RetryWaiting;
    completed.next_attempt_at = Some(lease);
    assert!(
        store
            .save_claimed_project_review_job(completed, owner)
            .await
            .unwrap()
    );
    assert_eq!(
        second
            .claim_due_project_review_job(project_id, "still-full".into(), now, lease)
            .await
            .unwrap(),
        None
    );
    let grow = UpdateProjectRequest {
        max_concurrent_reviews: Some(2.try_into().unwrap()),
        ..Default::default()
    };
    store
        .patch_project_settings(project.clone(), grow)
        .await
        .unwrap();
    let other_claim = second
        .claim_due_project_review_job(project_id, "new-slot".into(), now, lease)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(other_claim.id, other.id);
    second
        .patch_project_settings(
            project,
            UpdateProjectRequest {
                max_concurrent_reviews: Some(3.try_into().unwrap()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(
        second
            .claim_due_project_review_job(project_id, "same-pr".into(), now, lease)
            .await
            .unwrap(),
        None
    );
    let owner = old_owner.lease_owner.take().unwrap();
    old_owner.lease_expires_at = None;
    assert!(
        store
            .save_claimed_project_review_job(old_owner, owner)
            .await
            .unwrap()
    );
    let next = second
        .claim_due_project_review_job(project_id, "new-head".into(), Utc::now(), lease)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((next.id, next.head_sha), (latest.id, latest.head_sha));
}

#[tokio::test]
async fn review_consumers_reconcile_only_when_due_and_keep_receipted_lease_until_release() {
    let (_dir, store) = store().await;
    let project_id = Uuid::new_v4();
    let project = test_project_summary(project_id, Uuid::new_v4());
    store.insert_project(&project).await.unwrap();
    let queued = test_review_job(project_id, 1, "queued", None);
    let mut reconciling = test_review_job(project_id, 2, "submitted", None);
    let now = Utc::now();
    let due = now + chrono::TimeDelta::seconds(10);
    let expires = due + chrono::TimeDelta::minutes(1);
    let intent = ProjectReviewSubmissionIntent {
        job_id: reconciling.id,
        head_sha: reconciling.head_sha.clone(),
        event: ProjectReviewDecision::Approve,
        body_hash: "fixture".into(),
        comment_count: 0,
        created_at: now,
    };
    reconciling.submission_intent = Some(intent);
    reconciling.status = ProjectReviewJobStatus::Reconciling;
    reconciling.next_attempt_at = Some(due);
    store
        .save_project_review_job(reconciling.clone())
        .await
        .unwrap();
    store
        .enqueue_project_review_job(queued.clone())
        .await
        .unwrap();
    let mut early = store
        .claim_due_project_review_job(project_id, "early".into(), now, expires)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(early.id, queued.id);
    early.status = ProjectReviewJobStatus::Queued;
    early.lease_owner = None;
    early.lease_expires_at = None;
    assert!(
        store
            .save_claimed_project_review_job(early, "early".into())
            .await
            .unwrap()
    );
    let later = store
        .claim_due_project_review_job(project_id, "reconcile".into(), due, expires)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (later.id, later.status),
        (reconciling.id, ProjectReviewJobStatus::Reconciling)
    );
    let mut received = store
        .record_project_review_submission_receipt(
            later.id,
            ProjectReviewSubmissionReceipt {
                github_review_id: 99,
                event: ProjectReviewDecision::Approve,
                head_sha: later.head_sha,
                html_url: None,
                submitted_at: due,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (received.status.clone(), received.lease_owner.as_deref()),
        (ProjectReviewJobStatus::Succeeded, Some("reconcile"))
    );
    assert_eq!(
        store
            .claim_due_project_review_job(project_id, "other".into(), due, expires)
            .await
            .unwrap(),
        None
    );
    received.lease_owner = None;
    received.lease_expires_at = None;
    assert!(
        store
            .save_claimed_project_review_job(received, "reconcile".into())
            .await
            .unwrap()
    );
    let next = store
        .claim_due_project_review_job(project_id, "other".into(), due, expires)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.id, queued.id);
    assert_eq!(
        store
            .refresh_project_review_projection(project, None)
            .await
            .unwrap()
            .review_status,
        ProjectReviewStatus::Preparing
    );
}

#[tokio::test]
async fn review_consumers_schema_40_upgrade_preserves_jobs_and_runs() {
    let (dir, store) = store().await;
    let path = store.path.clone();
    let config = dir.path().join("config.toml");
    let project_id = Uuid::new_v4();
    let project = test_project_summary(project_id, Uuid::new_v4());
    store.insert_project(&project).await.unwrap();
    let mut job = test_review_job(project_id, 7, "legacy-head", None);
    job.status = ProjectReviewJobStatus::RetryWaiting;
    let reviewer_id = Uuid::new_v4();
    let mut reviewer = test_agent_summary(reviewer_id, Some(job.id), Utc::now());
    reviewer.project_id = Some(project_id);
    reviewer.role = Some(mai_protocol::AgentRole::Reviewer);
    reviewer.parent_id = Some(project.maintainer_agent_id);
    store.insert_agent(&reviewer, None).await.unwrap();
    job.reviewer_agent_id = Some(reviewer_id);
    store.save_project_review_job(job.clone()).await.unwrap();
    let run = ProjectReviewRunDetail {
        summary: ProjectReviewRunSummary {
            id: Uuid::new_v4(),
            project_id,
            job_id: Some(job.id),
            attempt_index: 1,
            reviewer_agent_id: Some(reviewer_id),
            input_id: Some("input".into()),
            turn_id: Some("turn".into()),
            pr: Some(job.pr),
            summary: None,
            error: None,
            started_at: job.created_at,
            finished_at: Some(job.created_at),
            status: ProjectReviewRunStatus::Interrupted,
            usage: Default::default(),
            outcome: None,
            review_event: None,
            failure: None,
            history_status: Default::default(),
            history_archive_id: None,
            history_archived_at: None,
        },
        history: None,
    };
    store.save_project_review_run(&run).await.unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "UPDATE settings SET value='40' WHERE key='toasty_schema_version';
         ALTER TABLE projects DROP COLUMN max_concurrent_reviews;
         ALTER TABLE projects DROP COLUMN current_reviewer_agent_ids_json;
         ALTER TABLE projects ADD COLUMN current_reviewer_agent_id TEXT;",
    )
    .unwrap();
    // 旧展示槽可能已经指向无主 Agent，迁移不能用它替换 durable Job。
    db.execute(
        "UPDATE projects SET current_reviewer_agent_id=?1",
        [Uuid::new_v4().to_string()],
    )
    .unwrap();
    drop(db);
    let upgraded = MaiStore::open_with_config_path(&path, &config)
        .await
        .unwrap();
    let loaded = upgraded.load_projects().await.unwrap().pop().unwrap();
    assert_eq!(
        (
            loaded.max_concurrent_reviews.get(),
            loaded.current_reviewer_agent_ids
        ),
        (1, vec![reviewer_id])
    );
    assert_eq!(
        upgraded
            .load_project_review_job(project_id, job.id)
            .await
            .unwrap(),
        Some(job)
    );
    assert_eq!(
        upgraded
            .load_project_review_run(project_id, run.summary.id)
            .await
            .unwrap()
            .unwrap()
            .summary,
        run.summary
    );
}

#[tokio::test]
async fn disabled_project_patch_does_not_cancel_live_manual_review() {
    let (_dir, store) = store().await;
    let mut project = test_project_summary(Uuid::new_v4(), Uuid::new_v4());
    project.auto_review_enabled = false;
    store.insert_project(&project).await.unwrap();
    let mut job = test_review_job(project.id, 3, "manual-head", None);
    job.source = ProjectReviewJobSource::Manual;
    let caller = claim_review_submission_fixture(&store, &job, "manual-owner").await;
    let running = store
        .load_project_review_job(project.id, job.id)
        .await
        .unwrap()
        .unwrap();
    let result = store
        .patch_project_settings(
            project.clone(),
            UpdateProjectRequest {
                auto_review_enabled: Some(false),
                max_concurrent_reviews: Some(4.try_into().unwrap()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (
            result.review_disabled,
            result.summary.auto_review_enabled,
            result.summary.max_concurrent_reviews.get()
        ),
        (false, false, 4)
    );
    assert_eq!(
        store
            .load_project_review_job(project.id, job.id)
            .await
            .unwrap(),
        Some(running)
    );
    assert_eq!(
        store
            .load_project_review_run(project.id, caller.run_id)
            .await
            .unwrap()
            .unwrap()
            .summary
            .finished_at,
        None
    );
}

#[tokio::test]
async fn expired_owner_cannot_renew_or_start_submission_after_writer_contention() {
    use rusqlite::TransactionBehavior;
    let (_dir, store) = store().await;
    let project = test_project_summary(Uuid::new_v4(), Uuid::new_v4());
    store.insert_project(&project).await.unwrap();
    let job = test_review_job(project.id, 51, "head", None);
    let caller = claim_review_submission_fixture(&store, &job, "stale-worker").await;
    let mut connection = rusqlite::Connection::open(store.path()).unwrap();
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let stale_now = Utc::now();
    tx.execute(
        "UPDATE project_review_jobs SET lease_expires_at=?1 WHERE id=?2",
        rusqlite::params![
            (stale_now - chrono::TimeDelta::seconds(1)).to_rfc3339(),
            job.id.to_string()
        ],
    )
    .unwrap();
    let old_owner = caller.owner.clone();
    let renew = store.heartbeat_project_review_job(
        job.id,
        old_owner,
        stale_now - chrono::TimeDelta::seconds(2),
        stale_now + chrono::TimeDelta::seconds(58),
    );
    tokio::pin!(renew);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut renew)
            .await
            .is_err()
    );
    tx.commit().unwrap();
    assert!(
        !renew.await.unwrap(),
        "等待写锁后的旧心跳不能延长已过期租约"
    );
    let intent = ProjectReviewSubmissionIntent {
        job_id: job.id,
        head_sha: job.head_sha,
        event: ProjectReviewDecision::Approve,
        body_hash: "never-sent".into(),
        comment_count: 0,
        created_at: stale_now,
    };
    assert!(
        store
            .record_project_review_submission_intent(caller, intent)
            .await
            .is_err()
    );
    let saved = store
        .load_project_review_job(project.id, job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            saved.status,
            saved.submission_intent,
            saved.submission_receipt
        ),
        (ProjectReviewJobStatus::Running, None, None)
    );
}
