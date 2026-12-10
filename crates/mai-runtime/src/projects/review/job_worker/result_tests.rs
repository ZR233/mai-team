use mai_protocol::{
    ProjectReviewFailure, ProjectReviewFailureCategory, ProjectReviewJobSource,
    ProjectReviewJobStatus, RetryDisposition,
};
use pretty_assertions::assert_eq;
use uuid::Uuid;

use super::apply_review_cycle_result;
use crate::projects::review::{
    job::{NewProjectReviewJob, new_project_review_job},
    parse_project_review_cycle_report,
};

#[test]
fn business_failure_reaches_job_without_changing_retry_budget() {
    let mut job = new_project_review_job(NewProjectReviewJob {
        project_id: Uuid::new_v4(),
        pr: 42,
        head_sha: "head".into(),
        source: ProjectReviewJobSource::Webhook,
        delivery_id: None,
        reason: "fixture".into(),
    });
    let result =
        parse_project_review_cycle_report(r#"{"outcome":"failed","error":"context mismatch"}"#)
            .unwrap();
    apply_review_cycle_result(&mut job, result);

    assert_eq!(
        (job.status, job.attempt_count, job.max_attempts, job.failure),
        (
            ProjectReviewJobStatus::Failed,
            0,
            5,
            Some(ProjectReviewFailure {
                category: ProjectReviewFailureCategory::Validation,
                code: Some("reviewer_reported_failure".into()),
                http_status: None,
                message: "context mismatch".into(),
                retry: RetryDisposition::Permanent,
            }),
        ),
    );
}
