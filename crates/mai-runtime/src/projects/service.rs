use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use crate::github::{VerifiedGithubRepository, github_clone_url};
use crate::state::{AgentRecord, ProjectRecord, RuntimeState};
use crate::{Result, RuntimeError};
use mai_protocol::{
    AgentId, AgentModelPreference, AgentRole, AgentSummary, CreateProjectRequest,
    GitAccountSummary, GithubInstallationsResponse, MaiProductEventKind, ProjectCloneStatus,
    ProjectDetail, ProjectId, ProjectReviewStatus, ProjectStatus, ProjectSummary,
    SendMessageRequest, TurnId, UpdateProjectRequest, now,
};
use uuid::Uuid;

/// Supplies side effects required by project update/delete lifecycle operations.
pub(crate) trait ProjectLifecycleOps: Send + Sync {
    fn save_project(&self, project: &ProjectSummary) -> impl Future<Output = Result<()>> + Send;
    fn patch_project_settings(
        &self,
        project: ProjectSummary,
        request: UpdateProjectRequest,
    ) -> impl Future<Output = Result<mai_store::ProjectSettingsPatch>> + Send;
    fn revoke_project_review_jobs(
        &self,
        project_id: ProjectId,
    ) -> impl Future<Output = Result<()>> + Send;
    fn delete_project_from_store(
        &self,
        project_id: ProjectId,
    ) -> impl Future<Output = Result<()>> + Send;
    fn publish_project_event(&self, event: MaiProductEventKind) -> impl Future<Output = ()> + Send;
    fn start_project_review_loop_if_ready(
        &self,
        project_id: ProjectId,
    ) -> impl Future<Output = Result<()>> + Send;
    fn stop_project_review_loop(&self, project_id: ProjectId) -> impl Future<Output = ()> + Send;
    fn delete_agent(&self, agent_id: AgentId) -> impl Future<Output = Result<()>> + Send;
    fn cancel_project_agent(&self, agent_id: AgentId) -> impl Future<Output = Result<()>> + Send;
    fn delete_project_sidecar(
        &self,
        project_id: ProjectId,
    ) -> impl Future<Output = Result<()>> + Send;
    fn delete_project_workspace(
        &self,
        project_id: ProjectId,
    ) -> impl Future<Output = Result<()>> + Send;
    fn remove_project_from_memory(&self, project_id: ProjectId) -> impl Future<Output = ()> + Send;
    fn remove_project_skill_lock(&self, project_id: ProjectId) -> impl Future<Output = ()> + Send;
    fn project_skill_cache_dir(&self, project_id: ProjectId) -> PathBuf;
    fn send_project_agent_message(
        &self,
        agent_id: AgentId,
        request: SendMessageRequest,
    ) -> impl Future<Output = Result<TurnId>> + Send;
}

pub(crate) struct ProjectMaintainerAgentRequest {
    pub(crate) project_id: ProjectId,
    pub(crate) name: String,
    pub(crate) model: AgentModelPreference,
    pub(crate) docker_image: Option<String>,
    pub(crate) system_prompt: String,
}

/// Supplies GitHub, agent, persistence, and async workspace setup side effects
/// required to create a project.
pub(crate) trait ProjectCreateOps: Send + Sync {
    fn list_github_installations(
        &self,
    ) -> impl Future<Output = Result<GithubInstallationsResponse>> + Send;
    fn upsert_github_app_relay_account(
        &self,
        installation_id: u64,
        account_login: &str,
    ) -> impl Future<Output = Result<String>> + Send;
    fn verified_repository(
        &self,
        account_id: &str,
        repository_full_name: &str,
    ) -> impl Future<Output = Result<VerifiedGithubRepository>> + Send;
    fn git_account_summary(
        &self,
        account_id: &str,
    ) -> impl Future<Output = Result<GitAccountSummary>> + Send;
    fn planner_model(&self) -> impl Future<Output = Result<AgentModelPreference>> + Send;
    fn create_project_maintainer_record(
        &self,
        request: ProjectMaintainerAgentRequest,
    ) -> impl Future<Output = Result<AgentSummary>> + Send;
    /// 创建新的项目行；ID 已存在时必须显式失败。
    ///
    /// 创建与更新是两个端口：`create_project` 走这里，后续的状态更新走 `save_project`
    /// （只 UPDATE），旧的 `save_project` 不会复活已经删除的项目行。
    fn insert_project_row(
        &self,
        project: &ProjectSummary,
    ) -> impl Future<Output = Result<()>> + Send;
    fn save_initial_references(
        &self,
        project_id: ProjectId,
        bindings: Vec<mai_protocol::ProjectReferenceBinding>,
    ) -> impl Future<Output = Result<()>> + Send;
    fn insert_project(&self, project: ProjectSummary) -> impl Future<Output = ()> + Send;
    fn publish_project_event(&self, event: MaiProductEventKind) -> impl Future<Output = ()> + Send;
    fn start_project_workspace(
        &self,
        project_id: ProjectId,
        maintainer_agent_id: AgentId,
    ) -> impl Future<Output = ()> + Send;
}

pub(crate) async fn project(
    state: &RuntimeState,
    project_id: ProjectId,
) -> Result<Arc<ProjectRecord>> {
    state
        .projects
        .read()
        .await
        .get(&project_id)
        .cloned()
        .ok_or(RuntimeError::ProjectNotFound(project_id))
}

pub(crate) async fn list_projects(state: &RuntimeState) -> Vec<ProjectSummary> {
    let project_records = {
        let projects = state.projects.read().await;
        projects.values().cloned().collect::<Vec<_>>()
    };
    let mut summaries = Vec::with_capacity(project_records.len());
    for project in project_records {
        summaries.push(project.summary.read().await.clone());
    }
    summaries.sort_by_key(|summary| summary.created_at);
    summaries
}

pub(crate) async fn get_project(
    state: &RuntimeState,
    project_id: ProjectId,
) -> Result<ProjectDetail> {
    let project = project(state, project_id).await?;
    let summary = project.summary.read().await.clone();
    let agents = {
        let agents = state.agents.read().await;
        project_agent_summaries(
            agents.values().filter(|agent| agent.is_registered()),
            project_id,
        )
        .await
    };
    let status = if summary.status == ProjectStatus::Ready {
        "ready"
    } else {
        "pending"
    };
    Ok(ProjectDetail {
        summary,
        agents,
        auth_status: status.to_string(),
        mcp_status: status.to_string(),
    })
}

pub(crate) async fn create_project(
    ops: &impl ProjectCreateOps,
    request: CreateProjectRequest,
) -> Result<ProjectSummary> {
    let relay_installation_id = request.installation_id;
    let account_id = match normalize_optional_text(request.git_account_id.clone()) {
        Some(account_id) => account_id,
        None if relay_installation_id > 0 => {
            let installations = ops.list_github_installations().await?;
            let installation = installations
                .installations
                .into_iter()
                .find(|installation| installation.id == relay_installation_id)
                .ok_or_else(|| {
                    RuntimeError::InvalidInput("GitHub App installation not found".to_string())
                })?;
            ops.upsert_github_app_relay_account(relay_installation_id, &installation.account_login)
                .await?
        }
        None => {
            return Err(RuntimeError::InvalidInput(
                "git_account_id or installation_id is required".to_string(),
            ));
        }
    };
    let repository_ref = request
        .repository_full_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let owner = request.owner.trim();
            let repo = request.repo.trim();
            (!owner.is_empty() && !repo.is_empty()).then(|| format!("{owner}/{repo}"))
        })
        .ok_or_else(|| {
            RuntimeError::InvalidInput("repository_full_name is required".to_string())
        })?;
    let repository = ops
        .verified_repository(&account_id, &repository_ref)
        .await?;
    let owner = repository.owner.clone();
    let repo = repository.name.clone();
    let repository_id = repository.id;
    let branch = normalize_optional_path_segment(request.branch.as_deref(), "branch")?
        .unwrap_or_else(|| repository.default_branch.clone());
    let name =
        normalize_optional_text(Some(request.name)).unwrap_or_else(|| format!("{owner}/{repo}"));
    let account = ops.git_account_summary(&account_id).await?;
    let installation_id = account.installation_id.unwrap_or(relay_installation_id);
    let installation_account = account
        .installation_account
        .clone()
        .or(account.login)
        .unwrap_or(account.label);
    let project_id = Uuid::new_v4();
    let planner_model = ops.planner_model().await?;
    let clone_url = github_clone_url(&owner, &repo);
    let system_prompt = project_maintainer_system_prompt(&owner, &repo, &clone_url, &branch);
    let maintainer = ops
        .create_project_maintainer_record(ProjectMaintainerAgentRequest {
            project_id,
            name: format!("{name} Maintainer"),
            model: planner_model,
            docker_image: request.docker_image.clone(),
            system_prompt,
        })
        .await?;
    let created_at = now();
    let project = ProjectSummary {
        id: project_id,
        name,
        status: ProjectStatus::Creating,
        owner,
        repo,
        repository_full_name: repository.full_name,
        git_account_id: Some(account_id),
        repository_id,
        installation_id,
        installation_account,
        branch,
        docker_image: maintainer.docker_image.clone(),
        clone_status: ProjectCloneStatus::Pending,
        maintainer_agent_id: maintainer.id,
        created_at,
        updated_at: created_at,
        last_error: None,
        auto_review_enabled: request.auto_review_enabled,
        reviewer_extra_prompt: normalize_optional_text(request.reviewer_extra_prompt),
        review_status: if request.auto_review_enabled {
            ProjectReviewStatus::Idle
        } else {
            ProjectReviewStatus::Disabled
        },
        current_reviewer_agent_ids: Vec::new(),
        max_concurrent_reviews: request.max_concurrent_reviews,
        last_review_started_at: None,
        last_review_finished_at: None,
        next_review_at: None,
        last_review_outcome: None,
        review_last_error: None,
    };
    // 首次持久化走创建端口：ID 冲突时显式失败，不做 UPSERT。
    ops.insert_project_row(&project).await?;
    ops.save_initial_references(project_id, request.reference_bindings)
        .await?;
    ops.insert_project(project.clone()).await;
    ops.publish_project_event(MaiProductEventKind::ProjectCreated {
        project: project.clone(),
    })
    .await;
    ops.start_project_workspace(project_id, maintainer.id).await;
    Ok(project)
}

pub(crate) async fn find_project_for_github_event(
    state: &RuntimeState,
    installation_id: Option<u64>,
    repository_id: Option<u64>,
    repository_full_name: Option<&str>,
) -> Option<ProjectId> {
    let repository_full_name = repository_full_name.map(str::to_ascii_lowercase);
    let projects = state.projects.read().await;
    for (project_id, project) in projects.iter() {
        let summary = project.summary.read().await;
        let installation_matches = installation_id
            .filter(|id| *id != 0)
            .is_none_or(|id| summary.installation_id == 0 || summary.installation_id == id);
        let repository_id_matches = repository_id
            .filter(|id| *id != 0)
            .is_none_or(|id| summary.repository_id == 0 || summary.repository_id == id);
        let full_name_matches = repository_full_name.as_ref().is_none_or(|full_name| {
            summary.repository_full_name.eq_ignore_ascii_case(full_name)
                || format!("{}/{}", summary.owner, summary.repo).eq_ignore_ascii_case(full_name)
        });
        if installation_matches && repository_id_matches && full_name_matches {
            return Some(*project_id);
        }
    }
    None
}

pub(crate) async fn project_agents(
    state: &RuntimeState,
    project_id: ProjectId,
) -> Vec<AgentSummary> {
    let agents = state.agents.read().await;
    project_agent_summaries(agents.values(), project_id).await
}

async fn project_agent_summaries<'a>(
    agents: impl Iterator<Item = &'a Arc<AgentRecord>>,
    project_id: ProjectId,
) -> Vec<AgentSummary> {
    let mut summaries = Vec::new();
    for agent in agents {
        let summary = agent.summary.read().await.clone();
        if summary.project_id == Some(project_id) {
            summaries.push(summary);
        }
    }
    summaries.sort_by_key(|summary| summary.created_at);
    summaries
}

pub(crate) async fn project_auto_reviewer_agents(
    state: &RuntimeState,
    project_id: ProjectId,
) -> Vec<AgentSummary> {
    let maintainer_agent_id = match project(state, project_id).await {
        Ok(project) => project.summary.read().await.maintainer_agent_id,
        Err(RuntimeError::ProjectNotFound(_)) => return Vec::new(),
        Err(_) => return Vec::new(),
    };
    project_agents(state, project_id)
        .await
        .into_iter()
        .filter(|summary| {
            summary.role == Some(AgentRole::Reviewer)
                && summary.parent_id == Some(maintainer_agent_id)
        })
        .collect()
}

pub(crate) async fn update_project(
    state: &RuntimeState,
    ops: &impl ProjectLifecycleOps,
    project_id: ProjectId,
    request: UpdateProjectRequest,
) -> Result<ProjectSummary> {
    let project = project(state, project_id).await?;
    let _settings_guard = project.settings_lock.lock().await;
    let (updated, review_disabled) = {
        let mut summary = project.summary.write().await;
        let saved = ops.patch_project_settings(summary.clone(), request).await?;
        *summary = saved.summary.clone();
        ops.publish_project_event(MaiProductEventKind::ProjectUpdated {
            project: saved.summary.clone(),
        })
        .await;
        (saved.summary, saved.review_disabled)
    };
    project.review_notify.notify_one();
    if review_disabled {
        ops.stop_project_review_loop(project_id).await;
        // 停用后仍应在明确只读的路径核对先前已经获准的提交。
        ops.start_project_review_loop_if_ready(project_id).await?;
    } else if updated.auto_review_enabled {
        ops.start_project_review_loop_if_ready(project_id).await?;
    }
    Ok(updated)
}

pub(crate) async fn delete_project(
    state: &RuntimeState,
    ops: &impl ProjectLifecycleOps,
    project_id: ProjectId,
) -> Result<()> {
    let project = project(state, project_id).await?;
    let _settings_guard = project.settings_lock.lock().await;
    {
        let mut summary = project.summary.write().await;
        if summary.status != ProjectStatus::Deleting {
            *summary = ops
                .patch_project_settings(
                    summary.clone(),
                    UpdateProjectRequest {
                        auto_review_enabled: Some(false),
                        ..Default::default()
                    },
                )
                .await?
                .summary;
            let mut next = summary.clone();
            next.status = ProjectStatus::Deleting;
            next.updated_at = now();
            ops.save_project(&next).await?;
            *summary = next;
            ops.publish_project_event(MaiProductEventKind::ProjectUpdated {
                project: summary.clone(),
            })
            .await;
        }
    }
    ops.revoke_project_review_jobs(project_id).await?;
    ops.stop_project_review_loop(project_id).await;
    let root_agents = project_agents(state, project_id)
        .await
        .into_iter()
        .filter(|agent| agent.parent_id.is_none())
        .map(|agent| agent.id)
        .collect::<Vec<_>>();
    // 明确授权的资源删除：只要还有 Agent、sidecar 或工作区没释放干净，就不能继续删除项目记录，
    // 否则仍然存在的容器与卷会失去唯一能找到它们的父记录。失败时项目保持 `Deleting`，调用方
    // 可以用同一个 id 重试；已经删除过的 Agent 视为幂等完成，不算失败。
    let mut failures = Vec::new();
    let mut first_failure = None;
    for agent_id in root_agents {
        match ops.delete_agent(agent_id).await {
            Ok(()) | Err(RuntimeError::AgentNotFound(_)) => {}
            Err(error) => {
                tracing::error!(
                    project_id = %project_id,
                    agent_id = %agent_id,
                    "failed to delete project agent resources during project deletion: {error}"
                );
                failures.push(format!("agent `{agent_id}`: {error}"));
                if first_failure.is_none() {
                    first_failure = Some(RuntimeError::InvalidInput(format!(
                        "project `{project_id}` agent `{agent_id}` resource deletion failed: {error}"
                    )));
                }
            }
        }
    }
    if let Err(error) = ops.delete_project_sidecar(project_id).await {
        tracing::error!(
            project_id = %project_id,
            "failed to delete project sidecar container during project deletion: {error}"
        );
        failures.push(format!("project sidecar: {error}"));
        first_failure.get_or_insert(error);
    }
    if let Err(error) = ops.delete_project_workspace(project_id).await {
        tracing::error!(
            project_id = %project_id,
            "failed to delete project workspace during project deletion: {error}"
        );
        failures.push(format!("project workspace: {error}"));
        first_failure.get_or_insert(error);
    }
    if let Some(error) = first_failure {
        tracing::error!(
            project_id = %project_id,
            failures = %failures.join("; "),
            "project deletion stopped before removing product records"
        );
        return Err(error);
    }
    ops.delete_project_from_store(project_id).await?;
    ops.remove_project_from_memory(project_id).await;
    ops.remove_project_skill_lock(project_id).await;
    ops.publish_project_event(MaiProductEventKind::ProjectDeleted { project_id })
        .await;
    if let Err(error) = std::fs::remove_dir_all(ops.project_skill_cache_dir(project_id)) {
        // 项目记录已经删除；本地技能缓存目录只是尽力清理，失败只记录，不代表项目删除失败。
        tracing::warn!(
            project_id = %project_id,
            "failed to remove project skill cache directory after project deletion: {error}"
        );
    }
    Ok(())
}

pub(crate) async fn cancel_project(
    state: &RuntimeState,
    ops: &impl ProjectLifecycleOps,
    project_id: ProjectId,
) -> Result<()> {
    let project = project(state, project_id).await?;
    let _settings_guard = project.settings_lock.lock().await;
    {
        let mut summary = project.summary.write().await;
        if summary.status != ProjectStatus::Deleting {
            *summary = ops
                .patch_project_settings(
                    summary.clone(),
                    UpdateProjectRequest {
                        auto_review_enabled: Some(false),
                        ..Default::default()
                    },
                )
                .await?
                .summary;
        }
    }
    ops.revoke_project_review_jobs(project_id).await?;
    ops.stop_project_review_loop(project_id).await;
    for agent in project_agents(state, project_id).await {
        let _ = ops.cancel_project_agent(agent.id).await;
    }
    let updated = {
        let mut summary = project.summary.write().await;
        if matches!(summary.status, ProjectStatus::Creating) {
            summary.status = ProjectStatus::Failed;
            summary.last_error = Some("cancelled".to_string());
        }
        summary.updated_at = now();
        summary.clone()
    };
    ops.save_project(&updated).await?;
    ops.publish_project_event(MaiProductEventKind::ProjectUpdated { project: updated })
        .await;
    if let Err(error) = ops.delete_project_sidecar(project_id).await {
        // 项目已经进入 Failed 终态，但 sidecar 容器仍在：如实上报，重试同一取消请求即可继续清理。
        tracing::error!(
            project_id = %project_id,
            "failed to delete project sidecar container after cancelling project: {error}"
        );
        return Err(error);
    }
    Ok(())
}

pub(crate) async fn send_project_message(
    state: &RuntimeState,
    ops: &impl ProjectLifecycleOps,
    project_id: ProjectId,
    request: SendMessageRequest,
) -> Result<TurnId> {
    let project = project(state, project_id).await?;
    let maintainer_agent_id = project.summary.read().await.maintainer_agent_id;
    ops.send_project_agent_message(maintainer_agent_id, request)
        .await
}

fn normalize_optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(crate) fn project_maintainer_system_prompt(
    owner: &str,
    repo: &str,
    clone_url: &str,
    branch: &str,
) -> String {
    format!(
        r#"你是 GitHub 项目 `{owner}/{repo}` 的维护者 Agent（Maintainer）。

仓库克隆地址为 `{clone_url}`。
你拥有隔离工作区，仓库位于 `/workspace/repo`，所有本地检查与编辑均在该路径下进行。
当前选定分支为 `{branch}`。

安全规范：
- 不要查找或持久化任何 GitHub 凭据。
- 不要配置 Git credential helper。
- 不要写入 `~/.config/gh`、`~/.git-credentials`、长效 `GH_TOKEN` 或长效 `GITHUB_TOKEN`。
- 通过 MCP 或 Mai 提供的 GitHub API 工具执行 Issue、分支、提交和 Pull Request 等读写操作。
- 将当前部署视为无 Webhook / 无公网入站环境：需要最新 GitHub 状态时主动刷新或轮询。

工作重点：
- 协助用户审查、规划并维护该仓库。
- 优先采用小步、可测试的改动。
- 汇报完成前运行相关检查并给出验证证据。"#
    )
}

fn normalize_optional_path_segment(value: Option<&str>, field: &str) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.contains(char::is_whitespace)
        || value.starts_with('-')
        || value.starts_with('/')
        || value.contains("..")
        || value.contains('\\')
    {
        return Err(RuntimeError::InvalidInput(format!(
            "{field} must be a safe Git ref name"
        )));
    }
    Ok(Some(value.to_string()))
}
