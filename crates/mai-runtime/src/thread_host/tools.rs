//! 根据业务场景与真实工作区装配 SDK 的工具清单。

use std::sync::Arc;

use any_agent::tool::opaque::Registration;
use mai_protocol::{AgentRole, AgentSummary};
use mai_references::AgentEnvironmentLease;
use pl_model::config::ResolvedModelRoute;
use pl_tool::skill::FrozenSkillCatalog;
use tokio_util::sync::CancellationToken;

use crate::config::MaiConfig;
use crate::mcp::ContainerMcpRuntime;
use crate::projects;
use crate::runtime_skills::review_run_skills_cache_dir;
use crate::state::AgentRecord;
use crate::tools::git::native_git_tool_runtime;
use crate::turn::{product_tools::MaiProductTools, tool_sets::control_registrations};
use crate::{AgentRuntime, Result};

mod tool_mcp;
mod tool_workspace;
pub(crate) use tool_workspace::CommandWorkspaceGeneration;

use tool_workspace::MaiThreadWorkspaceTools;

/// 一次 Thread 工具装配的输入；只含产品已经解析完成的事实。
pub(crate) struct ThreadToolRequest<'a> {
    /// 产品运行时所有者；装配时用于读取容器、MCP、Skill 与产品配置。
    pub(crate) runtime: Arc<AgentRuntime>,
    pub(crate) agent: Arc<AgentRecord>,
    pub(crate) lease: Arc<AgentEnvironmentLease>,
    pub(crate) mcp: Arc<ContainerMcpRuntime>,
    pub(crate) route: &'a ResolvedModelRoute,
}

/// 一个 Thread 独占的完整工具集。
pub(crate) struct ThreadToolAssembly {
    pub(crate) registrations: Vec<Registration>,
    pub(crate) projection: ToolProjection,
}

pub(crate) struct ToolProjection {
    skill_catalog: Option<Arc<FrozenSkillCatalog>>,
    active_mcp_servers: Vec<String>,
}

impl ToolProjection {
    /// 在 SDK 接受同一工具目录后同步产品读取端点。
    pub(crate) async fn publish(self, agent: &AgentRecord) {
        *agent.skill_catalog.write().await = self.skill_catalog;
        *agent.active_mcp_servers.write().await = self.active_mcp_servers;
    }
}

/// 请求装配一个产品 Thread 的工具。
///
/// # Errors
/// 容器、MCP、Skill、Git 或搜索绑定不可用，或任一注册项构造失败时返回产品错误；调用方必须把失败
/// 当作装配失败处理，不能发布一个缺少声明工具的 Thread。
pub(crate) async fn assemble_thread_tools(
    request: ThreadToolRequest<'_>,
) -> Result<ThreadToolAssembly> {
    let ThreadToolRequest {
        runtime,
        agent,
        lease,
        mcp,
        route,
    } = request;
    let summary = agent.summary.read().await.clone();
    let agent_id = summary.id;

    let config = runtime.mai_config.read().await.clone();
    let workspace =
        MaiThreadWorkspaceTools::new(Arc::clone(&runtime), &agent, &summary, Arc::clone(&lease))
            .await?;
    let mut registrations = workspace.command_registrations()?;
    registrations.extend(workspace.workspace_file_registrations()?);
    if let Some(git) =
        native_git_tool_runtime(Arc::clone(&runtime), &agent, Arc::clone(&lease)).await?
    {
        registrations.extend(git.registrations(workspace.access(), &summary)?);
    }
    let skill_catalog = assemble_skills(
        &runtime,
        &summary,
        lease.container_id(),
        &config,
        &mut registrations,
    )
    .await?;
    let mcp = tool_mcp::registrations(&runtime, &mcp).await?;
    registrations.extend(mcp.registrations);
    registrations.extend(
        MaiProductTools::new(runtime, Arc::clone(&agent), agent_id)
            .registrations(&summary)
            .await?,
    );
    registrations.extend(control_registrations(&summary)?);
    let search = crate::runtime_tool_settings::search_binding(&config, route)?;
    registrations.extend(search.registrations);
    tracing::debug!(
        agent_id = %agent_id,
        generation = %lease.generation(),
        registrations = registrations.len(),
        "assembled product thread tools"
    );
    Ok(ThreadToolAssembly {
        registrations,
        projection: ToolProjection {
            skill_catalog,
            active_mcp_servers: mcp.active_servers,
        },
    })
}

/// 冻结本 Thread 唯一的 Skill 目录。
///
/// Review 必须在工具发布前校验，包括全局关闭而没有执行目录的情况。
async fn assemble_skills(
    runtime: &AgentRuntime,
    summary: &AgentSummary,
    container_id: &str,
    config: &MaiConfig,
    registrations: &mut Vec<Registration>,
) -> Result<Option<Arc<FrozenSkillCatalog>>> {
    let review_cache = summary
        .review_run_id
        .map(|run_id| review_run_skills_cache_dir(&runtime.cache_root, run_id));
    if !config.skills.enabled {
        if let Some(cache) = review_cache.as_deref() {
            projects::review::skill_policy::validate_catalog(cache, None)?;
        }
        return Ok(None);
    }

    let snapshot = match (review_cache.as_ref(), summary.project_id) {
        (None, Some(project_id)) => {
            if summary.role != Some(AgentRole::Reviewer)
                && let Err(error) = runtime
                    .refresh_project_skills_from_project_sidecar_if_ready(project_id)
                    .await
            {
                tracing::warn!(%error, "failed to refresh project skills before Thread assembly");
            }
            Some(runtime.snapshot_project_skills(project_id).await?)
        }
        (None, None) | (Some(_), _) => None,
    };
    let roots = review_cache
        .as_deref()
        .or_else(|| snapshot.as_ref().map(tempfile::TempDir::path))
        .map(projects::skills::roots)
        .unwrap_or_default();
    let request = runtime.deps.store.load_skills_config().await?;
    let catalog = runtime
        .deps
        .skills
        .clone_with_extra_roots(roots)
        .discover(&request, &config.skills, CancellationToken::new())
        .await?;
    if let Some(cache) = review_cache.as_deref() {
        projects::review::skill_policy::validate_catalog(cache, Some(catalog.as_ref()))?;
    }
    let mounts = runtime
        .sync_agent_skills_to_container(container_id, &catalog)
        .await?;
    registrations.extend(crate::skills::skill_registrations(
        &catalog, mounts, snapshot,
    )?);
    Ok(Some(catalog))
}
