use std::future::Future;

use mai_protocol::{
    AgentId, ProjectId, ProjectReviewDecision, ProjectReviewOutcome, ProjectReviewRunDetail,
    ProjectReviewRunStatus, ProjectReviewRunSummary, ProjectReviewRunsResponse,
    RuntimeUsageSnapshot, ThreadTurnHistory, now,
};
use mai_store::MaiStore;
use uuid::Uuid;

use crate::{Result, RuntimeError};

/// 从 reviewer 唯一拥有的 canonical Thread 读取 Run 终态快照。
///
/// 历史来自 typed SessionHistory 的已提交 effect；用量来自同一 Thread 的 canonical 累计
/// [`any_agent::thread::UsageSummary`]，不从旧 timeline CAS 或仍驻留的 attempts 重新聚合。
pub(crate) trait ReviewRunSnapshotSource: Send + Sync {
    fn snapshot(
        &self,
        reviewer_agent_id: AgentId,
        identity: Option<&super::identity::ReviewTurnIdentity>,
    ) -> impl Future<Output = Result<ReviewRunSnapshot>> + Send;
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ReviewRunSnapshot {
    pub(crate) usage: RuntimeUsageSnapshot,
    pub(crate) history: Option<ThreadTurnHistory>,
    pub(crate) history_status: mai_protocol::ProjectReviewHistoryStatus,
}

#[derive(Debug, Clone)]
pub(crate) struct FinishReviewRun {
    pub(crate) run_id: Uuid,
    pub(crate) project_id: ProjectId,
    pub(crate) reviewer_agent_id: Option<AgentId>,
    pub(crate) status: ProjectReviewRunStatus,
    pub(crate) outcome: Option<ProjectReviewOutcome>,
    pub(crate) review_event: Option<ProjectReviewDecision>,
    pub(crate) pr: Option<u64>,
    pub(crate) summary_text: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) failure: Option<mai_protocol::ProjectReviewFailure>,
}

pub(crate) async fn list_project_review_runs(
    store: &MaiStore,
    project_id: ProjectId,
    offset: usize,
    limit: usize,
) -> Result<ProjectReviewRunsResponse> {
    let runs = store
        .load_project_review_runs(project_id, None, offset, limit)
        .await?;
    Ok(ProjectReviewRunsResponse { runs })
}

pub(crate) async fn get_project_review_run(
    store: &MaiStore,
    project_id: ProjectId,
    run_id: Uuid,
) -> Result<ProjectReviewRunDetail> {
    store
        .load_project_review_run(project_id, run_id)
        .await?
        .ok_or(RuntimeError::ProjectReviewRunNotFound(run_id))
}

pub(crate) async fn record_project_review_startup_failure(
    store: &MaiStore,
    project_id: ProjectId,
    error: String,
) -> Result<()> {
    let run_id = Uuid::new_v4();
    save_project_review_run_status(
        store,
        ProjectReviewRunSummary {
            id: run_id,
            job_id: None,
            attempt_index: 1,
            project_id,
            reviewer_agent_id: None,
            input_id: None,
            turn_id: None,
            started_at: now(),
            finished_at: Some(now()),
            status: ProjectReviewRunStatus::Failed,
            outcome: Some(ProjectReviewOutcome::Failed),
            review_event: None,
            pr: None,
            summary: None,
            error: Some(error),
            failure: None,
            usage: RuntimeUsageSnapshot::default(),
            history_status: Default::default(),
            history_archive_id: None,
            history_archived_at: None,
        },
        None,
    )
    .await
}

pub(crate) async fn save_project_review_run_status(
    store: &MaiStore,
    summary: ProjectReviewRunSummary,
    history: Option<ThreadTurnHistory>,
) -> Result<()> {
    store
        .save_project_review_run(&ProjectReviewRunDetail { summary, history })
        .await?;
    Ok(())
}

pub(crate) async fn bind_project_review_run_input(
    store: &MaiStore,
    project_id: ProjectId,
    run_id: Uuid,
    reviewer_agent_id: AgentId,
    input_id: mai_protocol::InputId,
) -> Result<()> {
    store
        .bind_active_project_review_run_input(project_id, run_id, reviewer_agent_id, input_id)
        .await?;
    Ok(())
}

/// 绑定续跑 attempt 的真实 SDK turn 身份；不写 input_id，避免把 turn 当作受理输入。
pub(crate) async fn bind_project_review_run_turn(
    store: &MaiStore,
    project_id: ProjectId,
    run_id: Uuid,
    reviewer_agent_id: AgentId,
    turn_id: mai_protocol::TurnId,
) -> Result<()> {
    store
        .bind_active_project_review_run_turn(project_id, run_id, reviewer_agent_id, turn_id)
        .await?;
    Ok(())
}

pub(crate) async fn finish_project_review_run(
    store: &MaiStore,
    snapshot_source: &impl ReviewRunSnapshotSource,
    request: FinishReviewRun,
) -> Result<()> {
    finish_project_review_run_at(
        store,
        snapshot_source,
        request,
        now(),
        ReviewRunFinalizationMode::ActiveAttempt,
    )
    .await
}

pub(crate) async fn finish_expired_project_review_run(
    store: &MaiStore,
    snapshot_source: &impl ReviewRunSnapshotSource,
    request: FinishReviewRun,
) -> Result<()> {
    finish_project_review_run_at(
        store,
        snapshot_source,
        request,
        now(),
        ReviewRunFinalizationMode::ExpiredRecovery,
    )
    .await
}

#[derive(Clone, Copy)]
enum ReviewRunFinalizationMode {
    ActiveAttempt,
    ExpiredOwnedAttempt(chrono::DateTime<chrono::Utc>),
    ExpiredRecovery,
}

async fn finish_project_review_run_at(
    store: &MaiStore,
    snapshot_source: &impl ReviewRunSnapshotSource,
    request: FinishReviewRun,
    finished_at: chrono::DateTime<chrono::Utc>,
    mode: ReviewRunFinalizationMode,
) -> Result<()> {
    let Some(existing) = store
        .load_project_review_run(request.project_id, request.run_id)
        .await?
    else {
        return Err(RuntimeError::ProjectReviewRunNotFound(request.run_id));
    };
    let reviewer_agent_id = request
        .reviewer_agent_id
        .or(existing.summary.reviewer_agent_id);
    let identity = super::identity::ReviewTurnIdentity::from_run(&existing.summary);
    // 身份是唯一事实来源：收尾只保留绑定阶段真实写入的受理输入，绝不从 turn 列回推。
    let input_id = existing.summary.input_id.clone();
    let known_turn_id = existing
        .summary
        .input_id
        .as_ref()
        .and(existing.summary.turn_id.clone());
    use mai_protocol::ProjectReviewHistoryStatus;
    let mut snapshot_result = if let Some(reviewer_agent_id) = reviewer_agent_id {
        snapshot_source
            .snapshot(reviewer_agent_id, identity.as_ref())
            .await
    } else {
        Ok(ReviewRunSnapshot::default())
    };
    // 旧格式只认归档证据：turn 列存旧受理输入时，按 turn 查不到、按该值当输入能查到。
    // input_id 为空本身不是证据——新续跑行同样为空。
    let isolate_legacy =
        existing.summary.history_status == ProjectReviewHistoryStatus::PlV2Archived;
    if !matches!(mode, ReviewRunFinalizationMode::ActiveAttempt)
        && !isolate_legacy
        && existing.summary.input_id.is_none()
        && let (Some(reviewer_agent_id), Some(turn_column)) =
            (reviewer_agent_id, existing.summary.turn_id.as_deref())
        && let Some(archived) = confirm_legacy_input_identity(
            snapshot_source,
            reviewer_agent_id,
            &snapshot_result,
            turn_column,
        )
        .await
    {
        snapshot_result = Ok(archived);
    }
    let mut diagnostic = None;
    let mut snapshot = match snapshot_result {
        Ok(snapshot) => snapshot,
        Err(error) if permanent_history_error(&error) => {
            diagnostic = Some(format!("规范 Thread 历史不可恢复：{error}"));
            ReviewRunSnapshot::default()
        }
        Err(error) => return Err(error),
    };
    if reviewer_agent_id.is_some() && identity.is_some() && snapshot.history.is_none() {
        let never_started = snapshot.history_status == ProjectReviewHistoryStatus::NotStarted;
        if !never_started || request.status == ProjectReviewRunStatus::Succeeded {
            // 已确认的业务结果与可丢弃的会话历史分别持久化，收据仍由原事务校验。
            diagnostic.get_or_insert_with(|| "未取得完整的审查会话历史".into());
        }
    }
    let error = if let Some(diagnostic) = diagnostic {
        tracing::warn!(project_id = %request.project_id, run_id = %request.run_id, %diagnostic,
            "审查历史不可用，按已确认的执行结果结束审查");
        if snapshot.usage == RuntimeUsageSnapshot::default() {
            snapshot.usage = existing.summary.usage.clone();
        }
        snapshot.history_status =
            if existing.summary.history_status == ProjectReviewHistoryStatus::PlV2Archived {
                ProjectReviewHistoryStatus::PlV2Archived
            } else {
                ProjectReviewHistoryStatus::Unavailable
            };
        Some(match request.error {
            Some(original) => format!("{original}; {diagnostic}"),
            None => diagnostic,
        })
    } else {
        request.error
    };

    let turn_id = snapshot
        .history
        .as_ref()
        .map(|history| history.turn.id.clone())
        .or(known_turn_id);
    let detail = ProjectReviewRunDetail {
        summary: ProjectReviewRunSummary {
            id: request.run_id,
            job_id: existing.summary.job_id,
            attempt_index: existing.summary.attempt_index,
            project_id: request.project_id,
            reviewer_agent_id,
            input_id,
            turn_id,
            started_at: existing.summary.started_at,
            finished_at: Some(finished_at),
            status: request.status,
            outcome: request.outcome,
            review_event: request.review_event,
            pr: request.pr.or(existing.summary.pr),
            summary: request.summary_text,
            error,
            failure: request.failure,
            usage: snapshot.usage,
            history_status: snapshot.history_status,
            history_archive_id: existing.summary.history_archive_id,
            history_archived_at: existing.summary.history_archived_at,
        },
        history: snapshot.history,
    };
    match mode {
        ReviewRunFinalizationMode::ExpiredOwnedAttempt(at) => {
            store.finish_expired_owned_review_run(&detail, at).await?;
        }
        ReviewRunFinalizationMode::ActiveAttempt => {
            store.finish_project_review_run(&detail).await?;
        }
        ReviewRunFinalizationMode::ExpiredRecovery => {
            store.finish_expired_project_review_run(&detail).await?;
        }
    }
    Ok(())
}

/// 旧格式确认：只有归档能以输入身份读出该轮次时，才把 turn 列的值当作旧的受理输入。
async fn confirm_legacy_input_identity(
    snapshot_source: &impl ReviewRunSnapshotSource,
    reviewer_agent_id: AgentId,
    primary: &Result<ReviewRunSnapshot>,
    turn_column: &str,
) -> Option<ReviewRunSnapshot> {
    let turn_missing = match primary {
        Ok(snapshot) => snapshot.history.is_none(),
        Err(error) => permanent_history_error(error),
    };
    if !turn_missing {
        return None;
    }
    let legacy = super::identity::ReviewTurnIdentity::Input(turn_column.to_owned());
    match snapshot_source
        .snapshot(reviewer_agent_id, Some(&legacy))
        .await
    {
        Ok(snapshot) if snapshot.history.is_some() => Some(snapshot),
        _ => None,
    }
}

// 只隔离确定的数据错误。忙、I/O、尚未发布的写入或历史 flush 失败仍由 worker 重试。
fn permanent_history_error(error: &RuntimeError) -> bool {
    matches!(error, RuntimeError::SessionStore(error) if error.is_invalid_history())
}

fn count_recovered_run(result: Result<()>, run_id: Uuid) -> Result<usize> {
    match result {
        Ok(()) => Ok(1),
        Err(error)
            if matches!(
                error,
                RuntimeError::Store(mai_store::StoreError::DataIntegrity(_))
            ) || permanent_history_error(&error) =>
        {
            tracing::warn!(%run_id, %error, "保留无法归档的审查 Run，只阻止相关 PR 接管");
            Ok(0)
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn recover_expired_terminal_project_review_runs(
    store: &MaiStore,
    snapshot_source: &impl ReviewRunSnapshotSource,
    project_id: ProjectId,
    recovered_at: chrono::DateTime<chrono::Utc>,
) -> Result<usize> {
    let candidates = store
        .load_expired_unfinished_terminal_project_review_attempts(project_id, recovered_at)
        .await?;
    let mut recovered = 0;
    for (job, run) in candidates {
        let run_id = run.id;
        let result = finish_terminal_project_review_run(
            store,
            snapshot_source,
            &job,
            run,
            job.finished_at.unwrap_or(recovered_at),
            ReviewRunFinalizationMode::ExpiredOwnedAttempt(recovered_at),
        )
        .await;
        recovered += count_recovered_run(result, run_id)?;
    }
    Ok(recovered)
}

pub(crate) async fn finish_owned_terminal_project_review_run(
    store: &MaiStore,
    snapshot_source: &impl ReviewRunSnapshotSource,
    job: mai_protocol::ProjectReviewJobSummary,
    owner: String,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    if !job.status.is_terminal()
        || job.lease_owner.as_deref() != Some(owner.as_str())
        || job
            .lease_expires_at
            .is_none_or(|lease_expires_at| lease_expires_at <= now)
    {
        return Err(RuntimeError::InvalidInput(format!(
            "review job {} is not terminal with an unexpired lease owned by {owner}",
            job.id
        )));
    }
    let run_id = job.active_run_id.ok_or_else(|| {
        RuntimeError::InvalidInput(format!(
            "terminal review job {} has no active Run to finish",
            job.id
        ))
    })?;
    let run = store
        .load_project_review_run(job.project_id, run_id)
        .await?
        .ok_or_else(|| {
            RuntimeError::InvalidInput(format!(
                "terminal review job {} references missing active Run {run_id}",
                job.id
            ))
        })?
        .summary;
    if run.job_id != Some(job.id) {
        return Err(RuntimeError::InvalidInput(format!(
            "terminal review job {} does not own active Run {run_id}",
            job.id
        )));
    }
    finish_terminal_project_review_run(
        store,
        snapshot_source,
        &job,
        run,
        job.finished_at.unwrap_or(now),
        ReviewRunFinalizationMode::ActiveAttempt,
    )
    .await
}

async fn finish_terminal_project_review_run(
    store: &MaiStore,
    snapshot_source: &impl ReviewRunSnapshotSource,
    job: &mai_protocol::ProjectReviewJobSummary,
    run: ProjectReviewRunSummary,
    finished_at: chrono::DateTime<chrono::Utc>,
    mode: ReviewRunFinalizationMode,
) -> Result<()> {
    let receipt = job.submission_receipt.as_ref();
    let submitted =
        job.status == mai_protocol::ProjectReviewJobStatus::Succeeded && receipt.is_some();
    finish_project_review_run_at(
        store,
        snapshot_source,
        FinishReviewRun {
            run_id: run.id,
            project_id: run.project_id,
            reviewer_agent_id: run.reviewer_agent_id,
            status: if submitted {
                ProjectReviewRunStatus::Succeeded
            } else {
                ProjectReviewRunStatus::Interrupted
            },
            outcome: submitted.then_some(ProjectReviewOutcome::ReviewSubmitted),
            review_event: receipt.map(|receipt| receipt.event.clone()),
            pr: run.pr,
            summary_text: run
                .summary
                .or_else(|| submitted.then(|| "GitHub review submission recorded.".to_string())),
            error: (!submitted).then(|| {
                run.error.unwrap_or_else(|| {
                    "review attempt completion was not persisted before its lease expired"
                        .to_string()
                })
            }),
            failure: if submitted { None } else { run.failure },
        },
        finished_at,
        mode,
    )
    .await
}

pub(crate) async fn archive_expired_project_review_runs(
    store: &MaiStore,
    snapshot_source: &impl ReviewRunSnapshotSource,
    project_id: ProjectId,
    recovered_at: chrono::DateTime<chrono::Utc>,
) -> Result<usize> {
    let attempts = store
        .load_expired_unfinished_active_project_review_attempts(project_id, recovered_at)
        .await?;
    let mut archived = 0;
    for (_job, run) in attempts {
        let result = finish_project_review_run_at(
            store,
            snapshot_source,
            FinishReviewRun {
                run_id: run.id,
                project_id: run.project_id,
                reviewer_agent_id: run.reviewer_agent_id,
                status: ProjectReviewRunStatus::Interrupted,
                outcome: None,
                review_event: None,
                pr: run.pr,
                summary_text: run.summary,
                error: Some(run.error.unwrap_or_else(|| {
                    "review attempt lease expired before completion".to_string()
                })),
                failure: run.failure,
            },
            recovered_at,
            ReviewRunFinalizationMode::ExpiredOwnedAttempt(recovered_at),
        )
        .await;
        archived += count_recovered_run(result, run.id)?;
    }
    Ok(archived)
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, Utc};
    use mai_protocol::{CompletedTurnState, TurnCompletion};
    use mai_protocol::{
        ProjectReviewJobSource, ProjectReviewJobStatus, ProjectReviewJobSummary,
        ProjectReviewSubmissionIntent, ProjectReviewSubmissionReceipt, ThreadContextDisposition,
        Turn, TurnState,
    };
    use pretty_assertions::assert_eq;
    use tempfile::tempdir;

    use super::*;
    use crate::projects::review::job::{NewProjectReviewJob, new_project_review_job};

    #[derive(Clone)]
    struct FixedSnapshotSource {
        snapshot: ReviewRunSnapshot,
    }

    impl ReviewRunSnapshotSource for FixedSnapshotSource {
        async fn snapshot(
            &self,
            _reviewer_agent_id: AgentId,
            _identity: Option<&crate::projects::review::identity::ReviewTurnIdentity>,
        ) -> Result<ReviewRunSnapshot> {
            Ok(self.snapshot.clone())
        }
    }

    #[tokio::test]
    async fn expired_legacy_run_without_history_does_not_block_next_job_or_reopen_submission() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("store.db");
        let store = MaiStore::open_with_config_path(&db, dir.path().join("config.toml"))
            .await
            .unwrap();
        let (already_submitted, legacy, _) = receipted_attempt(&store, 101).await;
        let project_id = already_submitted.project_id;
        let legacy_input = legacy.input_id.as_deref().unwrap();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute(
                "UPDATE project_review_runs SET turn_id = ?1, input_id = NULL WHERE id = ?2",
                rusqlite::params![legacy_input, legacy.id.to_string()],
            )
            .unwrap();
        let mut same_pr = new_project_review_job(NewProjectReviewJob {
            project_id,
            pr: already_submitted.pr,
            head_sha: "replacement-head".into(),
            source: ProjectReviewJobSource::Manual,
            delivery_id: None,
            reason: "同 PR 接管测试".into(),
        });
        same_pr.next_attempt_at = Some(Utc::now() - TimeDelta::seconds(1));
        let replacement_id = same_pr.id;
        store.enqueue_project_review_job(same_pr).await.unwrap();
        let next = new_project_review_job(NewProjectReviewJob {
            project_id,
            pr: 102,
            head_sha: "next-head".into(),
            source: ProjectReviewJobSource::Manual,
            delivery_id: None,
            reason: "同项目后续 Job".into(),
        });
        store
            .enqueue_project_review_job(next.clone())
            .await
            .unwrap();
        let now = Utc::now() + TimeDelta::hours(1);
        let missing_history = FixedSnapshotSource {
            snapshot: ReviewRunSnapshot::default(),
        };
        // 缺失历史不能推断旧输入身份，也不能阻止同一 PR 接管。
        let recovery =
            recover_expired_terminal_project_review_runs(&store, &missing_history, project_id, now)
                .await
                .unwrap();
        assert_eq!(1, recovery);
        let finished = store
            .load_project_review_run(project_id, legacy.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                true,
                None,
                mai_protocol::ProjectReviewHistoryStatus::Unavailable
            ),
            (
                finished.summary.finished_at.is_some(),
                finished.summary.input_id,
                finished.summary.history_status
            )
        );
        store
            .recover_expired_project_review_jobs(project_id, now)
            .await
            .unwrap();
        let recorded = store
            .load_project_review_job(project_id, already_submitted.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                recorded.status,
                recorded.active_run_id,
                recorded.submission_intent,
                recorded.submission_receipt
            ),
            (
                ProjectReviewJobStatus::Succeeded,
                None,
                already_submitted.submission_intent,
                already_submitted.submission_receipt
            )
        );
        let claimed = store
            .claim_due_project_review_job(
                project_id,
                "next".into(),
                now,
                now + TimeDelta::minutes(1),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, replacement_id);
    }

    async fn receipted_attempt(
        store: &MaiStore,
        pr: u64,
    ) -> (
        ProjectReviewJobSummary,
        ProjectReviewRunSummary,
        ThreadTurnHistory,
    ) {
        let project_id = Uuid::new_v4();
        insert_review_project(&store, project_id).await;
        let job = new_project_review_job(NewProjectReviewJob {
            project_id,
            pr,
            head_sha: format!("head-{pr}"),
            source: ProjectReviewJobSource::Manual,
            delivery_id: None,
            reason: "test".to_string(),
        });
        let job_id = job.id;
        store
            .enqueue_project_review_job(job.clone())
            .await
            .expect("enqueue job");
        let started_at = Utc::now() + TimeDelta::seconds(1);
        let owner = format!("worker-{pr}");
        let claimed = store
            .claim_due_project_review_job(
                project_id,
                owner.clone(),
                started_at,
                started_at + TimeDelta::minutes(10),
            )
            .await
            .expect("claim job")
            .expect("claimed job");
        let run_id = Uuid::new_v4();
        let mut active_job = store
            .begin_claimed_project_review_attempt(job_id, owner.clone(), run_id, started_at)
            .await
            .expect("begin attempt");
        let reviewer_agent_id = Uuid::new_v4();
        let turn_id = format!("turn-{pr}");
        insert_review_agent(&store, &job, reviewer_agent_id).await;
        active_job.status = ProjectReviewJobStatus::Running;
        active_job.reviewer_agent_id = Some(reviewer_agent_id);
        assert!(
            store
                .save_claimed_project_review_job(active_job.clone(), owner.clone())
                .await
                .unwrap()
        );
        let caller = mai_store::ReviewSubmissionCaller {
            project_id,
            run_id,
            reviewer_id: reviewer_agent_id,
            owner,
            identity: mai_store::ReviewSubmissionRunIdentity::Input(turn_id.clone()),
        };
        bind_project_review_run_input(
            store,
            project_id,
            run_id,
            reviewer_agent_id,
            turn_id.clone(),
        )
        .await
        .expect("record reviewer turn");
        let submitted_at = started_at + TimeDelta::minutes(4);
        store
            .record_project_review_submission_intent(
                caller,
                ProjectReviewSubmissionIntent {
                    job_id,
                    head_sha: active_job.head_sha.clone(),
                    event: ProjectReviewDecision::Approve,
                    body_hash: format!("hash-{pr}"),
                    comment_count: 0,
                    created_at: started_at,
                },
            )
            .await
            .expect("record intent");
        let job = store
            .record_project_review_submission_receipt(
                job_id,
                ProjectReviewSubmissionReceipt {
                    github_review_id: pr,
                    event: ProjectReviewDecision::Approve,
                    head_sha: active_job.head_sha,
                    html_url: Some(format!("https://example.test/review/{pr}")),
                    submitted_at,
                },
            )
            .await
            .expect("record receipt");
        assert_eq!(claimed.id, job.id);
        let run = store
            .load_project_review_run(project_id, run_id)
            .await
            .expect("load run")
            .expect("unfinished run")
            .summary;
        let history = ThreadTurnHistory {
            turn: Turn {
                input_id: None,
                id: turn_id,
                thread_id: reviewer_agent_id.to_string(),
                revision: 0,
                state: TurnState::Completed(CompletedTurnState::new(
                    Some(started_at.timestamp_millis()),
                    submitted_at.timestamp_millis(),
                    TurnCompletion::Normal,
                )),
                updated_at: submitted_at.timestamp_millis(),
            },
            items: Vec::new(),
            context_disposition: ThreadContextDisposition::Active,
        };
        (job, run, history)
    }

    async fn insert_review_agent(
        store: &MaiStore,
        job: &ProjectReviewJobSummary,
        reviewer_id: AgentId,
    ) {
        let reviewer: mai_protocol::AgentSummary = serde_json::from_value(serde_json::json!({
            "id": reviewer_id, "project_id": job.project_id, "role": "reviewer",
            "review_run_id": job.id, "name": "审查夹具", "resource": {"state":"ready"},
            "model": "fixture", "provider_id": "fixture", "provider_name": "fixture",
            "docker_image": "unused", "created_at": Utc::now(), "updated_at": Utc::now()
        }))
        .unwrap();
        store.insert_agent(&reviewer, None).await.unwrap();
    }

    async fn insert_review_project(store: &MaiStore, id: ProjectId) {
        let project: mai_protocol::ProjectSummary = serde_json::from_value(serde_json::json!({
            "id": id, "name": "review-fixture", "status": "ready", "owner": "owner", "repo": "repo",
            "repository_id": 42, "installation_id": 0, "installation_account": "owner",
            "docker_image": "unused", "clone_status": "ready",
            "maintainer_agent_id": Uuid::new_v4(), "created_at": Utc::now(), "updated_at": Utc::now(),
            "auto_review_enabled": true
        })).unwrap();
        store.insert_project(&project).await.unwrap();
    }

    async fn test_store() -> (tempfile::TempDir, MaiStore) {
        let directory = tempdir().expect("tempdir");
        let store = MaiStore::open_with_config_and_artifact_index_path(
            directory.path().join("runtime.sqlite3"),
            directory.path().join("config.toml"),
            directory.path().join("artifacts/index"),
        )
        .await
        .expect("open store");
        (directory, store)
    }

    #[tokio::test]
    async fn owner_archives_submitted_thread_before_releasing_job_ownership() {
        let (_directory, store) = test_store().await;
        let (job, run, history) = receipted_attempt(&store, 2026).await;
        assert_eq!(ProjectReviewJobStatus::Succeeded, job.status);
        assert_eq!(Some(run.id), job.active_run_id);
        assert!(job.lease_owner.is_some());
        let source = FixedSnapshotSource {
            snapshot: ReviewRunSnapshot {
                usage: RuntimeUsageSnapshot {
                    prompt_tokens: 2,
                    cached_prompt_tokens: 1,
                    completion_tokens: 3,
                    reasoning_tokens: 4,
                    total_tokens: 10,
                    updated_at: 2,
                    ..RuntimeUsageSnapshot::default()
                },
                history: Some(history.clone()),
                ..Default::default()
            },
        };

        finish_owned_terminal_project_review_run(
            &store,
            &source,
            job.clone(),
            job.lease_owner.clone().expect("lease owner"),
            Utc::now(),
        )
        .await
        .expect("finish owned submitted attempt");
        let archived = store
            .load_project_review_run(run.project_id, run.id)
            .await
            .expect("load archived run")
            .expect("archived run");
        assert_eq!(Some(history.clone()), archived.history);
        assert_eq!(ProjectReviewRunStatus::Succeeded, archived.summary.status);
        assert_eq!(
            Some(ProjectReviewOutcome::ReviewSubmitted),
            archived.summary.outcome
        );
        assert_eq!(
            Some(ProjectReviewDecision::Approve),
            archived.summary.review_event
        );
        assert_eq!(source.snapshot.usage, archived.summary.usage);
        let completed_job = store
            .load_project_review_job(job.project_id, job.id)
            .await
            .expect("load completed job")
            .expect("completed job");
        assert_eq!(None, completed_job.active_run_id);
        assert_eq!(
            (completed_job.lease_owner, completed_job.lease_expires_at),
            (job.lease_owner, job.lease_expires_at)
        );
    }

    #[tokio::test]
    async fn terminal_recovery_waits_for_expiry_and_ignores_non_active_run() {
        let (_directory, store) = test_store().await;
        let (job, run, history) = receipted_attempt(&store, 2027).await;
        let mut stray = store
            .load_project_review_run(run.project_id, run.id)
            .await
            .expect("load active run")
            .expect("active run");
        stray.summary.id = Uuid::new_v4();
        stray.summary.attempt_index += 1;
        store
            .save_project_review_run(&stray)
            .await
            .expect("save non-active unfinished run");
        let source = FixedSnapshotSource {
            snapshot: ReviewRunSnapshot {
                usage: RuntimeUsageSnapshot::default(),
                history: Some(history),
                ..Default::default()
            },
        };

        assert_eq!(
            0,
            recover_expired_terminal_project_review_runs(
                &store,
                &source,
                job.project_id,
                Utc::now()
            )
            .await
            .expect("live terminal lease is retained")
        );
        let recovered_at = job.lease_expires_at.expect("lease expiry") + TimeDelta::seconds(1);
        assert_eq!(
            1,
            recover_expired_terminal_project_review_runs(
                &store,
                &source,
                job.project_id,
                recovered_at
            )
            .await
            .expect("recover expired terminal Run")
        );
        assert_eq!(
            stray,
            store
                .load_project_review_run(run.project_id, stray.summary.id)
                .await
                .expect("load non-active run")
                .expect("non-active run")
        );
    }

    #[tokio::test]
    async fn superseded_accepted_input_without_a_turn_releases_only_its_own_ownership() {
        let (_directory, store) = test_store().await;
        let project_id = Uuid::new_v4();
        insert_review_project(&store, project_id).await;
        let job = new_project_review_job(NewProjectReviewJob {
            project_id,
            pr: 2099,
            head_sha: "old-head".into(),
            source: ProjectReviewJobSource::Manual,
            delivery_id: None,
            reason: "test".into(),
        });
        store.enqueue_project_review_job(job.clone()).await.unwrap();
        let started_at = Utc::now() + TimeDelta::seconds(1);
        let owner = "old-worker".to_owned();
        store
            .claim_due_project_review_job(
                project_id,
                owner.clone(),
                started_at,
                started_at + TimeDelta::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        let run_id = Uuid::new_v4();
        let mut job = store
            .begin_claimed_project_review_attempt(job.id, owner, run_id, started_at)
            .await
            .unwrap();
        bind_project_review_run_input(
            &store,
            project_id,
            run_id,
            Uuid::new_v4(),
            "accepted-input".into(),
        )
        .await
        .unwrap();
        job.status = ProjectReviewJobStatus::Superseded;
        store.save_project_review_job(job.clone()).await.unwrap();
        let source = FixedSnapshotSource {
            snapshot: ReviewRunSnapshot {
                history_status: mai_protocol::ProjectReviewHistoryStatus::NotStarted,
                ..Default::default()
            },
        };
        let at = job.lease_expires_at.unwrap() + TimeDelta::seconds(1);
        assert_eq!(
            recover_expired_terminal_project_review_runs(&store, &source, job.project_id, at)
                .await
                .unwrap(),
            1
        );
        let detail = store
            .load_project_review_run(job.project_id, run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                detail.summary.status,
                detail.summary.history_status,
                detail.history
            ),
            (
                ProjectReviewRunStatus::Interrupted,
                mai_protocol::ProjectReviewHistoryStatus::NotStarted,
                None
            )
        );
        let saved = store
            .load_project_review_job(job.project_id, job.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                saved.status,
                saved.active_run_id,
                saved.lease_owner,
                saved.lease_expires_at
            ),
            (ProjectReviewJobStatus::Superseded, None, None, None)
        );
    }

    #[tokio::test]
    async fn submitted_recovery_without_thread_history_releases_job_ownership() {
        let (_directory, store) = test_store().await;
        let (job, run, _history) = receipted_attempt(&store, 2098).await;
        let source = FixedSnapshotSource {
            snapshot: ReviewRunSnapshot::default(),
        };

        let recovered_at = job.lease_expires_at.expect("lease expiry") + TimeDelta::seconds(1);
        let recovered = recover_expired_terminal_project_review_runs(
            &store,
            &source,
            job.project_id,
            recovered_at,
        )
        .await
        .expect("无法归档不应阻塞恢复批次");
        assert_eq!(1, recovered);
        let finished = store
            .load_project_review_run(run.project_id, run.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                ProjectReviewRunStatus::Succeeded,
                mai_protocol::ProjectReviewHistoryStatus::Unavailable,
                true,
                None
            ),
            (
                finished.summary.status,
                finished.summary.history_status,
                finished.summary.finished_at.is_some(),
                finished.history
            )
        );
        let saved = store
            .load_project_review_job(job.project_id, job.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (None, None, None),
            (
                saved.active_run_id,
                saved.lease_owner,
                saved.lease_expires_at
            )
        );
    }

    #[tokio::test]
    async fn recovery_waits_for_lease_expiry_before_archiving_active_attempt() {
        let (_directory, store) = test_store().await;
        let project_id = Uuid::new_v4();
        insert_review_project(&store, project_id).await;
        let job = new_project_review_job(NewProjectReviewJob {
            project_id,
            pr: 2043,
            head_sha: "head-2043".to_string(),
            source: ProjectReviewJobSource::Webhook,
            delivery_id: Some("delivery-2043".to_string()),
            reason: "test".to_string(),
        });
        store
            .enqueue_project_review_job(job.clone())
            .await
            .expect("enqueue job");
        let started_at = Utc::now() + TimeDelta::seconds(1);
        let owner = "worker-2043".to_string();
        store
            .claim_due_project_review_job(
                project_id,
                owner.clone(),
                started_at,
                started_at + TimeDelta::minutes(10),
            )
            .await
            .expect("claim job")
            .expect("claimed job");
        let run_id = Uuid::new_v4();
        let mut active_job = store
            .begin_claimed_project_review_attempt(job.id, owner.clone(), run_id, started_at)
            .await
            .expect("begin attempt");
        let reviewer_agent_id = Uuid::new_v4();
        let turn_id = "turn-2043".to_string();
        insert_review_agent(&store, &job, reviewer_agent_id).await;
        active_job.status = ProjectReviewJobStatus::Running;
        active_job.reviewer_agent_id = Some(reviewer_agent_id);
        assert!(
            store
                .save_claimed_project_review_job(active_job.clone(), owner.clone())
                .await
                .unwrap()
        );
        let caller = mai_store::ReviewSubmissionCaller {
            project_id,
            run_id,
            reviewer_id: reviewer_agent_id,
            owner,
            identity: mai_store::ReviewSubmissionRunIdentity::Input(turn_id.clone()),
        };
        bind_project_review_run_input(
            &store,
            project_id,
            run_id,
            reviewer_agent_id,
            turn_id.clone(),
        )
        .await
        .expect("record reviewer turn");
        store
            .record_project_review_submission_intent(
                caller,
                ProjectReviewSubmissionIntent {
                    job_id: job.id,
                    head_sha: job.head_sha.clone(),
                    event: ProjectReviewDecision::Approve,
                    body_hash: "hash-2043".to_string(),
                    comment_count: 0,
                    created_at: started_at,
                },
            )
            .await
            .expect("record uncertain submission intent");
        let live_recovery_at = started_at + TimeDelta::minutes(2);
        let recovered_at = started_at + TimeDelta::minutes(11);
        let history = ThreadTurnHistory {
            turn: Turn {
                input_id: None,
                id: turn_id,
                thread_id: reviewer_agent_id.to_string(),
                revision: 0,
                state: TurnState::Completed(CompletedTurnState::new(
                    Some(started_at.timestamp_millis()),
                    recovered_at.timestamp_millis(),
                    TurnCompletion::Normal,
                )),
                updated_at: recovered_at.timestamp_millis(),
            },
            items: Vec::new(),
            context_disposition: ThreadContextDisposition::Active,
        };
        let source = FixedSnapshotSource {
            snapshot: ReviewRunSnapshot {
                usage: RuntimeUsageSnapshot::default(),
                history: Some(history.clone()),
                ..Default::default()
            },
        };

        assert_eq!(
            0,
            archive_expired_project_review_runs(&store, &source, project_id, live_recovery_at)
                .await
                .expect("live lease keeps attempt active")
        );
        let live = store
            .load_project_review_run(project_id, run_id)
            .await
            .expect("load live run")
            .expect("live run");
        assert_eq!(None, live.summary.finished_at);
        assert_eq!(None, live.history);

        assert_eq!(
            1,
            archive_expired_project_review_runs(&store, &source, project_id, recovered_at)
                .await
                .expect("archive interrupted attempt")
        );
        let archived = store
            .load_project_review_run(project_id, run_id)
            .await
            .expect("load archived run")
            .expect("archived run");
        assert_eq!(ProjectReviewRunStatus::Interrupted, archived.summary.status);
        assert_eq!(Some(history.clone()), archived.history);
        let pre_recovery_job = store
            .load_project_review_job(project_id, job.id)
            .await
            .expect("load owned job")
            .expect("owned job");
        assert_eq!(Some(run_id), pre_recovery_job.active_run_id);
        assert!(pre_recovery_job.lease_owner.is_some());

        assert_eq!(
            1,
            store
                .recover_expired_project_review_jobs(project_id, recovered_at)
                .await
                .expect("recover interrupted job")
        );
        let recovered_job = store
            .load_project_review_job(project_id, job.id)
            .await
            .expect("load recovered job")
            .expect("recovered job");
        assert_eq!(ProjectReviewJobStatus::Reconciling, recovered_job.status);
        assert_eq!(None, recovered_job.active_run_id);
        assert_eq!(None, recovered_job.lease_owner);
        let receipt_at = recovered_at + TimeDelta::seconds(1);
        let submitted_job = store
            .record_project_review_submission_receipt(
                job.id,
                ProjectReviewSubmissionReceipt {
                    github_review_id: 2043,
                    event: ProjectReviewDecision::Approve,
                    head_sha: job.head_sha,
                    html_url: Some("https://example.test/review/2043".to_string()),
                    submitted_at: receipt_at,
                },
            )
            .await
            .expect("reconcile persisted GitHub submission");
        assert_eq!(ProjectReviewJobStatus::Succeeded, submitted_job.status);
        let submitted_run = store
            .load_project_review_run(project_id, run_id)
            .await
            .expect("load submitted run")
            .expect("submitted run");
        assert_eq!(
            ProjectReviewRunStatus::Succeeded,
            submitted_run.summary.status
        );
        assert_eq!(
            Some(ProjectReviewOutcome::ReviewSubmitted),
            submitted_run.summary.outcome
        );
        assert_eq!(Some(history), submitted_run.history);
        assert!(
            store
                .claim_due_project_review_cleanup_task(
                    "cleanup-after-recovery".to_string(),
                    receipt_at,
                    receipt_at + TimeDelta::minutes(5),
                )
                .await
                .expect("cleanup claim")
                .is_some()
        );
    }
}
