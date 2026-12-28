//! Mai 产品资源与 SDK Agent 的启动接线。

use std::num::NonZeroU64;

use any_agent::{
    Agent, AgentBuildError, CompactionOptions, ModelStepLimit, ModelTarget,
    context::ResourceAccess, thread::input::InputDriverOptions,
};
use pl_model::config::ResolvedModelRoute;

use super::*;
use crate::agent_registry::{AgentLaunchFailure, ResidentAgent};
use crate::thread_host::{ThreadToolAssembly, ThreadToolRequest};

mod reconfigure;

impl AgentRuntime {
    /// 按业务身份惰性装配。任务工作区交接由 Mai 的任务阶段负责。
    pub(crate) async fn ensure_thread(&self, id: AgentId) -> Result<ResidentAgent> {
        if let Some(resident) = self.resident_thread(id) {
            return Ok(resident);
        }
        let product = self.agent(id).await?;
        if !product.is_registered() {
            return Err(RuntimeError::ThreadNotFound(id.to_string()));
        }
        let runtime = self
            .self_ref
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| RuntimeError::InvalidInput("Agent 运行时所有者已释放".into()))?;
        runtime.assemble_agent(id).await
    }

    pub(crate) async fn register_prepared_thread(
        self: &Arc<Self>,
        resource: &mut runtime_agent_creation::PreparedAgentResource,
    ) -> Result<ResidentAgent> {
        resource.include_canonical_runtime();
        self.assemble_agent(resource.id()).await
    }

    pub(crate) fn resident_thread(&self, id: AgentId) -> Option<ResidentAgent> {
        self.agent_registry.lookup(id)
    }

    pub(crate) async fn close_thread(&self, id: AgentId) -> Result<()> {
        let admission = self.references.admissions.agent(id);
        let host = admission.sdk_host();
        self.agent_registry.close(id).await?;
        if let Some(host) = host {
            admission.detach_sdk(&host).await;
        }
        self.session_history.close_idle(id).await?;
        Ok(())
    }

    async fn assemble_agent(self: &Arc<Self>, id: AgentId) -> Result<ResidentAgent> {
        let runtime = Arc::clone(self);
        self.agent_registry
            .get_or_start(id, async move { runtime.launch_sdk_agent(id).await })
            .await
    }

    async fn launch_sdk_agent(
        self: &Arc<Self>,
        id: AgentId,
    ) -> std::result::Result<ResidentAgent, AgentLaunchFailure> {
        let product = self.agent(id).await?;
        let summary = product.summary.read().await.clone();
        let storage = self
            .session_history
            .open(id)
            .await
            .map_err(RuntimeError::from)?;
        let saved = storage.load_state().await.map_err(RuntimeError::from)?;
        // 恢复依据必须在把快照交给 SDK 之前取：激活会刷新 Current 里的恢复点身份。
        let recovery = saved
            .as_ref()
            .and_then(mai_sessions::SavedRecovery::from_state);
        let restoring = saved.is_some();
        let config = self.mai_config.read().await.clone();
        let route = match thread_host::resolve_agent_route(&config.models, &summary) {
            Ok(route) => Some(route),
            Err(error) if !restoring => return Err(error.into()),
            Err(error) => {
                tracing::warn!(%id, %error, "会话以暂停状态恢复，等待可用模型");
                None
            }
        };
        let input_driver = InputDriverOptions {
            max_model_steps: ModelStepLimit::Unlimited,
        };
        let model_ready = route.is_some();
        // 容器的首次准备可以调用产品生命周期入口。工具装配和注册发生在准备完成以后。
        if model_ready {
            self.environment_lease(id).await?;
        }
        let admission = self.references.admissions.agent(id);
        let _lifecycle = admission.lifecycle.lock().await;
        let (agent, projection, clear_reference_fact, initial_registrations) =
            if let Some(route) = route {
                let lease = self
                    .references
                    .leases
                    .acquire(id)
                    .await
                    .map_err(RuntimeError::from)?;
                let mcp = product.mcp.read().await.clone().ok_or_else(|| {
                    RuntimeError::InvalidInput(format!("Agent {id} 的工作区 MCP 尚未装配"))
                })?;
                let ThreadToolAssembly {
                    registrations,
                    projection,
                } = thread_host::assemble_thread_tools(ThreadToolRequest {
                    runtime: Arc::clone(self),
                    agent: Arc::clone(&product),
                    lease: Arc::clone(&lease),
                    mcp,
                    route: &route,
                })
                .await?;
                let mut builder =
                    Agent::builder(ModelTarget::from_route(route.clone())).id(id.to_string());
                if let Some(policy) = compaction(&route) {
                    builder = builder.compaction(policy);
                }
                // Builder 先建立不可见的 owner（会自带两个 Native 控制）；发布前用完整产品目录
                // 原子替换。引导控制没有任何物理命令或文件能力，也不会收到产品输入。
                builder = builder.register_tool(
                    pl_tool::lua::LuaTool::new()
                        .registration()
                        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?,
                );
                let manifest = mai_references::render_model_manifest(&lease.shared_references());
                let clear_reference_fact = restoring && manifest.is_none();
                if let Some(manifest) = manifest {
                    builder = builder.runtime_fact(
                        crate::runtime_reference_context::REFERENCE_FACT_SOURCE,
                        manifest,
                    );
                }
                let agent = match saved {
                    Some(state) => builder.restore(state).await,
                    None => {
                        thread_host::with_initial_instructions(
                            builder,
                            &summary,
                            product.system_prompt.as_deref(),
                            &config.instructions,
                        )
                        .build()
                        .await
                    }
                }
                .map_err(|error| failed_sdk_build(error, input_driver))?;
                (
                    agent,
                    Some(projection),
                    clear_reference_fact,
                    Some(registrations),
                )
            } else {
                let state = saved.ok_or_else(|| RuntimeError::ThreadNotFound(id.to_string()))?;
                let agent = Agent::restore_without_model(state)
                    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
                (agent, None, false, None)
            };
        let resident = ResidentAgent {
            handle: agent.host().clone(),
            input_driver,
            storage: Some(Arc::new(storage)),
        };
        let setup = async {
            if let Some(registrations) = initial_registrations {
                resident.handle.register_tools(registrations).await?;
            }
            resident
                .handle
                .set_resources(ResourceAccess::new(
                    thread_resources::MaiResourceStore::new(
                        thread_resources::thread_resources_root(&self.artifact_files_root),
                    ),
                ))
                .await
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
            resident
                .storage
                .as_ref()
                .expect("新 Agent 的会话租约")
                .attach(&resident.handle)
                .await?;
            if clear_reference_fact {
                resident
                    .handle
                    .queue_runtime_facts(vec![
                        crate::runtime_reference_context::reference_runtime_fact(None),
                    ])
                    .await?;
            }
            admission.attach_sdk(&resident.handle).await?;
            if let Some(projection) = projection {
                projection.publish(&product).await;
            }
            Ok::<(), RuntimeError>(())
        }
        .await;
        if let Err(error) = setup {
            let cleanup = match resident.close().await {
                Ok(()) => {
                    admission.detach_sdk(&resident.handle).await;
                    None
                }
                Err(cleanup_error) => {
                    tracing::error!(%id, error = %cleanup_error, "装配失败后的 Agent 等待关闭重试");
                    Some(resident)
                }
            };
            return Err(AgentLaunchFailure {
                error,
                cleanup: cleanup.map(Box::new),
            });
        }
        // 写端已接回、工具已注册、owner 已发布，此时才按恢复点决定是否继续执行。
        self.continue_saved_session(id, &resident, recovery).await;
        Ok(resident)
    }
}

pub(crate) fn compaction(route: &ResolvedModelRoute) -> Option<CompactionOptions> {
    route
        .context
        .auto_compact_limit
        .and_then(NonZeroU64::new)
        .map(|threshold| {
            CompactionOptions::new(
                threshold,
                "保留当前目标、已核验的工作区事实、工具回执及待解决事项。",
            )
        })
}

fn failed_sdk_build(
    error: AgentBuildError,
    input_driver: InputDriverOptions,
) -> AgentLaunchFailure {
    let description = error.to_string();
    let cleanup = match error {
        AgentBuildError::Cleanup { agent, .. } => Some(ResidentAgent {
            handle: agent.host().clone(),
            input_driver,
            storage: None,
        }),
        _ => None,
    };
    AgentLaunchFailure {
        error: RuntimeError::InvalidInput(description),
        cleanup: cleanup.map(Box::new),
    }
}
