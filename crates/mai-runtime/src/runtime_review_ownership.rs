use std::sync::{Arc, atomic::AtomicBool};

use mai_protocol::{AgentId, ProjectId, ProjectReviewJobSummary};
use mai_store::PersistedAgent;
use tokio::sync::RwLock;

use crate::{
    AgentRuntime, Result, projects::review::reviewer::reviewer_prompt_matches_job,
    state::AgentRecord,
};

impl AgentRuntime {
    /// 接管其它实例的 Job 时仅恢复该 Reviewer 的产品身份，Thread 仍按现有路径惰性打开。
    pub(super) async fn restore_claimed_review_agent(
        &self,
        job: &ProjectReviewJobSummary,
    ) -> Result<()> {
        if let Some(id) = job.reviewer_agent_id {
            return self
                .restore_project_review_agent_by_id(job.project_id, id)
                .await;
        }
        if job.attempt_count == 0 {
            return Ok(());
        }
        let reviewers = self
            .deps
            .store
            .load_project_reviewers(job.project_id)
            .await?;
        if let Some(agent) = reviewers.into_iter().find(|agent| {
            agent.system_prompt.as_deref().is_some_and(|prompt| {
                reviewer_prompt_matches_job(prompt, job.id, job.pr, &job.head_sha)
            })
        }) {
            self.install_review_agent_record(agent).await;
        }
        Ok(())
    }

    pub(super) async fn restore_project_review_agent_by_id(
        &self,
        project_id: ProjectId,
        id: AgentId,
    ) -> Result<()> {
        if self.state.agents.read().await.contains_key(&id) {
            return Ok(());
        }
        let agents = self.deps.store.load_project_reviewers(project_id).await?;
        if let Some(agent) = agents.into_iter().find(|agent| agent.summary.id == id) {
            self.install_review_agent_record(agent).await;
        }
        Ok(())
    }

    async fn install_review_agent_record(&self, agent: PersistedAgent) {
        let mut agents = self.state.agents.write().await;
        agents.entry(agent.summary.id).or_insert_with(|| {
            Arc::new(AgentRecord {
                summary: RwLock::new(agent.summary),
                registration_pending: AtomicBool::new(false),
                container: RwLock::new(None),
                mcp: RwLock::new(None),
                active_mcp_servers: RwLock::new(Vec::new()),
                command_processes: Default::default(),
                review_context: RwLock::new(None),
                skill_catalog: RwLock::new(None),
                system_prompt: agent.system_prompt,
            })
        });
    }
}
