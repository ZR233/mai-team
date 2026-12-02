//! 共享参考换代的 SDK 和 Docker 资源适配。

mod sdk;

use super::*;
use any_agent::{
    AgentHost, ModelTarget,
    binding::Registration,
    thread::{RuntimeBinding, RuntimeBundleBase, RuntimeModel, RuntimeTools},
};
use mai_references::{
    AgentEnvironmentLease, ReferenceEnvironmentHost, ReferenceEnvironmentUpdate, ReferenceError,
};
use mai_store::PersistedReferenceBinding;

use crate::mcp::{ContainerMcpRuntime, ContainerMcpSettings};
use crate::thread_host::{ThreadToolAssembly, ThreadToolRequest, ToolProjection};
use sdk::{ReferenceRuntimeCandidate, install_reference_runtime, wait_for_reference_idle};

pub(crate) struct PreparedReferenceEnvironment {
    agent: Arc<AgentRecord>,
    lease: Arc<AgentEnvironmentLease>,
    container: ContainerHandle,
    mcp: Arc<ContainerMcpRuntime>,
    owns_mcp: bool,
    update: ReferenceEnvironmentUpdate,
    runtime: Option<PreparedReferenceRuntime>,
    projection: Option<ToolProjection>,
}

struct PreparedReferenceRuntime {
    host: AgentHost,
    base: RuntimeBundleBase,
    model: RuntimeModel,
    registrations: Vec<Registration>,
    projection: ToolProjection,
}

impl ReferenceEnvironmentHost for AgentRuntime {
    type Prepared = PreparedReferenceEnvironment;

    async fn quiesce(
        &self,
        agent_id: AgentId,
        policy: ReferenceApplyPolicy,
    ) -> mai_references::Result<()> {
        let admission = self.references.admissions.agent(agent_id);
        if policy == ReferenceApplyPolicy::StopAndApply {
            admission.stop_held_execution().await?;
        }
        if let Some(host) = admission.sdk_host() {
            wait_for_reference_idle(&host)
                .await
                .map_err(RuntimeError::from)
                .map_err(reference_host_error)?;
        }
        let agent = self.agent(agent_id).await.map_err(reference_host_error)?;
        // 停止旧连接和进程，但产品指针留待新包安装成功后统一替换。
        let old_mcp = agent.mcp.read().await.clone();
        if let Some(old_mcp) = old_mcp {
            old_mcp.shutdown().await;
        }
        Ok(())
    }

    async fn prepare(
        &self,
        lease: Arc<AgentEnvironmentLease>,
        container: ContainerHandle,
        update: ReferenceEnvironmentUpdate,
    ) -> mai_references::Result<Self::Prepared> {
        let agent = self
            .agent(lease.agent_id())
            .await
            .map_err(reference_host_error)?;
        let existing_mcp = match update {
            ReferenceEnvironmentUpdate::Metadata => agent.mcp.read().await.clone(),
            ReferenceEnvironmentUpdate::Replacement => None,
        };
        let owns_mcp = existing_mcp.is_none();
        let mcp = match existing_mcp {
            Some(mcp) => mcp,
            None => {
                let settings = agents::AgentContainerOps::agent_mcp_runtime_config(self, &agent)
                    .await
                    .map_err(reference_host_error)?;
                Arc::new(
                    self.start_mcp_for_environment(&lease, settings)
                        .await
                        .map_err(reference_host_error)?,
                )
            }
        };
        let runtime = async {
            if !mcp.required_failures().await.is_empty() {
                return Err(ReferenceError::new(
                    ReferenceErrorCode::EnvironmentApplyFailed,
                    "候选环境的必需 MCP 服务未就绪",
                ));
            }
            let admission = self.references.admissions.agent(lease.agent_id());
            let Some(host) = admission.sdk_host() else {
                return Ok(None);
            };
            let base = host.runtime_bundle_base(&host.snapshot());
            let runtime = self.self_ref.get().and_then(Weak::upgrade).ok_or_else(|| {
                ReferenceError::new(ReferenceErrorCode::EnvironmentApplyFailed, "Runtime 已关闭")
            })?;
            let config = self.mai_config.read().await.clone();
            let summary = agent.summary.read().await.clone();
            let route = thread_host::resolve_agent_route(&config.models, &summary)
                .map_err(reference_host_error)?;
            let ThreadToolAssembly {
                hosted_tools,
                registrations,
                projection,
            } = thread_host::assemble_thread_tools(ThreadToolRequest {
                runtime,
                agent: Arc::clone(&agent),
                lease: Arc::clone(&lease),
                route: &route,
                mcp: Arc::clone(&mcp),
            })
            .await
            .map_err(reference_host_error)?;
            let compaction = crate::runtime_sdk::compaction(&route);
            let model = ModelTarget::from_route(route)
                .runtime_model(hosted_tools, compaction)
                .map_err(RuntimeError::from)
                .map_err(reference_host_error)?;
            Ok(Some(PreparedReferenceRuntime {
                host,
                base,
                model,
                registrations,
                projection,
            }))
        }
        .await;
        let mut prepared = PreparedReferenceEnvironment {
            agent,
            lease,
            container,
            mcp,
            owns_mcp,
            update,
            runtime: None,
            projection: None,
        };
        match runtime {
            Ok(runtime) => {
                prepared.runtime = runtime;
                Ok(prepared)
            }
            Err(error) => {
                self.discard(prepared).await;
                Err(error)
            }
        }
    }

    async fn install(
        &self,
        binding: &PersistedReferenceBinding,
        prepared: &mut Self::Prepared,
    ) -> mai_references::Result<()> {
        let Some(PreparedReferenceRuntime {
            host,
            base,
            model,
            registrations,
            projection,
        }) = prepared.runtime.take()
        else {
            return Ok(());
        };
        let admission = self.references.admissions.agent(binding.agent_id);
        let lease = Arc::clone(&prepared.lease);
        let revision = binding.applied_revision;
        install_reference_runtime(
            &host,
            ReferenceRuntimeCandidate {
                base,
                identity: format!("mai.references:{}:{}", binding.generation, revision).into(),
                tools: RuntimeTools {
                    registrations,
                    binding: RuntimeBinding::new(Arc::clone(&lease)),
                    facts: Vec::new(),
                },
                model: Some(model),
                rendered_manifest: mai_references::render_model_manifest(lease.references()),
                is_current: Arc::new(move || {
                    !admission.is_retired()
                        && admission.pending_revision() == Some(revision)
                        && !lease.is_revoked()
                }),
            },
        )
        .await
        .map_err(|error| {
            ReferenceError::new(
                ReferenceErrorCode::EnvironmentApplyFailed,
                "SDK 未安装候选参考环境",
            )
            .with_cause(error)
        })?;
        prepared.projection = Some(projection);
        Ok(())
    }

    async fn activate(
        &self,
        binding: &PersistedReferenceBinding,
        prepared: &mut Self::Prepared,
    ) -> mai_references::Result<()> {
        *prepared.agent.container.write().await = Some(prepared.container.clone());
        *prepared.agent.mcp.write().await = Some(Arc::clone(&prepared.mcp));
        prepared.owns_mcp = false;
        if let Some(projection) = prepared.projection.take() {
            projection.publish(&prepared.agent).await;
        }
        {
            let mut summary = prepared.agent.summary.write().await;
            summary.container_id = Some(binding.container_id.clone());
            summary.updated_at = now();
            summary.resource = AgentResourceSnapshot {
                state: AgentResourceState::Ready,
                error: None,
            };
        }
        self.persist_agent(&prepared.agent)
            .await
            .map_err(reference_host_error)?;
        Ok(())
    }

    async fn discard(&self, prepared: Self::Prepared) {
        if prepared.owns_mcp {
            prepared.mcp.shutdown().await;
        }
        if prepared.update == ReferenceEnvironmentUpdate::Replacement
            && let Err(error) = prepared.lease.revoke_and_drain().await
        {
            tracing::error!(%error, agent_id = %prepared.lease.agent_id(), "候选参考环境未能完全收敛");
        }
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

impl AgentRuntime {
    /// 使用实际候选租约启动 MCP，无需提前发布容器或租约。
    pub(crate) async fn start_mcp_for_environment(
        &self,
        lease: &AgentEnvironmentLease,
        settings: ContainerMcpSettings,
    ) -> Result<ContainerMcpRuntime> {
        let mounts = mai_references::reference_mounts(lease.references())?;
        ContainerMcpRuntime::start(
            self.deps.docker.clone(),
            mai_docker::AgentMcpSidecarPlan::new(
                lease.agent_id().to_string(),
                lease.generation(),
                lease.container_id(),
                &self.sidecar_image,
                mounts,
            )?,
            settings,
        )
        .await
    }
}
