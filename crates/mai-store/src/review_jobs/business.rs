//! 不产生正式 GitHub Review 的业务结果。归档执行、结束任务、建立观察必须在同一写事务内。
use chrono::{DateTime, Utc};
use mai_protocol::{
    ProjectReviewJobStatus, ProjectReviewJobSummary, ProjectReviewOutcome, ProjectReviewRunStatus,
    ProjectReviewRunSummary, ProjectReviewSkipReason,
};
use rusqlite::{Connection, params};

use crate::{Result, StoreError};

pub(super) fn finish_business_outcome(
    db: &Connection,
    job: &mut ProjectReviewJobSummary,
    run: &ProjectReviewRunSummary,
    finished_at: DateTime<Utc>,
) -> Result<()> {
    let (status, skip, expected) = match run.outcome {
        Some(ProjectReviewOutcome::ClosedWithComment) => (
            ProjectReviewJobStatus::Succeeded,
            None,
            ProjectReviewRunStatus::Succeeded,
        ),
        Some(ProjectReviewOutcome::CiEvidenceIncomplete) => (
            ProjectReviewJobStatus::Skipped,
            Some(ProjectReviewSkipReason::CiPending),
            ProjectReviewRunStatus::Completed,
        ),
        Some(
            ProjectReviewOutcome::ReviewSubmitted
            | ProjectReviewOutcome::NoEligiblePr
            | ProjectReviewOutcome::Failed,
        )
        | None => return Ok(()),
    };
    // 正式提交的对账，以及新提交替换旧任务，始终优先于模型的最终报告。
    if job.status.is_terminal()
        || job.submission_intent.is_some()
        || job.submission_receipt.is_some()
    {
        return Ok(());
    }
    if run.status != expected
        || run.pr != Some(job.pr)
        || run.review_event.is_some()
        || run.failure.is_some()
        || job.lease_owner.is_none()
        || job
            .lease_expires_at
            .is_none_or(|until| until <= finished_at)
        || job.active_run_id != Some(run.id)
        || job.attempt_count != run.attempt_index
    {
        return Err(StoreError::DataIntegrity(format!(
            "审查 {} 业务结果与当前执行不一致",
            job.id
        )));
    }
    job.status = status;
    job.skip_reason = skip;
    job.failure = None;
    job.next_attempt_at = None;
    job.finished_at = Some(finished_at);
    job.updated_at = finished_at.max(job.updated_at);
    super::upsert_job(db, job)?;
    if job.skip_reason.is_some() {
        // 旧 delivery 已经归属于本次执行。新证据唤醒时不能再用它把新任务去重到旧任务。
        db.execute(
            "INSERT INTO project_review_ci_watches
              (id,project_id,pr,head_sha,delivery_id,reason,next_check_at,created_at,updated_at)
             VALUES (?1,?2,?3,?4,NULL,?5,?6,?7,?6)
             ON CONFLICT(id) DO UPDATE SET delivery_id=NULL, reason=excluded.reason,
                next_check_at=excluded.next_check_at,created_at=excluded.created_at,updated_at=excluded.updated_at
             WHERE project_review_ci_watches.head_sha=excluded.head_sha",
            params![format!("{}:{}",job.project_id,job.pr),job.project_id.to_string(),
                crate::u64_to_i64(job.pr),job.head_sha,crate::review_ci_watches::EVIDENCE_WAIT,
                finished_at.to_rfc3339(),run.started_at.to_rfc3339()],
        )?;
    }
    Ok(())
}

pub(super) fn awaiting_evidence(
    db: &Connection,
    candidate: &ProjectReviewJobSummary,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_review_ci_watches
          WHERE project_id=?1 AND pr=?2 AND head_sha=?3 AND reason=?4)",
        params![
            candidate.project_id.to_string(),
            crate::u64_to_i64(candidate.pr),
            candidate.head_sha,
            crate::review_ci_watches::EVIDENCE_WAIT
        ],
        |row| row.get(0),
    )?)
}
