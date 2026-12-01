use std::future::Future;
use std::sync::Arc;

use mai_protocol::{AgentId, AgentRole, AgentSummary, UpdateAgentRequest, now};

use crate::state::AgentRecord;
use crate::{Result, RuntimeError};

/// Provides the narrow runtime capabilities needed to update agent model config.
pub(crate) trait AgentUpdateOps: Send + Sync {
    fn agent(&self, agent_id: AgentId) -> impl Future<Output = Result<Arc<AgentRecord>>> + Send;

    fn resolve_account(
        &self,
        role: AgentRole,
        account_id: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> impl Future<Output = Result<pl_model::config::ResolvedModelRoute>> + Send;

    fn persist_agent(&self, agent: Arc<AgentRecord>) -> impl Future<Output = Result<()>> + Send;

    fn publish_agent_updated(&self, agent: AgentSummary) -> impl Future<Output = ()> + Send;
}

pub(crate) async fn update_agent(
    ops: &impl AgentUpdateOps,
    agent_id: AgentId,
    request: UpdateAgentRequest,
) -> Result<AgentSummary> {
    let agent = ops.agent(agent_id).await?;
    let current = {
        let summary = agent.summary.read().await;
        if !summary.can_reconfigure() {
            return Err(RuntimeError::AgentBusy(agent_id));
        }
        summary.clone()
    };
    let account_id = request
        .provider_id
        .as_deref()
        .or(Some(&current.provider_id));
    let model = request.model.as_deref().or(Some(&current.model));
    let effort = request.reasoning_effort.as_deref().or_else(|| {
        if request.provider_id.is_none() && request.model.is_none() {
            current.reasoning_effort.as_deref()
        } else {
            None
        }
    });
    let selection = ops
        .resolve_account(current.role.unwrap_or_default(), account_id, model, effort)
        .await?;
    let updated = {
        let mut summary = agent.summary.write().await;
        if !summary.can_reconfigure() {
            return Err(RuntimeError::AgentBusy(agent_id));
        }
        summary.provider_id = selection.account_id.to_string();
        summary.provider_name = selection.endpoint.name;
        summary.model = selection.model.base.slug;
        summary.reasoning_effort = selection
            .effort
            .as_ref()
            .map(|effort| effort.as_str().to_owned());
        summary.updated_at = now();
        summary.clone()
    };
    ops.persist_agent(Arc::clone(&agent)).await?;
    ops.publish_agent_updated(updated.clone()).await;
    Ok(updated)
}
