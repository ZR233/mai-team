use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn rate_limit_delays_watch_and_keeps_other_projects_moving() {
    let now = "2100-01-01T00:00:00Z".parse().expect("固定时钟");
    for status in [
        reqwest::StatusCode::FORBIDDEN,
        reqwest::StatusCode::TOO_MANY_REQUESTS,
    ] {
        for delay in [5, 600] {
            let limited = watch(now);
            let other = watch(now);
            let ops = FakeCiWatchOps::default();
            *ops.due.lock().expect("due lock") = vec![limited.clone(), other.clone()];
            *ops.evaluations.lock().expect("evaluations lock") = VecDeque::from([
                Err(RuntimeError::GithubUnavailable {
                    operation: "get pull request".to_string(),
                    status,
                    message: "限流".to_string(),
                    retry_after: Some(Duration::from_secs(delay)),
                }),
                Ok(EvaluatedProjectReviewPr {
                    pr: other.pr,
                    head_sha: Some(other.head_sha.clone()),
                    skip_reason: None,
                }),
            ]);

            assert_eq!(
                2,
                reconcile_due_project_review_ci_watches(&ops, now)
                    .await
                    .expect("复核批次")
            );
            assert_eq!(
                vec![(limited, now + TimeDelta::seconds(delay.max(60) as i64))],
                *ops.rescheduled.lock().expect("rescheduled lock")
            );
            assert_eq!(
                vec![(other.clone(), other.head_sha)],
                *ops.enqueued.lock().expect("enqueued lock")
            );
            assert!(ops.deleted.lock().expect("deleted lock").is_empty());
        }
    }
}

#[test]
fn rate_limit_delay_starts_after_response_and_handles_overflow() {
    let batch_started = Utc::now() - TimeDelta::hours(1);
    let before_response = Utc::now();
    let error = RuntimeError::GithubUnavailable {
        operation: "get pull request".to_string(),
        status: reqwest::StatusCode::TOO_MANY_REQUESTS,
        message: "限流".to_string(),
        retry_after: Some(Duration::from_secs(600)),
    };
    assert!(retry_check_at(batch_started, &error) >= before_response + TimeDelta::seconds(600));
    let overflow = RuntimeError::GithubUnavailable {
        operation: "get pull request".to_string(),
        status: reqwest::StatusCode::FORBIDDEN,
        message: "超长等待".to_string(),
        retry_after: Some(Duration::MAX),
    };
    assert_eq!(
        DateTime::<Utc>::MAX_UTC,
        retry_check_at(batch_started, &overflow)
    );
}

#[tokio::test]
async fn due_batch_has_a_small_fixed_budget() {
    let now = Utc::now();
    let ops = FakeCiWatchOps::default();
    let watches = (0..100).map(|_| watch(now)).collect::<Vec<_>>();
    *ops.evaluations.lock().expect("evaluations lock") = watches
        .iter()
        .map(|watch| {
            Ok(EvaluatedProjectReviewPr {
                pr: watch.pr,
                head_sha: Some(watch.head_sha.clone()),
                skip_reason: Some(ProjectReviewSkipReason::CiPending),
            })
        })
        .collect();
    *ops.due.lock().expect("due lock") = watches.clone();

    assert_eq!(
        10,
        reconcile_due_project_review_ci_watches(&ops, now)
            .await
            .expect("复核批次")
    );
    assert_eq!(
        watches
            .into_iter()
            .take(10)
            .map(|watch| (watch, next_check_at(now)))
            .collect::<Vec<_>>(),
        *ops.rescheduled.lock().expect("rescheduled lock")
    );
}

#[tokio::test]
async fn terminal_watch_is_deleted_without_enqueueing() {
    let now = Utc::now();
    for reason in [
        ProjectReviewSkipReason::PullRequestClosed,
        ProjectReviewSkipReason::Draft,
        ProjectReviewSkipReason::AlreadyReviewedCurrentHead,
    ] {
        let watch = watch(now);
        let ops = FakeCiWatchOps::default();
        ops.due.lock().expect("due lock").push(watch.clone());
        ops.evaluations
            .lock()
            .expect("evaluations lock")
            .push_back(Ok(EvaluatedProjectReviewPr {
                pr: watch.pr,
                head_sha: Some(watch.head_sha.clone()),
                skip_reason: Some(reason),
            }));

        reconcile_due_project_review_ci_watches(&ops, now)
            .await
            .expect("复核批次");

        assert_eq!(vec![watch], *ops.deleted.lock().expect("deleted lock"));
        assert!(ops.enqueued.lock().expect("enqueued lock").is_empty());
        assert!(ops.rescheduled.lock().expect("rescheduled lock").is_empty());
    }
}
