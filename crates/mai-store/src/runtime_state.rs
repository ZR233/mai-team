use crate::events::{next_product_event_sequence_on_path, recent_product_events_on_path};
use crate::records::*;
use crate::*;

impl MaiStore {
    /// 创建一条新的产品 Agent 行。
    ///
    /// 只负责创建：ID 已存在或该 ID 仍在退休流程里都显式失败；普通更新必须走
    /// [`MaiStore::save_agent`]，那条路径不会复活已删除的父行。
    pub async fn insert_agent(
        &self,
        summary: &AgentSummary,
        system_prompt: Option<&str>,
    ) -> Result<()> {
        crate::sqlite_busy::retry_sqlite_busy(|| async {
            self.insert_agent_once(summary, system_prompt).await
        })
        .await
    }

    async fn insert_agent_once(
        &self,
        summary: &AgentSummary,
        system_prompt: Option<&str>,
    ) -> Result<()> {
        crate::parent_saves::insert_agent_row(self, summary, system_prompt).await
    }

    /// 更新一条已经存在的产品 Agent 行。
    ///
    /// 目标行不存在（例如已经被删除）时显式失败：普通保存既不会复活父行，也不会清掉
    /// `retired_agent_sessions` 的墓碑。
    pub async fn save_agent(
        &self,
        summary: &AgentSummary,
        system_prompt: Option<&str>,
    ) -> Result<()> {
        crate::sqlite_busy::retry_sqlite_busy(|| async {
            self.save_agent_once(summary, system_prompt).await
        })
        .await
    }

    async fn save_agent_once(
        &self,
        summary: &AgentSummary,
        system_prompt: Option<&str>,
    ) -> Result<()> {
        crate::parent_saves::save_agent_row(self, summary, system_prompt).await
    }

    pub async fn delete_agent(&self, agent_id: AgentId) -> Result<()> {
        crate::sqlite_busy::retry_sqlite_busy(|| async { self.delete_agent_once(agent_id).await })
            .await
    }

    async fn delete_agent_once(&self, agent_id: AgentId) -> Result<()> {
        crate::resource_deletion::delete_agent(self, agent_id).await
    }

    /// 查询已到期且没有重新创建产品 Agent 的会话身份；不读取 PL 数据库。
    pub async fn expired_agent_sessions(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> Result<Vec<AgentId>> {
        let path = self.path.clone();
        let merged_before = Utc::now() - chrono::TimeDelta::hours(72);
        crate::parent_saves::sqlite_task(move || {
            let db = crate::parent_saves::connection(&path)?;
            let mut stmt = db.prepare(
                "SELECT agent_id FROM retired_agent_sessions
                 WHERE agent_id NOT IN (
                     SELECT reviewer_agent_id FROM project_review_runs
                     WHERE finished_at IS NULL AND reviewer_agent_id IS NOT NULL
                 ) AND (retired_at < ?1 OR agent_id IN (
                     SELECT run.reviewer_agent_id FROM project_review_runs run
                     LEFT JOIN project_pull_request_states pr
                       ON pr.project_id=run.project_id AND pr.pr=run.pr
                     GROUP BY run.reviewer_agent_id
                     HAVING COUNT(*) = COUNT(*) FILTER (
                         WHERE pr.state='merged' AND pr.state_changed_at <= ?2
                     )
                 ))
                 ORDER BY retired_at,agent_id LIMIT ?3",
            )?;
            let ids = stmt.query_map(
                rusqlite::params![
                    cutoff.to_rfc3339(),
                    merged_before.to_rfc3339(),
                    usize_to_i64(batch_size)
                ],
                |row| row.get::<_, String>(0),
            )?;
            ids.map(|id| parse_agent_id(&id?)).collect()
        })
        .await
    }

    /// 仅在所有关联审查均已交付可读取的产品历史时释放退休 Reviewer 的执行数据。
    pub async fn review_execution_is_archived(&self, id: AgentId) -> Result<bool> {
        let path = self.path.clone();
        crate::parent_saves::sqlite_task(move || {
            let db = crate::parent_saves::connection(&path)?;
            let mut query = db.prepare(
                "SELECT r.history_json, r.finished_at IS NOT NULL AND r.history_status='available'
                     AND j.project_id=r.project_id AND j.active_run_id IS NULL
                     AND j.status IN ('succeeded','skipped','cancelled','failed','superseded')
                 FROM project_review_runs r LEFT JOIN project_review_jobs j ON j.id=r.job_id
                 WHERE r.reviewer_agent_id=?1
                   AND EXISTS(SELECT 1 FROM retired_agent_sessions WHERE agent_id=?1)
                   AND NOT EXISTS(SELECT 1 FROM agents WHERE id=?1)
                   AND NOT EXISTS(SELECT 1 FROM project_review_jobs WHERE reviewer_agent_id=?1
                     AND (active_run_id IS NOT NULL OR status NOT IN ('succeeded','skipped','cancelled','failed','superseded')))"
            )?;
            let mut rows = query.query([id.to_string()])?;
            let mut found = false;
            while let Some(row) = rows.next()? {
                if row.get::<_,Option<bool>>(1)? != Some(true) {
                    return Ok(false);
                }
                let Some(history) = row.get::<_,Option<String>>(0)? else { return Ok(false) };
                if serde_json::from_str::<mai_protocol::ThreadTurnHistory>(&history).is_err() {
                    return Ok(false);
                }
                found = true;
            }
            Ok(found)
        }).await
    }

    /// PL 已完成删除后才移除产品清理收据，失败时下轮继续重试。
    pub async fn complete_agent_session_retirement(&self, agent_id: AgentId) -> Result<()> {
        let path = self.path.clone();
        crate::parent_saves::sqlite_task(move || {
            let mut db = crate::parent_saves::connection(&path)?;
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let id = agent_id.to_string();
            if tx.execute(
                "DELETE FROM retired_agent_sessions WHERE agent_id=?1",
                [&id],
            )? == 1
            {
                crate::events::preserve_sequence(&tx)?;
                tx.execute("DELETE FROM product_events WHERE agent_id=?1", [&id])?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// 只读产品 Reviewer 身份，不打开 PL Thread。已启动的其他实例可能还未缓存这条记录。
    pub async fn load_project_reviewers(
        &self,
        project_id: ProjectId,
    ) -> Result<Vec<PersistedAgent>> {
        let mut db = self.db.clone();
        let rows = Query::<List<AgentRecordRow>>::filter(
            AgentRecordRow::fields()
                .project_id()
                .eq(Some(project_id.to_string()))
                .and(
                    AgentRecordRow::fields()
                        .role()
                        .eq(Some("reviewer".to_string())),
                ),
        )
        .exec(&mut db)
        .await?;
        rows.into_iter()
            .map(|row| {
                let system_prompt = row.system_prompt.clone();
                Ok(PersistedAgent {
                    summary: row.into_summary()?,
                    system_prompt,
                })
            })
            .collect()
    }

    pub async fn load_runtime_snapshot(
        &self,
        recent_event_limit: usize,
    ) -> Result<RuntimeSnapshot> {
        let mut db = self.db.clone();
        let mut agent_rows = Query::<List<AgentRecordRow>>::all().exec(&mut db).await?;
        agent_rows.sort_by(|left, right| left.created_at.cmp(&right.created_at));

        let mut agents = Vec::with_capacity(agent_rows.len());
        for row in agent_rows {
            let system_prompt = row.system_prompt.clone();
            // mai-store 只加载 mai 产品 Agent/Task/Project；agent 的累计用量由产品
            // 运行时在内存中维护，不再从旧 pl-core Thread runtime 重建。
            let summary = row.into_summary()?;
            agents.push(PersistedAgent {
                summary,
                system_prompt,
            });
        }

        let mut task_rows = Query::<List<TaskRecordRow>>::all().exec(&mut db).await?;
        task_rows.sort_by(|left, right| left.created_at.cmp(&right.created_at));
        let mut tasks = Vec::with_capacity(task_rows.len());
        for row in task_rows {
            let task_id = parse_task_id(&row.id)?;
            let reviews = self.load_task_reviews(task_id).await?;
            let plan_history = self.load_plan_history(task_id).await?;
            tasks.push(row.into_persisted_task(reviews, plan_history)?);
        }
        let projects = self.load_projects().await?;

        let next_sequence = next_product_event_sequence_on_path(&self.path).await?;
        let recent_events = recent_product_events_on_path(&self.path, recent_event_limit).await?;

        Ok(RuntimeSnapshot {
            agents,
            tasks,
            projects,
            recent_events,
            next_sequence,
        })
    }
}
