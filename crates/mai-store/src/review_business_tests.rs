use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn business_outcomes_finish_the_attempt_and_job_together() {
    for (outcome, status, reason) in [
        (
            "closed_with_comment",
            ProjectReviewJobStatus::Succeeded,
            None,
        ),
        (
            "ci_evidence_incomplete",
            ProjectReviewJobStatus::Skipped,
            Some(mai_protocol::ProjectReviewSkipReason::CiPending),
        ),
    ] {
        let (_dir, store) = store().await;
        let project = Uuid::new_v4();
        store
            .insert_project(&test_project_summary(project, Uuid::new_v4()))
            .await
            .unwrap();
        let job = test_review_job(project, 42, "head", Some("original-delivery"));
        store.enqueue_project_review_job(job.clone()).await.unwrap();
        let start = Utc::now();
        store
            .claim_due_project_review_job(
                project,
                "worker".into(),
                start,
                start + chrono::TimeDelta::minutes(1),
            )
            .await
            .unwrap()
            .unwrap();
        let run_id = Uuid::new_v4();
        store
            .begin_claimed_project_review_attempt(job.id, "worker".into(), run_id, start)
            .await
            .unwrap();
        let mut run = store
            .load_project_review_run(project, run_id)
            .await
            .unwrap()
            .unwrap();
        run.summary.outcome = Some(outcome.parse().expect("业务结果应可持久化"));
        run.summary.status = if reason.is_some() {
            ProjectReviewRunStatus::Completed
        } else {
            ProjectReviewRunStatus::Succeeded
        };
        run.summary.finished_at = Some(Utc::now());
        store.finish_project_review_run(&run).await.unwrap();
        store.finish_project_review_run(&run).await.unwrap();
        let saved = store
            .load_project_review_job(project, job.id)
            .await
            .unwrap()
            .unwrap();
        let watch = store
            .load_project_review_ci_watch(project, 42)
            .await
            .unwrap();
        assert_eq!(
            (status, reason.clone(), None, None, None, reason.is_some()),
            (
                saved.status,
                saved.skip_reason,
                saved.failure,
                saved.active_run_id,
                saved.submission_receipt,
                watch.is_some()
            )
        );
        if let Some(watch) = watch {
            assert_eq!(
                ("head", "ci_evidence_incomplete", None),
                (
                    watch.head_sha.as_str(),
                    watch.reason.as_str(),
                    watch.delivery_id.clone()
                )
            );
            let page = store
                .load_project_pull_request_reviews(project, 1, 20)
                .await
                .unwrap();
            assert_eq!(
                (1, 0, 0),
                (
                    page.summary.waiting_ci,
                    page.summary.active,
                    page.summary.failed
                )
            );
            assert_eq!(
                mai_protocol::ProjectReviewProgress::WaitingCi {
                    reason: mai_protocol::ReviewCiWaitReason::EvidenceIncomplete,
                    head_sha: "head".into(),
                    since: watch.created_at,
                    next_check_at: watch.next_check_at,
                },
                page.reviews[0].progress
            );
            let mut repeated = watch.clone();
            repeated.reason = "workflow_run".into();
            repeated.delivery_id = Some("original-delivery".into());
            repeated.created_at = Utc::now();
            store
                .upsert_project_review_ci_watch(repeated)
                .await
                .unwrap();
            assert_eq!(
                Some(watch.clone()),
                store
                    .load_project_review_ci_watch(project, 42)
                    .await
                    .unwrap()
            );
            let mut candidate = test_review_job(project, 42, "head", None);
            candidate.source = ProjectReviewJobSource::Automatic;
            let admission = store
                .admit_project_review_discovery(Utc::now(), vec![candidate.clone()], vec![])
                .await
                .unwrap();
            assert_eq!(
                (Vec::<u64>::new(), vec![42]),
                (
                    admission.queued.iter().map(|j| j.pr).collect(),
                    admission.suppressed
                )
            );
            let mut stale = watch.clone();
            stale.created_at -= chrono::TimeDelta::seconds(10);
            assert!(matches!(
                store
                    .enqueue_project_review_job_from_ci_watch(stale, candidate.clone())
                    .await
                    .unwrap(),
                ProjectReviewCiWatchEnqueueResult::SignalChanged
            ));
            assert!(matches!(
                store
                    .enqueue_project_review_job_from_ci_watch(watch.clone(), candidate.clone())
                    .await
                    .unwrap(),
                ProjectReviewCiWatchEnqueueResult::Enqueued(_)
            ));
            assert!(matches!(
                store
                    .enqueue_project_review_job_from_ci_watch(watch, candidate.clone())
                    .await
                    .unwrap(),
                ProjectReviewCiWatchEnqueueResult::SignalChanged
            ));
            assert_eq!(
                Some(candidate),
                store
                    .load_active_project_review_job_for_pr(project, 42)
                    .await
                    .unwrap()
            );
        }
    }
}
