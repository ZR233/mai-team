use rusqlite::params;

use super::storage::{
    PROJECT_REVIEW_JOB_COLUMNS, open_review_job_connection, project_review_job_record,
};
use super::*;

const MAX_REVIEW_PAGE_SIZE: usize = 100;

impl MaiStore {
    pub async fn load_project_pull_request_reviews(
        &self,
        project_id: ProjectId,
        page: usize,
        page_size: usize,
    ) -> Result<ProjectPullRequestReviewPage> {
        let offset = review_page_offset(page, page_size)?;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = open_review_job_connection(&path)?;
            let transaction = connection.transaction()?;
            let (total_items, summary) = load_review_summary(&transaction, project_id)?;
            let reviews =
                load_review_page(&transaction, project_id, usize_to_i64(page_size), offset)?;
            transaction.commit()?;
            Ok(ProjectPullRequestReviewPage {
                reviews,
                page,
                page_size,
                total_items,
                total_pages: total_pages(total_items, page_size),
                summary,
            })
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!("pull request review page task failed: {error}"))
        })?
    }

    pub async fn load_project_pull_request_review_history(
        &self,
        project_id: ProjectId,
        pr: u64,
        page: usize,
        page_size: usize,
    ) -> Result<ProjectPullRequestReviewHistoryPage> {
        let offset = review_page_offset(page, page_size)?;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = open_review_job_connection(&path)?;
            let transaction = connection.transaction()?;
            let total_items = load_history_count(&transaction, project_id, pr)?;
            let items = load_history_page(
                &transaction,
                project_id,
                pr,
                usize_to_i64(page_size),
                offset,
            )?;
            transaction.commit()?;
            Ok(ProjectPullRequestReviewHistoryPage {
                items,
                page,
                page_size,
                total_items,
                total_pages: total_pages(total_items, page_size),
            })
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!("pull request review history task failed: {error}"))
        })?
    }
}

// 先按 PR 选择当前状态，再计数和分页。观察记录不占执行槽，也不虚构审查历史。
fn progress_cte() -> String {
    let active = active_review_job_statuses_sql();
    format!("WITH ranked AS (
        SELECT id, pr, status, created_at, head_sha,
               COUNT(*) OVER (PARTITION BY pr) AS history_count,
               ROW_NUMBER() OVER (PARTITION BY pr ORDER BY status IN ({active}) DESC, created_at DESC, id DESC) AS rn
        FROM project_review_jobs WHERE project_id=?1
    ), latest AS (SELECT * FROM ranked WHERE rn=1),
    waiting AS (
        SELECT w.* FROM project_review_ci_watches w
        LEFT JOIN latest l ON l.pr=w.pr
        LEFT JOIN project_pull_request_states p ON p.project_id=w.project_id AND p.pr=w.pr
        WHERE w.project_id=?1 AND COALESCE(p.state,'open')='open'
        AND (l.id IS NULL OR (l.status NOT IN ({active}) AND (l.head_sha<>w.head_sha OR l.status<>'succeeded')))
    ), progress AS (
        SELECT l.pr,l.id,l.status,l.created_at,l.history_count,NULL AS waiting_head,NULL AS next_check_at,NULL AS wait_reason
        FROM latest l WHERE NOT EXISTS(SELECT 1 FROM waiting w WHERE w.pr=l.pr)
        UNION ALL
        SELECT w.pr,NULL,'waiting_ci',w.created_at,COALESCE(l.history_count,0),w.head_sha,w.next_check_at,w.reason
        FROM waiting w LEFT JOIN latest l ON l.pr=w.pr
    )")
}

fn load_review_summary(
    transaction: &rusqlite::Transaction<'_>,
    project_id: ProjectId,
) -> Result<(usize, ProjectPullRequestReviewStatusSummary)> {
    let mut summary = ProjectPullRequestReviewStatusSummary::default();
    let mut total = 0;
    let mut query = transaction.prepare(&format!(
        "{} SELECT status,COUNT(*) FROM progress GROUP BY status",
        progress_cte()
    ))?;
    let mut rows = query.query([project_id.to_string()])?;
    while let Some(row) = rows.next()? {
        let count = count_to_usize(row.get(1)?, "review status total")?;
        total += count;
        let status: String = row.get(0)?;
        if status == "waiting_ci" {
            summary.waiting_ci = count;
            continue;
        }
        use ProjectReviewJobStatus as Status;
        let status =
            Status::from_str(&status).map_err(|e| StoreError::InvalidConfig(e.to_string()))?;
        if Status::ACTIVE.contains(&status) {
            summary.active += count;
        }
        match status {
            Status::Queued => summary.queued = count,
            Status::Preparing => summary.preparing = count,
            Status::Running => summary.running = count,
            Status::Succeeded => summary.succeeded = count,
            Status::Skipped => summary.skipped = count,
            Status::Failed => summary.failed = count,
            Status::Cancelled
            | Status::Superseded
            | Status::SubmissionPending
            | Status::Reconciling
            | Status::RetryWaiting => {}
        }
    }
    Ok((total, summary))
}

fn load_review_page(
    transaction: &rusqlite::Transaction<'_>,
    project_id: ProjectId,
    page_size: i64,
    offset: i64,
) -> Result<Vec<ProjectPullRequestReviewSummary>> {
    use mai_protocol::ProjectReviewProgress;
    let columns = PROJECT_REVIEW_JOB_COLUMNS
        .split(',')
        .map(|column| format!("j.{}", column.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    let active = active_review_job_statuses_sql();
    let sql=format!("{} SELECT {columns}, p.pr AS number,p.history_count,p.waiting_head,p.created_at AS since,p.next_check_at,p.wait_reason,
        lifecycle.state,lifecycle.state_changed_at
        FROM progress p LEFT JOIN project_review_jobs j ON j.id=p.id
        LEFT JOIN project_pull_request_states lifecycle ON lifecycle.project_id=?1 AND lifecycle.pr=p.pr
        ORDER BY CASE WHEN lifecycle.state='closed' THEN 5 WHEN lifecycle.state='merged' THEN 4
            WHEN p.status IN ({active}) THEN 0 WHEN p.status='waiting_ci' THEN 1
            WHEN json_extract(j.submission_receipt_json,'$.event')='approve' THEN 2 ELSE 3 END,
            p.created_at DESC,p.id DESC,p.pr DESC LIMIT ?2 OFFSET ?3",progress_cte());
    let mut statement = transaction.prepare(&sql)?;
    let mut rows = statement.query(params![project_id.to_string(), page_size, offset])?;
    let mut reviews = Vec::new();
    while let Some(row) = rows.next()? {
        let progress = match row.get::<_, Option<String>>("waiting_head")? {
            Some(head_sha) => ProjectReviewProgress::WaitingCi {
                reason: if row.get::<_, String>("wait_reason")?
                    == crate::review_ci_watches::EVIDENCE_WAIT
                {
                    mai_protocol::ReviewCiWaitReason::EvidenceIncomplete
                } else {
                    mai_protocol::ReviewCiWaitReason::ChecksPending
                },
                head_sha,
                since: DateTime::parse_from_rfc3339(&row.get::<_, String>("since")?)?
                    .with_timezone(&Utc),
                next_check_at: DateTime::parse_from_rfc3339(
                    &row.get::<_, String>("next_check_at")?,
                )?
                .with_timezone(&Utc),
            },
            None => ProjectReviewProgress::LatestJob(Box::new(
                project_review_job_record(row)?.into_summary()?,
            )),
        };
        let lifecycle_state = row
            .get::<_, Option<String>>("state")?
            .map(|s| {
                ProjectPullRequestLifecycleState::from_str(&s)
                    .map_err(|e| StoreError::InvalidConfig(e.to_string()))
            })
            .transpose()?
            .unwrap_or_default();
        let state_changed_at = row
            .get::<_, Option<String>>("state_changed_at")?
            .map(|s| DateTime::parse_from_rfc3339(&s).map(|v| v.with_timezone(&Utc)))
            .transpose()?;
        reviews.push(ProjectPullRequestReviewSummary {
            pr: i64_to_u64(row.get("number")?),
            progress,
            history_count: count_to_usize(row.get("history_count")?, "review history total")?,
            lifecycle_state,
            state_changed_at,
        });
    }
    Ok(reviews)
}

fn active_review_job_statuses_sql() -> String {
    ProjectReviewJobStatus::ACTIVE
        .iter()
        .map(|status| format!("'{status}'"))
        .collect::<Vec<_>>()
        .join(",")
}

fn load_history_count(
    transaction: &rusqlite::Transaction<'_>,
    project_id: ProjectId,
    pr: u64,
) -> Result<usize> {
    let count = transaction.query_row(
        "SELECT COUNT(*) FROM project_review_jobs WHERE project_id = ?1 AND pr = ?2",
        params![project_id.to_string(), u64_to_i64(pr)],
        |row| row.get::<_, i64>(0),
    )?;
    count_to_usize(count, "review history total")
}

fn load_history_page(
    transaction: &rusqlite::Transaction<'_>,
    project_id: ProjectId,
    pr: u64,
    page_size: i64,
    offset: i64,
) -> Result<Vec<ProjectPullRequestReviewHistoryItem>> {
    let sql = format!(
        "SELECT {PROJECT_REVIEW_JOB_COLUMNS}
         FROM project_review_jobs
         WHERE project_id = ?1 AND pr = ?2
         ORDER BY created_at DESC, id DESC LIMIT ?3 OFFSET ?4"
    );
    let mut statement = transaction.prepare(&sql)?;
    let rows = statement.query_map(
        params![project_id.to_string(), u64_to_i64(pr), page_size, offset],
        project_review_job_record,
    )?;
    let mut items = Vec::new();
    for row in rows {
        items.push(ProjectPullRequestReviewHistoryItem {
            job: row?.into_summary()?,
        });
    }
    Ok(items)
}

fn review_page_offset(page: usize, page_size: usize) -> Result<i64> {
    if page == 0 {
        return Err(StoreError::InvalidConfig(
            "review page must be at least 1".to_string(),
        ));
    }
    if !(1..=MAX_REVIEW_PAGE_SIZE).contains(&page_size) {
        return Err(StoreError::InvalidConfig(format!(
            "review page_size must be between 1 and {MAX_REVIEW_PAGE_SIZE}"
        )));
    }
    let offset = page
        .checked_sub(1)
        .and_then(|index| index.checked_mul(page_size))
        .ok_or_else(|| StoreError::InvalidConfig("review page offset overflow".to_string()))?;
    i64::try_from(offset)
        .map_err(|_| StoreError::InvalidConfig("review page offset exceeds SQLite".to_string()))
}

fn count_to_usize(value: i64, label: &str) -> Result<usize> {
    usize::try_from(value)
        .map_err(|_| StoreError::InvalidConfig(format!("{label} is outside usize range")))
}

fn total_pages(total_items: usize, page_size: usize) -> usize {
    total_items.div_ceil(page_size)
}
