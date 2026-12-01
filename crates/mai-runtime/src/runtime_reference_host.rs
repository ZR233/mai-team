//! 把引用应用收据接到原生 Thread 保持、授权撤销和工具包安装。

use super::*;
use mai_references::{ReferenceEnvironmentHost, ReferenceError};
use mai_store::PersistedReferenceBinding;
use pl_core::{
    model::ModelFactory,
    thread::{
        ExecutionHoldState, RuntimeBindingReader, RuntimeBundle, RuntimeModel, RuntimeTools,
        ThreadError, ThreadHandle, context_preparation::ContextPreparer,
    },
    tool::opaque::ToolAuthorization,
};

/// 由 PL 与工具目录一起发布，连接与权限都随这一代工具被替换。
#[derive(Debug)]
pub(super) struct ReferenceToolBinding {
    pub(super) authorization: ToolAuthorization,
    /// 输入激活和 `skill_view` 使用随这代工具一起发布的 PL 来源。
    pub(super) skill_catalog: Option<Arc<pl_tool::skill::FrozenSkillCatalog>>,
    pub(super) _execution: turn::command::MaiDockerExecutionBinding,
}

impl ReferenceEnvironmentHost for AgentRuntime {
    fn resident_thread_handle(&self, agent_id: AgentId) -> Option<ThreadHandle> {
        self.resident_thread(agent_id)
            .map(|resident| resident.handle)
    }

    async fn quiesce(
        &self,
        agent_id: AgentId,
        policy: ReferenceApplyPolicy,
    ) -> mai_references::Result<()> {
        let resident = self.resident_thread(agent_id);
        if let Some(resident) = &resident {
            let thread = &resident.handle;
            let admission = self.references.admissions.agent(agent_id);
            match policy {
                ReferenceApplyPolicy::StopAndApply => admission.stop_thread(thread).await?,
                ReferenceApplyPolicy::WhenIdle => {
                    admission.hold_thread(thread).await?;
                }
            }
            let mut updates = thread.subscribe();
            // 当前 Turn 结束前保留其租约，随后撤权并等待独立后台工具退出。
            while updates
                .next()
                .await
                .ok_or_else(|| reference_thread_error(ThreadError::Closed))?
                .execution
                .is_some()
            {}
            let reader = thread.runtime_binding();
            let old = reader.with_binding::<ReferenceToolBinding, _>(|binding| {
                binding.map(|binding| binding.authorization.clone())
            });
            if let Some(old) = old {
                old.revoke();
                reader.authorization_changed();
            } else if thread.snapshot().model_available
                || !thread.snapshot().discovered_tools.is_empty()
            {
                return Err(ReferenceError::new(
                    ReferenceErrorCode::EnvironmentApplyFailed,
                    "驻留 Thread 的工具缺少可撤销的环境授权",
                ));
            }
        }
        if let Ok(lease) = self.references.leases.acquire(agent_id).await {
            lease.revoke();
        }
        let agent = self.agent(agent_id).await.map_err(reference_host_error)?;
        let mcp = agent.mcp.write().await.take();
        if let Some(mcp) = mcp {
            mcp.shutdown().await;
        }
        if let Some(resident) = resident {
            let mut updates = resident.handle.subscribe();
            loop {
                let state = updates
                    .next()
                    .await
                    .ok_or_else(|| reference_thread_error(ThreadError::Closed))?;
                if let Some(failure) = state.tool_cleanup.failures.first() {
                    return Err(reference_thread_error(ThreadError::Tool(
                        failure.error.clone(),
                    )));
                }
                if state.execution_hold == Some(ExecutionHoldState::Quiescent)
                    && state.discovered_tools.is_empty()
                    && state.tool_cleanup.pending == 0
                {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn rebind(
        &self,
        binding: PersistedReferenceBinding,
        container: ContainerHandle,
    ) -> mai_references::Result<()> {
        let agent = self
            .agent(binding.agent_id)
            .await
            .map_err(reference_host_error)?;
        let lease = self
            .references
            .leases
            .acquire_generation(binding.agent_id, binding.generation)
            .await?;
        if lease.container_id() != binding.container_id || container.id != binding.container_id {
            return Err(ReferenceError::new(
                ReferenceErrorCode::EnvironmentSuperseded,
                "候选容器与换代租约不一致",
            ));
        }
        let settings = agents::AgentContainerOps::agent_mcp_runtime_config(self, &agent)
            .await
            .map_err(reference_host_error)?;
        let mcp = agents::AgentContainerOps::start_agent_mcp_runtime(
            self,
            binding.agent_id,
            binding.container_id,
            settings,
        )
        .await
        .map_err(reference_host_error)?;
        if !mcp.required_failures().await.is_empty() {
            mcp.shutdown().await;
            return Err(ReferenceError::new(
                ReferenceErrorCode::EnvironmentApplyFailed,
                "候选环境的必需 MCP 服务未就绪",
            ));
        }
        *agent.container.write().await = Some(container);
        *agent.mcp.write().await = Some(Arc::new(mcp));
        Ok(())
    }

    async fn activate(&self, binding: PersistedReferenceBinding) -> mai_references::Result<()> {
        let agent_id = binding.agent_id;
        let agent = self.agent(agent_id).await.map_err(reference_host_error)?;
        let lease = self
            .references
            .leases
            .acquire_generation(agent_id, binding.generation)
            .await?;
        if lease.container_id() != binding.container_id {
            return Err(ReferenceError::new(
                ReferenceErrorCode::EnvironmentSuperseded,
                "候选环境租约已改变",
            ));
        }
        let mut candidate = None;
        // 无驻留 owner 时由新会话读取已发布租约再装配。禁止在生命周期锁内递归装配祖先。
        if let Some(resident) = self.resident_thread(agent_id) {
            let thread = &resident.handle;
            let admission = self.references.admissions.agent(agent_id);
            let hold = admission.hold_thread(thread).await?;
            let summary = agent.summary.read().await.clone();
            let route = crate::thread_host::resolve_agent_route(
                &self.mai_config.read().await.models,
                &summary,
            );
            if let crate::thread_host::ProductRoute::Available(route) = route {
                let (tools, runtime_binding) = self
                    .reference_thread_tools(
                        Arc::clone(&agent),
                        agent_id.to_string(),
                        Arc::clone(&lease),
                    )
                    .await
                    .map_err(reference_host_error)?;
                let authorization = runtime_binding
                    .get::<ReferenceToolBinding>()
                    .ok_or_else(|| {
                        ReferenceError::new(
                            ReferenceErrorCode::EnvironmentApplyFailed,
                            "候选工具包缺少可撤销的环境授权",
                        )
                    })?
                    .authorization
                    .clone();
                candidate = Some(CandidateAuthorization {
                    authorization: Some(authorization),
                    reader: thread.runtime_binding(),
                });
                let snapshot = thread.snapshot();
                // blocked 恢复可以只打开 Current。发布后补齐该原生 owner 的模型和工具，
                // 仍让 PL 自己保存用户的驱动授权。
                let model = if snapshot.model_available {
                    None
                } else {
                    let runtime = pl_model::runtime::from_route(&route)
                        .map_err(RuntimeError::from)
                        .map_err(reference_host_error)?;
                    let model =
                        pl_model::runtime::ThreadModel::new(runtime, route.reasoning_config())
                            .with_hosted_tools(tools.hosted_tools);
                    Some(RuntimeModel::new(
                        format!("mai:{agent_id}"),
                        ModelFactory::new(model),
                        Some(ContextPreparer::new(
                            super::runtime_reference_context::ReferenceContextPreparer::new(
                                agent_id,
                                Arc::clone(&self.references),
                            ),
                        )),
                    ))
                };
                let revision = binding.applied_revision;
                let shutdown = self.references.shutdown_token();
                let candidate_lease = Arc::clone(&lease);
                let bundle = RuntimeBundle {
                    base: thread.runtime_bundle_base(&snapshot),
                    desired: format!("mai:references:{}:{revision}", binding.generation).into(),
                    model,
                    require_idle: true,
                    wait_for_model_before_input: false,
                    model_context_revision: None,
                    tools: Some(RuntimeTools {
                        registrations: tools.registrations,
                        binding: runtime_binding,
                        facts: vec![super::runtime_reference_context::reference_runtime_fact(
                            &binding.snapshot,
                        )],
                    }),
                    application: None,
                    is_current: Arc::new(move || {
                        !shutdown.is_cancelled()
                            && !admission.is_retired()
                            && admission.pending_revision() == Some(revision)
                            && !candidate_lease.is_revoked()
                    }),
                };
                thread
                    .install_runtime_bundle_held(&hold, bundle)
                    .await
                    .map_err(reference_thread_error)?
                    .installed()
                    .await
                    .map_err(|error| {
                        reference_thread_error(ThreadError::RuntimeInstallation(error))
                    })?;
            } else if thread.snapshot().model_available {
                return Err(ReferenceError::new(
                    ReferenceErrorCode::EnvironmentApplyFailed,
                    "旧 Thread 仍有模型会话，候选环境的模型路由已不可用",
                ));
            }
        }
        {
            let mut summary = agent.summary.write().await;
            summary.container_id = Some(binding.container_id);
            summary.updated_at = now();
            summary.resource.state = AgentResourceState::Ready;
            summary.resource.error = None;
        }
        self.persist_agent(&agent)
            .await
            .map_err(reference_host_error)?;
        if let Some(candidate) = &mut candidate {
            candidate.authorization = None;
        }
        Ok(())
    }
}

fn reference_host_error(error: RuntimeError) -> ReferenceError {
    match error {
        RuntimeError::Reference(error) => error,
        error => ReferenceError::new(
            ReferenceErrorCode::EnvironmentApplyFailed,
            error.to_string(),
        )
        .with_cause(error),
    }
}

fn reference_thread_error(error: ThreadError) -> ReferenceError {
    reference_host_error(error.into())
}

struct CandidateAuthorization {
    authorization: Option<ToolAuthorization>,
    reader: RuntimeBindingReader,
}

impl Drop for CandidateAuthorization {
    fn drop(&mut self) {
        if let Some(authorization) = &self.authorization {
            authorization.revoke();
            self.reader.authorization_changed();
        }
    }
}
