mod review_settings;
use crate::records::*;
use crate::review_jobs::storage::{open_review_job_connection, project_review_run_summary_record};
use crate::*;
pub use review_settings::ProjectSettingsPatch;
use rusqlite::params;

impl MaiStore {
    /// 创建一条新的产品项目行（含初始引用配置）。
    ///
    /// 只负责创建：ID 已存在时显式失败；普通更新必须走 [`MaiStore::save_project`]。
    pub async fn insert_project(&self, project: &ProjectSummary) -> Result<()> {
        crate::sqlite_busy::retry_sqlite_busy(|| async { self.insert_project_once(project).await })
            .await
    }

    async fn insert_project_once(&self, project: &ProjectSummary) -> Result<()> {
        crate::parent_saves::insert_project_row(self, project).await
    }

    /// 更新一条已经存在的产品项目行。
    ///
    /// 目标行不存在（例如已经被删除）时显式失败；项目已经处于 `Deleting` 时拒绝把状态改回
    /// 其它值，避免迟到的旧摘要让已开始删除的项目看起来又活了。
    pub async fn save_project(&self, project: &ProjectSummary) -> Result<()> {
        crate::sqlite_busy::retry_sqlite_busy(|| async { self.save_project_once(project).await })
            .await
    }

    async fn save_project_once(&self, project: &ProjectSummary) -> Result<()> {
        crate::parent_saves::save_project_row(self, project).await
    }

    pub async fn delete_project(&self, project_id: ProjectId) -> Result<()> {
        crate::resource_deletion::delete_project(self, project_id).await
    }

    pub async fn load_projects(&self) -> Result<Vec<ProjectSummary>> {
        let mut db = self.db.clone();
        let mut rows = Query::<List<ProjectRecordRow>>::all().exec(&mut db).await?;
        rows.sort_by(|left, right| left.created_at.cmp(&right.created_at));
        rows.into_iter()
            .map(ProjectRecordRow::into_summary)
            .collect()
    }

    pub async fn save_project_review_run(&self, run: &ProjectReviewRunDetail) -> Result<()> {
        crate::sqlite_busy::retry_sqlite_busy(|| async {
            self.save_project_review_run_once(run).await
        })
        .await
    }

    async fn save_project_review_run_once(&self, run: &ProjectReviewRunDetail) -> Result<()> {
        let mut db = self.db.clone();
        let mut tx = db.transaction().await?;
        Query::<List<ProjectReviewRunRecord>>::filter(
            ProjectReviewRunRecord::fields()
                .id()
                .eq(run.summary.id.to_string()),
        )
        .delete()
        .exec(&mut tx)
        .await?;
        toasty::create!(ProjectReviewRunRecord {
            id: run.summary.id.to_string(),
            project_id: run.summary.project_id.to_string(),
            job_id: run.summary.job_id.map(|id| id.to_string()),
            attempt_index: i64::from(run.summary.attempt_index),
            reviewer_agent_id: run.summary.reviewer_agent_id.map(|id| id.to_string()),
            input_id: run.summary.input_id.clone(),
            turn_id: run.summary.turn_id.clone(),
            started_at: run.summary.started_at.to_rfc3339(),
            finished_at: run.summary.finished_at.map(|time| time.to_rfc3339()),
            status: run.summary.status.to_string(),
            outcome: run
                .summary
                .outcome
                .as_ref()
                .map(|outcome| outcome.to_string()),
            review_event: run
                .summary
                .review_event
                .as_ref()
                .map(|event| event.to_string()),
            pr: run.summary.pr.map(u64_to_i64),
            summary: run.summary.summary.clone(),
            error: run.summary.error.clone(),
            failure_json: run
                .summary
                .failure
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            usage_json: serde_json::to_string(&run.summary.usage)?,
            history_json: run
                .history
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            history_status: run.summary.history_status.to_string(),
            history_archive_id: run.summary.history_archive_id.clone(),
            history_archived_at: run
                .summary
                .history_archived_at
                .as_ref()
                .map(chrono::DateTime::to_rfc3339),
        })
        .exec(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn load_project_review_runs(
        &self,
        project_id: ProjectId,
        since: Option<DateTime<Utc>>,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<ProjectReviewRunSummary>> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let connection = open_review_job_connection(&path)?;
            let mut runs = Vec::new();
            if let Some(since) = since {
                let mut statement = connection.prepare(
                    "SELECT id, project_id, job_id, attempt_index, reviewer_agent_id, turn_id, \
                     started_at, finished_at, status, outcome, review_event, pr, summary, error, \
                     failure_json, usage_json, history_status, history_archive_id, \
                     history_archived_at, input_id \
                     FROM project_review_runs WHERE project_id = ?1 AND started_at >= ?2 \
                     ORDER BY started_at DESC, id DESC LIMIT ?3 OFFSET ?4",
                )?;
                let rows = statement.query_map(
                    params![
                        project_id.to_string(),
                        since.to_rfc3339(),
                        usize_to_i64(limit.max(1)),
                        usize_to_i64(offset)
                    ],
                    project_review_run_summary_record,
                )?;
                for row in rows {
                    runs.push(row?.into_summary()?);
                }
            } else {
                let mut statement = connection.prepare(
                    "SELECT id, project_id, job_id, attempt_index, reviewer_agent_id, turn_id, \
                     started_at, finished_at, status, outcome, review_event, pr, summary, error, \
                     failure_json, usage_json, history_status, history_archive_id, \
                     history_archived_at, input_id \
                     FROM project_review_runs WHERE project_id = ?1 \
                     ORDER BY started_at DESC, id DESC LIMIT ?2 OFFSET ?3",
                )?;
                let rows = statement.query_map(
                    params![
                        project_id.to_string(),
                        usize_to_i64(limit.max(1)),
                        usize_to_i64(offset)
                    ],
                    project_review_run_summary_record,
                )?;
                for row in rows {
                    runs.push(row?.into_summary()?);
                }
            }
            Ok(runs)
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!("review run list task failed: {error}"))
        })?
    }

    /// 加载项目当前仍处于执行状态的 Review Run，供生命周期修复和取消使用。
    ///
    /// 此查询不分页，且只返回未结束的 `Syncing` 或 `Running` Run；不要用历史展示列表替代。
    pub async fn load_active_project_review_runs(
        &self,
        project_id: ProjectId,
    ) -> Result<Vec<ProjectReviewRunSummary>> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let connection = open_review_job_connection(&path)?;
            let mut statement = connection.prepare(
                "SELECT id, project_id, job_id, attempt_index, reviewer_agent_id, turn_id, \
                 started_at, finished_at, status, outcome, review_event, pr, summary, error, \
                 failure_json, usage_json, history_status, history_archive_id, \
                 history_archived_at, input_id \
                 FROM project_review_runs \
                 WHERE project_id = ?1 AND finished_at IS NULL \
                   AND status IN ('syncing', 'running') \
                 ORDER BY started_at DESC, id DESC",
            )?;
            let rows = statement.query_map(
                params![project_id.to_string()],
                project_review_run_summary_record,
            )?;
            rows.map(|row| row?.into_summary()).collect()
        })
        .await
        .map_err(|error| {
            StoreError::InvalidConfig(format!("active review run query task failed: {error}"))
        })?
    }

    pub async fn load_project_review_run(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
    ) -> Result<Option<ProjectReviewRunDetail>> {
        let mut db = self.db.clone();
        let row = Query::<List<ProjectReviewRunRecord>>::filter(
            ProjectReviewRunRecord::fields().id().eq(run_id.to_string()),
        )
        .first()
        .exec(&mut db)
        .await?;
        row.filter(|row| row.project_id == project_id.to_string())
            .map(ProjectReviewRunRecord::into_detail)
            .transpose()
    }

    pub async fn prune_orphan_project_review_runs_before(
        &self,
        cutoff: DateTime<Utc>,
    ) -> Result<usize> {
        self.prune_orphan_project_review_runs_before_batch(cutoff, 500)
            .await
    }

    pub async fn prune_orphan_project_review_runs_before_batch(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> Result<usize> {
        let path = self.path.clone();
        crate::sqlite_busy::retry_sqlite_busy(|| {
            let path = path.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let mut connection = rusqlite::Connection::open(path)?;
                    connection.busy_timeout(std::time::Duration::from_secs(30))?;
                    let transaction = connection.transaction()?;
                    let merged_before = (Utc::now() - chrono::TimeDelta::hours(72)).to_rfc3339();
                    let removed = transaction.execute(
                        "DELETE FROM project_review_runs WHERE id IN (
                    SELECT run.id FROM project_review_runs run
                    WHERE (
                        run.job_id IS NULL
                        OR NOT EXISTS (
                            SELECT 1 FROM project_review_jobs job WHERE job.id = run.job_id
                        )
                    )
                      AND run.finished_at IS NOT NULL
                      AND NOT EXISTS (SELECT 1 FROM retired_agent_sessions s
                                      WHERE s.agent_id=run.reviewer_agent_id)
                      AND (run.finished_at < ?1 OR EXISTS (
                          SELECT 1 FROM project_pull_request_states pr
                          WHERE pr.project_id=run.project_id AND pr.pr=run.pr
                            AND pr.state='merged' AND pr.state_changed_at <= ?3
                      ))
                    ORDER BY run.finished_at ASC, run.id ASC LIMIT ?2
                 )",
                        rusqlite::params![cutoff.to_rfc3339(), usize_to_i64(batch_size), merged_before],
                    )?;
                    // 最后一条执行记录清除之后才移除合并时间，避免失败重试丢失清理依据。
                    let mut query = transaction.prepare(
                        "SELECT p.project_id,p.pr FROM project_pull_request_states p
                         WHERE p.state='merged' AND p.state_changed_at<=?1
                           AND NOT EXISTS (SELECT 1 FROM project_review_jobs j
                                           WHERE j.project_id=p.project_id AND j.pr=p.pr)
                           AND NOT EXISTS (SELECT 1 FROM project_review_runs r
                                           WHERE r.project_id=p.project_id AND r.pr=p.pr)
                         LIMIT ?2")?;
                    let expired = query.query_map(rusqlite::params![merged_before,usize_to_i64(batch_size)],
                        |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    drop(query);
                    if !expired.is_empty() {
                        crate::events::preserve_sequence(&transaction)?;
                        transaction.execute(
                            "DELETE FROM product_events WHERE agent_id IS NULL AND
                             json_extract(event_json,'$.type')='project_review_queued' AND
                             (json_extract(event_json,'$.project_id'),json_extract(event_json,'$.pr'))
                             IN (SELECT json_extract(value,'$[0]'),json_extract(value,'$[1]') FROM json_each(?1))",
                            [serde_json::to_string(&expired)?])?;
                    }
                    for (project,pr) in expired {
                        for table in ["project_review_ci_watches","project_pull_request_states"] {
                            transaction.execute(&format!("DELETE FROM {table} WHERE project_id=?1 AND pr=?2"),
                                rusqlite::params![project,pr])?;
                        }
                    }
                    transaction.commit()?;
                    Ok(removed)
                })
                .await
                .map_err(|error| {
                    StoreError::InvalidConfig(format!(
                        "orphan review run retention task failed: {error}"
                    ))
                })?
            }
        })
        .await
    }
}
