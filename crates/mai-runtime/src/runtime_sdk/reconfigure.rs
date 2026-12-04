//! 在执行边界发布整套模型、工具与工作区绑定。

use any_agent::{
    model::ResolvedModelRoute,
    thread::{RuntimeBinding, RuntimeBundle, RuntimeModel, RuntimeTools, ThreadLifecycle},
};
use futures::stream::{FuturesUnordered, StreamExt};
use mai_references::AgentEnvironmentLease;

use super::*;
use crate::thread_host::ToolProjection;

impl AgentRuntime {
    pub(crate) async fn refresh_resident_tools(&self) -> Result<()> {
        let ids = self
            .state
            .agents
            .read()
            .await
            .keys()
            .copied()
            .collect::<Vec<_>>();
        let mut refreshes = ids
            .into_iter()
            .filter(|id| self.resident_thread(*id).is_some())
            .map(|id| self.refresh_resident_toolset(id))
            .collect::<FuturesUnordered<_>>();
        let mut outcome = Ok(());
        while let Some(result) = refreshes.next().await {
            if outcome.is_ok() {
                outcome = result;
            }
        }
        outcome
    }

    pub(crate) async fn refresh_resident_toolset(&self, id: AgentId) -> Result<()> {
        let admission = self.references.admissions.agent(id);
        let _lifecycle = admission.lifecycle.lock().await;
        let Some(resident) = self.resident_thread(id) else {
            return Ok(());
        };
        if admission.is_retired() || admission.pending_revision().is_some() {
            // 换代按最新配置装配自己的候选，当前 generation 保持原来的目录。
            return Ok(());
        }
        let _hold = resident.handle.hold_turn_admission().await?;
        let mut snapshots = resident.handle.subscribe();
        loop {
            let snapshot = snapshots
                .next()
                .await
                .ok_or(any_agent::ThreadError::Closed)?;
            if snapshot.lifecycle != ThreadLifecycle::Open {
                return Err(any_agent::ThreadError::Closed.into());
            }
            if snapshot.execution.is_none() {
                break;
            }
        }
        let agent = self.agent(id).await?;
        let summary = agent.summary.read().await.clone();
        let config = self.mai_config.read().await.clone();
        let route = thread_host::resolve_agent_route(&config.models, &summary)?;
        let lease = self.references.leases.acquire(id).await?;
        let candidate = self.prepare_runtime(&agent, &lease, route).await?;
        candidate.install(&resident, &agent, lease).await
    }

    pub(crate) async fn update_resident_model(
        &self,
        id: AgentId,
        request: UpdateAgentRequest,
    ) -> Result<AgentSummary> {
        let agent = self.agent(id).await?;
        let resident = self.ensure_thread(id).await?;
        let lease = self.environment_lease(id).await?;
        let admission = self.references.admissions.agent(id);
        let _lifecycle = admission.lifecycle.lock().await;
        if admission.is_retired() || admission.pending_revision().is_some() {
            return Err(RuntimeError::AgentBusy(id));
        }
        let _hold = resident.handle.hold_turn_admission().await?;
        let state = resident.handle.snapshot();
        let previous = agent.summary.read().await.clone();
        if previous.resource.state != AgentResourceState::Ready
            || state.lifecycle != ThreadLifecycle::Open
            || state.execution.is_some()
        {
            return Err(RuntimeError::AgentBusy(id));
        }
        lease.ensure_active()?;
        let selection = self
            .resolve_role_provider_selection(
                previous.role.unwrap_or_default(),
                request
                    .provider_id
                    .as_deref()
                    .or(Some(&previous.provider_id)),
                request.model.as_deref().or(Some(&previous.model)),
            )
            .await?;
        let mut updated = previous.clone();
        updated.provider_id = selection.account_id.to_string();
        updated.provider_name = selection.endpoint.name.clone();
        updated.model = selection.model.base.slug.clone();
        let same_model =
            updated.provider_id == previous.provider_id && updated.model == previous.model;
        let previous_effort = previous.reasoning_effort.as_deref().filter(|_| same_model);
        updated.reasoning_effort = agents::normalize_reasoning_effort(
            &selection,
            request.reasoning_effort.as_deref().or(previous_effort),
        )?;
        updated.updated_at = now();
        let config = self.mai_config.read().await.clone();
        let route = thread_host::resolve_agent_route(&config.models, &updated)?;
        let candidate = self.prepare_runtime(&agent, &lease, route).await?;
        self.deps
            .store
            .save_agent(&updated, agent.system_prompt.as_deref())
            .await?;
        if let Err(error) = candidate.install(&resident, &agent, lease).await {
            if let Err(rollback) = self
                .deps
                .store
                .save_agent(&previous, agent.system_prompt.as_deref())
                .await
            {
                // 持久态已接受新选择。关闭旧模型的运行实例，由下次恢复重新装配。
                *agent.summary.write().await = updated;
                self.close_thread(id).await?;
                return Err(rollback.into());
            }
            return Err(error);
        }
        *agent.summary.write().await = updated.clone();
        if agent.is_registered() {
            self.events
                .publish(MaiProductEventKind::AgentUpdated {
                    agent: updated.clone(),
                })
                .await;
        }
        Ok(updated)
    }

    async fn prepare_runtime(
        &self,
        agent: &Arc<AgentRecord>,
        lease: &Arc<AgentEnvironmentLease>,
        route: ResolvedModelRoute,
    ) -> Result<PreparedRuntime> {
        let runtime = self
            .self_ref
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| RuntimeError::InvalidInput("Agent 运行时所有者已释放".into()))?;
        let mcp = agent
            .mcp
            .read()
            .await
            .clone()
            .ok_or_else(|| RuntimeError::InvalidInput("Agent 工作区的 MCP 尚未装配".into()))?;
        let tools = thread_host::assemble_thread_tools(ThreadToolRequest {
            runtime,
            agent: Arc::clone(agent),
            lease: Arc::clone(lease),
            mcp,
            route: &route,
        })
        .await?;
        let compaction = compaction(&route);
        let model = ModelTarget::from_route(route).runtime_model(tools.hosted_tools, compaction)?;
        Ok(PreparedRuntime {
            model,
            registrations: tools.registrations,
            projection: tools.projection,
        })
    }
}

struct PreparedRuntime {
    model: RuntimeModel,
    registrations: Vec<any_agent::binding::Registration>,
    projection: ToolProjection,
}

impl PreparedRuntime {
    async fn install(
        self,
        resident: &ResidentAgent,
        agent: &AgentRecord,
        lease: Arc<AgentEnvironmentLease>,
    ) -> Result<()> {
        let host = &resident.handle;
        let snapshot = host.snapshot();
        let binding = RuntimeBinding::new(Arc::clone(&lease));
        host.apply_runtime_update(RuntimeBundle {
            base: host.runtime_bundle_base(&snapshot),
            desired: Arc::from(Uuid::new_v4().to_string()),
            model: Some(self.model),
            require_idle: false,
            wait_for_model_before_input: true,
            model_context_revision: None,
            tools: Some(RuntimeTools {
                registrations: self.registrations,
                binding,
                facts: Vec::new(),
            }),
            application: None,
            is_current: Arc::new(move || lease.ensure_active().is_ok()),
        })
        .await?
        .installed()
        .await
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
        self.projection.publish(agent).await;
        Ok(())
    }
}
