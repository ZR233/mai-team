use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn pending_head_supersedes_active_review_before_ci_finishes() {
    let (_dir, store) = store().await;
    let project_id = Uuid::new_v4();
    let mut job = test_review_job(project_id, 3389, "old", None);
    job.status = ProjectReviewJobStatus::Running;
    job.lease_owner = Some("reviewer".into());
    job.lease_expires_at = Some(Utc::now() + chrono::TimeDelta::minutes(2));
    job.reviewer_agent_id = Some(Uuid::new_v4());
    job.active_run_id = Some(Uuid::new_v4());
    store.save_project_review_job(job.clone()).await.unwrap();
    let now = Utc::now();
    let watch = ProjectReviewCiWatch {
        project_id,
        pr: 3389,
        head_sha: "new".into(),
        delivery_id: None,
        reason: "pull_request".into(),
        next_check_at: now,
        created_at: now,
        updated_at: now,
    };
    store
        .upsert_project_review_ci_watch(watch.clone())
        .await
        .unwrap();
    assert!(
        !store
            .heartbeat_project_review_job(
                job.id,
                "reviewer".into(),
                now,
                now + chrono::TimeDelta::minutes(3)
            )
            .await
            .unwrap()
    );
    let saved = store
        .load_project_review_job(project_id, job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (ProjectReviewJobStatus::Superseded, job.active_run_id, 3),
        (
            saved.status,
            saved.active_run_id,
            store
                .load_project_review_cleanup_tasks(job.id)
                .await
                .unwrap()
                .len()
        )
    );
    let page = store
        .load_project_pull_request_reviews(project_id, 1, 20)
        .await
        .unwrap();
    let row = serde_json::to_value(&page.reviews[0]).unwrap();
    assert_eq!(
        (
            1,
            1,
            0,
            json!(1),
            json!({"head_sha":"new","since":now,"next_check_at":now,"reason":"checks_pending"}),
            None
        ),
        (
            page.total_items,
            page.summary.waiting_ci,
            page.summary.active,
            row["history_count"].clone(),
            row["waiting_ci"].clone(),
            row.get("latest_job")
        )
    );
    let candidate = test_review_job(project_id, 3389, "new", None);
    store
        .enqueue_project_review_job_from_ci_watch(watch, candidate)
        .await
        .unwrap();
    let page = store
        .load_project_pull_request_reviews(project_id, 1, 20)
        .await
        .unwrap();
    let row = serde_json::to_value(&page.reviews[0]).unwrap();
    assert_eq!(
        (1, 0, 1, json!("new"), None),
        (
            page.total_items,
            page.summary.waiting_ci,
            page.summary.queued,
            row["latest_job"]["head_sha"].clone(),
            row.get("waiting_ci")
        )
    );
}

#[tokio::test]
async fn pending_head_visible_without_job() {
    let (_dir, store) = store().await;
    let project_id = Uuid::new_v4();
    let now = Utc::now();
    let watch = ProjectReviewCiWatch {
        project_id,
        pr: 3401,
        head_sha: "new".into(),
        delivery_id: None,
        reason: "pull_request".into(),
        next_check_at: now,
        created_at: now,
        updated_at: now,
    };
    store.upsert_project_review_ci_watch(watch).await.unwrap();
    let page = store
        .load_project_pull_request_reviews(project_id, 1, 20)
        .await
        .unwrap();
    assert_eq!(
        (1, vec![3401]),
        (
            page.total_items,
            page.reviews.iter().map(|r| r.pr).collect::<Vec<_>>()
        )
    );
}

#[tokio::test]
async fn delayed_discovery_cannot_replace_newer_pending_head() {
    let (_dir, store) = store().await;
    let project_id = Uuid::new_v4();
    let old = test_review_job(project_id, 42, "old", None);
    let now = old.created_at + chrono::TimeDelta::seconds(2);
    let watch = ProjectReviewCiWatch {
        project_id,
        pr: 42,
        head_sha: "new".into(),
        delivery_id: None,
        reason: "pull_request".into(),
        next_check_at: now,
        created_at: now,
        updated_at: now,
    };
    store
        .upsert_project_review_ci_watch(watch.clone())
        .await
        .unwrap();
    let admission = store
        .admit_project_review_discovery(old.created_at, vec![old], vec![])
        .await
        .unwrap();
    assert_eq!(
        (0, Some(watch)),
        (
            admission.queued.len(),
            store
                .load_project_review_ci_watch(project_id, 42)
                .await
                .unwrap()
        )
    );
}
