//! 根据业务场景与真实工作区装配 SDK 的工具清单。

use std::sync::Arc;

use any_agent::{
    model::{HostedTool, ResolvedModelRoute},
    tool::opaque::Registration,
};
use mai_references::AgentEnvironmentLease;
use tokio_util::sync::CancellationToken;

use crate::config::MaiConfig;
use crate::mcp::ContainerMcpRuntime;
use crate::skills::FrozenSkillCatalog;
use crate::state::AgentRecord;
use crate::tools::git::native_git_tool_runtime;
use crate::turn::{product_tools::MaiProductTools, tool_sets::control_registrations};
use crate::{AgentRuntime, Result};

mod tool_mcp;
mod tool_workspace;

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
    pub(crate) hosted_tools: Vec<HostedTool>,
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
        registrations.extend(git.registrations(workspace.access())?);
    }
    let skill_catalog = skill_catalog(&runtime, &agent, lease.container_id(), &config).await?;
    if let Some(catalog) = &skill_catalog {
        registrations.extend(crate::skills::skill_registrations(catalog)?);
    }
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
    let hosted_tools = search.hosted_tools;
    tracing::debug!(
        agent_id = %agent_id,
        generation = %lease.generation(),
        hosted_tools = hosted_tools.len(),
        registrations = registrations.len(),
        "assembled product thread tools"
    );
    Ok(ThreadToolAssembly {
        hosted_tools,
        registrations,
        projection: ToolProjection {
            skill_catalog,
            active_mcp_servers: mcp.active_servers,
        },
    })
}

/// 冻结本 Thread 唯一的 Skill 目录。
///
/// Skill 目录按 Agent 的 project/review 来源选择，并在项目 skill 读锁内一次性冻结；
/// `config.skills.enabled` 为 false 时不挂载 Skill 工具（这是配置决定，不是缺失能力）。
async fn skill_catalog(
    runtime: &Arc<AgentRuntime>,
    agent: &Arc<AgentRecord>,
    container_id: &str,
    config: &MaiConfig,
) -> Result<Option<Arc<FrozenSkillCatalog>>> {
    if !config.skills.enabled {
        return Ok(None);
    }
    if let Err(error) = runtime.refresh_project_skills_for_agent(agent).await {
        tracing::warn!(error = %error, "failed to refresh project skills before Thread assembly");
    }
    let request = runtime.deps.store.load_skills_config().await?;
    let service = runtime.skill_catalog_for_agent(agent).await?;
    let guard = runtime.project_skill_read_guard(agent).await;
    let catalog = service
        .discover(&request, &config.skills, CancellationToken::new())
        .await?;
    drop(guard);
    let mut projected = service.project(&catalog, &request, &config.skills);
    if let Some(project_id) = agent.summary.read().await.project_id {
        runtime
            .apply_project_skill_source_paths_for_agent(agent, project_id, &mut projected)
            .await;
    }
    runtime
        .sync_agent_skills_to_container(container_id, &projected)
        .await?;
    Ok(Some(catalog))
}
