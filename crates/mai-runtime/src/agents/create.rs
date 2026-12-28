use std::future::Future;
use std::sync::Arc;

use mai_protocol::AgentWorkspaceAssignmentSnapshot;
use mai_protocol::{
    AgentId, AgentRole, AgentSummary, CreateAgentRequest, ProjectId, RuntimeUsageSnapshot, TaskId,
    now,
};
use tokio::sync::RwLock;

use super::normalize_reasoning_effort;
use crate::Result;
use crate::projects::review::context::ProjectReviewContext;
use crate::state::AgentRecord;

/// Context supplied when creating an agent record.
pub(crate) struct CreateAgentRecordContext {
    pub(crate) id: AgentId,
    pub(crate) task_id: Option<TaskId>,
    pub(crate) project_id: Option<ProjectId>,
    pub(crate) role: Option<AgentRole>,
    /// 新建 Review 的完整冻结事实；身份必须由此派生，不能先发布身份再附加上下文。
    pub(crate) review_context: Option<Arc<ProjectReviewContext>>,
    /// 创建时冻结的产品 Profile 身份。
    pub(crate) profile_id: String,
    /// 创建时冻结的工作区分配；根 Agent 使用产品默认工作区。
    pub(crate) workspace: Option<AgentWorkspaceAssignmentSnapshot>,
}

/// 已写入产品状态、等待后续生命周期所有者接管的新 agent。
pub(crate) struct CreatedAgentRecord {
    pub(crate) summary: AgentSummary,
    pub(crate) record: Arc<AgentRecord>,
}

/// Provides the narrow persistence and state capabilities needed to prepare an agent record.
pub(crate) trait AgentCreateOps: Send + Sync {
    fn default_docker_image(&self) -> String;

    fn resolve_provider(
        &self,
        role: AgentRole,
        provider_id: Option<&str>,
        model: Option<&str>,
    ) -> impl Future<Output = Result<pl_model::config::ResolvedModelRoute>> + Send;

    /// 创建新的产品 Agent 行；ID 已存在或仍在退休流程里时必须显式失败。
    ///
    /// 创建与普通更新是两个端口：后续的状态更新走 `save_agent`（只 UPDATE），不会
    /// 通过 UPSERT 复活已经删除的父行。
    fn insert_agent_row(
        &self,
        summary: &AgentSummary,
        system_prompt: Option<&str>,
    ) -> impl Future<Output = Result<()>> + Send;

    fn insert_agent(&self, agent: Arc<AgentRecord>) -> impl Future<Output = ()> + Send;
}

pub(crate) async fn create_agent_record(
    ops: &impl AgentCreateOps,
    request: CreateAgentRequest,
    context: CreateAgentRecordContext,
) -> Result<CreatedAgentRecord> {
    let id = context.id;
    let created_at = now();
    let name = request
        .name
        .unwrap_or_else(|| format!("agent-{}", super::short_id(id)));
    let provider_selection = ops
        .resolve_provider(
            context.role.unwrap_or_default(),
            request.provider_id.as_deref(),
            request.model.as_deref(),
        )
        .await?;
    let reasoning_effort =
        normalize_reasoning_effort(&provider_selection, request.reasoning_effort.as_deref())?;
    let default_docker_image = ops.default_docker_image();
    let docker_image = resolve_docker_image(&default_docker_image, request.docker_image.as_deref());
    let system_prompt = request.system_prompt;
    let summary = AgentSummary {
        id,
        parent_id: request.parent_id,
        task_id: context.task_id,
        project_id: context.project_id,
        role: context.role,
        review_run_id: context
            .review_context
            .as_ref()
            .map(|context| context.run_id),
        profile_id: Some(context.profile_id),
        workspace: context.workspace,
        name,
        resource: mai_protocol::AgentResourceSnapshot::default(),
        runtime: None,
        last_turn: None,
        container_id: None,
        docker_image,
        provider_id: provider_selection.account_id.to_string(),
        provider_name: provider_selection.endpoint.name.clone(),
        model: provider_selection.model.spec.metadata.model_id.clone(),
        reasoning_effort,
        created_at,
        updated_at: created_at,
        usage: RuntimeUsageSnapshot::default(),
    };
    // 创建只走 INSERT：ID 冲突或旧会话仍在退休流程时显式失败，不会覆盖已存在的父行。
    ops.insert_agent_row(&summary, system_prompt.as_deref())
        .await?;
    let agent = Arc::new(AgentRecord {
        summary: RwLock::new(summary.clone()),
        registration_pending: std::sync::atomic::AtomicBool::new(true),
        container: RwLock::new(None),
        mcp: RwLock::new(None),
        active_mcp_servers: RwLock::new(Vec::new()),
        command_processes: Default::default(),
        review_context: RwLock::new(context.review_context),
        skill_catalog: RwLock::new(None),
        system_prompt,
    });

    ops.insert_agent(Arc::clone(&agent)).await;
    Ok(CreatedAgentRecord {
        summary,
        record: agent,
    })
}

fn resolve_docker_image(default_image: &str, requested: Option<&str>) -> String {
    requested
        .map(str::trim)
        .filter(|image| !image.is_empty())
        .unwrap_or(default_image)
        .to_string()
}

#[cfg(test)]
#[path = "create_tests.rs"]
mod tests;
