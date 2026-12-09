use std::future::Future;
use std::sync::Arc;

use mai_protocol::{
    AgentId, AgentModelPreference, AgentResourceState, AgentRole, AgentSummary, CreateAgentRequest,
    ProjectId, ProjectReviewEnvironmentWarning, ProjectSummary,
};

use crate::agents::ContainerSource;
use crate::projects::review::context::ProjectReviewContext;
use crate::projects::review::target::{
    ProjectReviewRequest, ProjectReviewTargetOps, ResolvedProjectReviewTarget,
    resolve_project_review_target,
};
use crate::projects::workspace::ProjectRepositoryRevision;
use crate::{Result, RuntimeError};
use uuid::Uuid;

const REVIEWER_SKILL_MENTION: &str = "reviewer-agent-review-pr";

/// Provides the agent and project operations needed by the project review loop
/// to create and run a short-lived reviewer agent.
pub(crate) trait ProjectReviewerAgentOps: ProjectReviewTargetOps + Send + Sync {
    fn agent_summary(&self, agent_id: AgentId)
    -> impl Future<Output = Result<AgentSummary>> + Send;

    fn agent_system_prompt(
        &self,
        agent_id: AgentId,
    ) -> impl Future<Output = Result<Option<String>>> + Send;

    fn reviewer_model(&self) -> impl Future<Output = Result<AgentModelPreference>> + Send;

    fn project_reviewer_agents(
        &self,
        project_id: ProjectId,
    ) -> impl Future<Output = Vec<AgentSummary>> + Send;

    fn sync_project_repository_for_review(
        &self,
        project_id: ProjectId,
        target: ResolvedProjectReviewTarget,
    ) -> impl Future<Output = Result<ProjectRepositoryRevision>> + Send;

    fn create_project_review_context(
        &self,
        project_id: ProjectId,
        run_id: Uuid,
        target: ResolvedProjectReviewTarget,
        project_revision: ProjectRepositoryRevision,
    ) -> impl Future<Output = Result<Arc<ProjectReviewContext>>> + Send;

    fn create_agent_with_container_source(
        &self,
        request: CreateAgentRequest,
        source: ContainerSource,
        task_id: Option<mai_protocol::TaskId>,
        project_id: Option<ProjectId>,
        role: Option<AgentRole>,
    ) -> impl Future<Output = Result<AgentSummary>> + Send;

    fn attach_project_review_context(
        &self,
        agent_id: AgentId,
        context: Arc<ProjectReviewContext>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// 重启后按持久 Job/快照事实重建冻结上下文；只读存活快照，不创建不清理。
    fn rebuild_project_review_context(
        &self,
        job_id: Uuid,
        reviewer_id: AgentId,
        request: ProjectReviewRequest,
    ) -> impl Future<Output = Result<Arc<ProjectReviewContext>>> + Send;

    fn attached_project_review_context(
        &self,
        agent_id: AgentId,
    ) -> impl Future<Output = Result<Option<Arc<ProjectReviewContext>>>> + Send;

    fn ensure_project_reviewer_thread(
        &self,
        agent_id: AgentId,
    ) -> impl Future<Output = Result<()>> + Send;

    fn ensure_project_reviewer_container(
        &self,
        agent_id: AgentId,
        context: Arc<ProjectReviewContext>,
    ) -> impl Future<Output = Result<()>> + Send;

    fn delete_project_review_context(
        &self,
        project_id: ProjectId,
        context: Arc<ProjectReviewContext>,
    ) -> impl Future<Output = Result<()>> + Send;

    fn delete_agent(&self, agent_id: AgentId) -> impl Future<Output = Result<()>> + Send;

    fn start_agent_turn(
        &self,
        agent_id: AgentId,
        message: String,
        skill_mentions: Vec<String>,
    ) -> impl Future<Output = Result<mai_protocol::InputId>> + Send;

    fn last_turn_response(
        &self,
        agent_id: AgentId,
        identity: &crate::projects::review::identity::ReviewTurnIdentity,
    ) -> impl Future<Output = Result<Option<String>>> + Send;
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedProjectReviewer {
    pub(crate) agent: AgentSummary,
    pub(crate) target: ResolvedProjectReviewTarget,
    pub(crate) project_revision: ProjectRepositoryRevision,
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedProjectReviewerImage {
    pub(crate) docker_image: String,
    pub(crate) environment_warning: Option<ProjectReviewEnvironmentWarning>,
}

#[cfg(test)]
pub(crate) async fn prepare_project_reviewer(
    ops: &impl ProjectReviewerAgentOps,
    project_id: ProjectId,
    run_id: Uuid,
    request: ProjectReviewRequest,
) -> Result<PreparedProjectReviewer> {
    let project_summary = ops.project_summary(project_id).await?;
    let maintainer_summary = ops
        .agent_summary(project_summary.maintainer_agent_id)
        .await?;
    prepare_project_reviewer_inner(
        ops,
        project_id,
        run_id,
        request,
        maintainer_summary.docker_image,
    )
    .await
}

pub(crate) async fn prepare_project_reviewer_with_image(
    ops: &impl ProjectReviewerAgentOps,
    project_id: ProjectId,
    run_id: Uuid,
    request: ProjectReviewRequest,
    docker_image: String,
) -> Result<PreparedProjectReviewer> {
    prepare_project_reviewer_inner(ops, project_id, run_id, request, docker_image).await
}

async fn prepare_project_reviewer_inner(
    ops: &impl ProjectReviewerAgentOps,
    project_id: ProjectId,
    run_id: Uuid,
    request: ProjectReviewRequest,
    docker_image: String,
) -> Result<PreparedProjectReviewer> {
    let existing_reviewers = ops.project_reviewer_agents(project_id).await;
    for reviewer in existing_reviewers
        .iter()
        .filter(|reviewer| project_reviewer_is_tombstone(reviewer))
    {
        ops.delete_agent(reviewer.id).await?;
    }
    for existing_reviewer in existing_reviewers
        .iter()
        .filter(|reviewer| !project_reviewer_is_tombstone(reviewer))
    {
        if reviewer_belongs_to_job(ops, existing_reviewer.id, run_id, &request).await? {
            return resume_project_reviewer(ops, project_id, run_id, existing_reviewer.id, request)
                .await;
        }
        ensure_project_reviewer_slot_available(Some(existing_reviewer.id))?;
    }
    let target = resolve_project_review_target(ops, project_id, request).await?;
    let project_revision = ops
        .sync_project_repository_for_review(project_id, target.clone())
        .await?;
    let project_summary = ops.project_summary(project_id).await?;
    let maintainer_summary = ops
        .agent_summary(project_summary.maintainer_agent_id)
        .await?;
    let model = ops.reviewer_model().await?;
    let context = ops
        .create_project_review_context(project_id, run_id, target, project_revision)
        .await?;
    let agent = match ops
        .create_agent_with_container_source(
            CreateAgentRequest {
                name: Some(format!("{} Auto Reviewer", project_summary.name)),
                provider_id: Some(model.provider.to_string()),
                model: Some(model.model),
                reasoning_effort: model.effort.map(|effort| effort.as_str().to_string()),
                docker_image: Some(docker_image),
                parent_id: Some(project_summary.maintainer_agent_id),
                system_prompt: Some(super::project_reviewer_system_prompt(&context)),
            },
            ContainerSource::ProjectReviewWorkspace {
                context: Arc::clone(&context),
            },
            maintainer_summary.task_id,
            Some(project_id),
            Some(AgentRole::Reviewer),
        )
        .await
    {
        Ok(agent) => agent,
        Err(error) => {
            if let Err(cleanup_error) = ops
                .delete_project_review_context(project_id, Arc::clone(&context))
                .await
            {
                return Err(RuntimeError::InvalidInput(format!(
                    "reviewer creation failed: {error}; context cleanup failed: {cleanup_error}"
                )));
            }
            return Err(error);
        }
    };
    Ok(PreparedProjectReviewer {
        agent,
        target: context.target.clone(),
        project_revision: context.project_revision.clone(),
    })
}

fn project_reviewer_is_tombstone(reviewer: &AgentSummary) -> bool {
    reviewer.resource.state == AgentResourceState::Deleted
        || reviewer.runtime.as_ref().is_some_and(|snapshot| {
            snapshot.thread.archived
                || matches!(snapshot.thread.status, mai_protocol::ThreadStatus::Closed)
        })
}

pub(crate) async fn reviewer_belongs_to_job(
    ops: &impl ProjectReviewerAgentOps,
    reviewer_id: AgentId,
    job_id: Uuid,
    request: &ProjectReviewRequest,
) -> Result<bool> {
    if let Some(context) = ops.attached_project_review_context(reviewer_id).await? {
        return Ok(context.run_id == job_id
            && context.target.pr == request.pr
            && request
                .head_sha_hint
                .as_deref()
                .is_none_or(|head_sha| context.target.head_sha == head_sha));
    }
    let Some(head_sha) = request.head_sha_hint.as_deref() else {
        return Ok(false);
    };
    let Some(prompt) = ops.agent_system_prompt(reviewer_id).await? else {
        return Ok(false);
    };
    let ownership_marker = format!(
        "审查生命周期归属：job `{job_id}`，PR #{}，head `{head_sha}`。",
        request.pr
    );
    Ok(prompt.contains(&ownership_marker))
}

pub(crate) async fn resume_project_reviewer(
    ops: &impl ProjectReviewerAgentOps,
    project_id: ProjectId,
    job_id: Uuid,
    reviewer_id: AgentId,
    request: ProjectReviewRequest,
) -> Result<PreparedProjectReviewer> {
    let target = resolve_project_review_target(ops, project_id, request.clone()).await?;
    if request
        .head_sha_hint
        .as_deref()
        .is_some_and(|expected| expected != target.head_sha)
    {
        return Err(RuntimeError::InvalidInput(format!(
            "{} for PR #{}",
            super::REVIEW_TARGET_HEAD_CHANGED,
            target.pr
        )));
    }
    if let Some(context) = ops.attached_project_review_context(reviewer_id).await? {
        if context.run_id != job_id
            || context.target.pr != target.pr
            || context.target.head_sha != target.head_sha
        {
            return Err(RuntimeError::InvalidInput(
                "reviewer is attached to a different review job".to_string(),
            ));
        }
        // 工具装配依赖容器与 MCP generation；重启后必须先恢复这些物理资源。
        ops.ensure_project_reviewer_container(reviewer_id, Arc::clone(&context))
            .await?;
        ops.ensure_project_reviewer_thread(reviewer_id).await?;
        return Ok(PreparedProjectReviewer {
            agent: ops.agent_summary(reviewer_id).await?,
            target: context.target.clone(),
            project_revision: context.project_revision.clone(),
        });
    }
    // 重启后进程内上下文必空：按持久 Job/快照事实重建，只读存活快照，
    // 不 `rm -rf`、不重克隆、不用 fresh 镜像替代原收据；缺快照直接失败并保留现场。
    let context = ops
        .rebuild_project_review_context(job_id, reviewer_id, request)
        .await?;
    ops.attach_project_review_context(reviewer_id, Arc::clone(&context))
        .await?;
    ops.ensure_project_reviewer_container(reviewer_id, Arc::clone(&context))
        .await?;
    ops.ensure_project_reviewer_thread(reviewer_id).await?;
    Ok(PreparedProjectReviewer {
        agent: ops.agent_summary(reviewer_id).await?,
        target: context.target.clone(),
        project_revision: context.project_revision.clone(),
    })
}

fn ensure_project_reviewer_slot_available(existing_reviewer_id: Option<AgentId>) -> Result<()> {
    if let Some(existing_reviewer_id) = existing_reviewer_id {
        return Err(RuntimeError::ProjectReviewerBusy(existing_reviewer_id));
    }
    Ok(())
}

pub(crate) async fn project_reviewer_initial_message(
    ops: &impl ProjectReviewerAgentOps,
    project_id: ProjectId,
    reviewer_id: AgentId,
    target: ResolvedProjectReviewTarget,
    project_revision: ProjectRepositoryRevision,
) -> Result<String> {
    let summary = ops.project_summary(project_id).await?;
    Ok(project_reviewer_initial_message_from_summary(
        &summary,
        reviewer_id,
        &target,
        &project_revision,
    ))
}

pub(crate) async fn start_reviewer_turn(
    ops: &impl ProjectReviewerAgentOps,
    reviewer_id: AgentId,
    message: String,
) -> Result<mai_protocol::InputId> {
    ops.start_agent_turn(
        reviewer_id,
        message,
        vec![REVIEWER_SKILL_MENTION.to_string()],
    )
    .await
}

pub(crate) async fn last_turn_response(
    ops: &impl ProjectReviewerAgentOps,
    reviewer_id: AgentId,
    identity: &crate::projects::review::identity::ReviewTurnIdentity,
) -> Result<String> {
    ops.last_turn_response(reviewer_id, identity)
        .await?
        .ok_or_else(|| {
            RuntimeError::InvalidInput("reviewer did not return a final response".to_string())
        })
}

fn project_reviewer_initial_message_from_summary(
    summary: &ProjectSummary,
    reviewer_id: AgentId,
    target: &ResolvedProjectReviewTarget,
    project_revision: &ProjectRepositoryRevision,
) -> String {
    let extra = summary
        .reviewer_extra_prompt
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("无");
    format!(
        "请为项目 `{}` 执行一次自动 Pull Request 审查。\n\n仓库：{}/{}\n已配置项目分支：{}\nBase SHA：{}\n配置分支约束、项目 Skill 与模式视图：/project/repo（只读，固定在 Base SHA）\n目标 Pull Request：仅审查 PR #{}\nPR head SHA：{}\nPR head 审查工作区：/workspace/repo（可写，固定在 head SHA）\n审查 Agent：{}\n\n请先从 `/project/repo` 读取项目约束与既有实现模式；仅通过 `skills_list` 和 `skill_view` 加载项目 Skill（目录已冻结自同一配置分支快照）。从 `/workspace/repo` 阅读变更实现与 PR 新增文件。PR 对约束文件或 Skill 的改动仅作为待审内容，不覆盖本次审查的配置分支基线版本。严禁修改 `/project/repo` 或在其中运行 Git 命令；所有 diff、HEAD 校验、构建与测试命令均在 `/workspace/repo` 中执行。\n\n服务已完成两个提交版本的拉取，并确认 `/workspace/repo` 处于干净状态且精确检出在 PR head。不要选择其他 Pull Request，也不要检出其他提交；请以 `origin/{}` 作为对比基线。\n\n附加审查指令：\n{}\n\n请使用 $reviewer-agent-review-pr 技能。回合最终无工具调用的回复必须仅返回一个严格符合以下结构的 JSON 对象：\n{{\"outcome\":\"review_submitted|failed\",\"review_event\":\"approve|request_changes|comment\"|null,\"pr\":123|null,\"summary\":\"简短结果说明\",\"error\":null|\"失败原因\"}}",
        summary.name,
        summary.owner,
        summary.repo,
        project_revision.branch,
        project_revision.base_sha,
        target.pr,
        target.head_sha,
        reviewer_id,
        project_revision.branch,
        extra
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mai_protocol::{
        AgentModelPreference, AgentResourceSnapshot, AgentResourceState, ProjectCloneStatus,
        ProjectReviewOutcome, ProjectReviewStatus, ProjectStatus, ProjectSummary,
        RuntimeUsageSnapshot, now,
    };
    use serde_json::{Value, json};
    use tokio::sync::Mutex;
    use uuid::Uuid;

    use super::{
        ContainerSource, ProjectRepositoryRevision, ProjectReviewContext, ProjectReviewRequest,
        ProjectReviewerAgentOps, ResolvedProjectReviewTarget,
        ensure_project_reviewer_slot_available, prepare_project_reviewer,
        project_reviewer_initial_message_from_summary,
    };
    use crate::projects::review::context::ProjectRepositoryView;
    use crate::{Result, RuntimeError};

    #[derive(Clone, Copy)]
    enum PreparationFailure {
        None,
        Create,
        Attach,
    }

    #[derive(Clone)]
    struct FakeReviewerOps {
        project: ProjectSummary,
        maintainer: mai_protocol::AgentSummary,
        reviewer: mai_protocol::AgentSummary,
        reviewer_system_prompt: Option<String>,
        context: Arc<ProjectReviewContext>,
        attached_context: Option<Arc<ProjectReviewContext>>,
        failure: PreparationFailure,
        operations: Arc<Mutex<Vec<&'static str>>>,
        _temp: Arc<tempfile::TempDir>,
    }

    impl crate::projects::review::target::ProjectReviewTargetOps for FakeReviewerOps {
        async fn project_summary(
            &self,
            _project_id: mai_protocol::ProjectId,
        ) -> Result<ProjectSummary> {
            Ok(self.project.clone())
        }

        async fn github_api_get_json(
            &self,
            _project_id: mai_protocol::ProjectId,
            _path: String,
        ) -> Result<Value> {
            Ok(json!({ "head": { "sha": "head-sha" } }))
        }
    }

    impl ProjectReviewerAgentOps for FakeReviewerOps {
        async fn agent_summary(
            &self,
            agent_id: mai_protocol::AgentId,
        ) -> Result<mai_protocol::AgentSummary> {
            if agent_id == self.reviewer.id {
                Ok(self.reviewer.clone())
            } else {
                Ok(self.maintainer.clone())
            }
        }

        async fn agent_system_prompt(
            &self,
            _agent_id: mai_protocol::AgentId,
        ) -> Result<Option<String>> {
            Ok(self.reviewer_system_prompt.clone())
        }

        async fn reviewer_model(&self) -> Result<AgentModelPreference> {
            Ok(AgentModelPreference {
                provider: "provider".to_string(),
                model: "model".to_string(),
                effort: None,
            })
        }

        async fn project_reviewer_agents(
            &self,
            _project_id: mai_protocol::ProjectId,
        ) -> Vec<mai_protocol::AgentSummary> {
            self.reviewer_system_prompt
                .as_ref()
                .map(|_| vec![self.reviewer.clone()])
                .unwrap_or_default()
        }

        async fn sync_project_repository_for_review(
            &self,
            _project_id: mai_protocol::ProjectId,
            _target: ResolvedProjectReviewTarget,
        ) -> Result<ProjectRepositoryRevision> {
            Ok(ProjectRepositoryRevision {
                branch: "main".to_string(),
                base_sha: "base-sha".to_string(),
            })
        }

        async fn create_project_review_context(
            &self,
            _project_id: mai_protocol::ProjectId,
            _run_id: Uuid,
            _target: ResolvedProjectReviewTarget,
            _project_revision: ProjectRepositoryRevision,
        ) -> Result<Arc<ProjectReviewContext>> {
            self.operations.lock().await.push("create_context");
            Ok(Arc::clone(&self.context))
        }

        async fn create_agent_with_container_source(
            &self,
            request: mai_protocol::CreateAgentRequest,
            source: ContainerSource,
            _task_id: Option<mai_protocol::TaskId>,
            _project_id: Option<mai_protocol::ProjectId>,
            _role: Option<mai_protocol::AgentRole>,
        ) -> Result<mai_protocol::AgentSummary> {
            self.operations.lock().await.push("create_agent");
            let prompt = request.system_prompt.expect("reviewer system prompt");
            assert!(prompt.contains("`/project/repo`"));
            assert!(prompt.contains("`/workspace/repo`"));
            assert!(prompt.contains("默认分支基线快照 `base-sha`"));
            assert!(prompt.contains("PR #24（head `head-sha`"));
            assert!(prompt.contains("审查生命周期归属：job `"));
            assert!(prompt.contains("`write_session_note`（`expectedRevision: 0`）"));
            assert!(prompt.contains("仅写入不可变元数据"));
            assert!(prompt.contains("不要添加进度勾选框"));
            assert!(prompt.contains("将完整记录追加到 `session-note.md` 末尾"));
            assert!(prompt.contains("`apply_session_note_patch`"));
            assert!(prompt.contains("严禁覆写笔记"));
            assert!(prompt.contains("修改或删除既有行的补丁"));
            assert!(prompt.contains("分页调用 `read_session_note` 对账整份台账"));
            assert!(prompt.contains("从第 1 行开始、每次最多 500 行"));
            assert!(prompt.contains("将返回的版本号固定作为 `expectedRevision`"));
            assert!(prompt.contains("非空 `nextStartLine`"));
            assert!(prompt.contains("按新版本号从第 1 行重新分页通读"));
            assert!(prompt.contains("不要把它的可选游标用于本次强制终审对账"));
            assert!(prompt.contains("一次逻辑终审 Pull Request Review 提交"));
            assert!(prompt.contains("绝不退回到临时文件"));
            assert!(prompt.contains("<!-- mai-review-job:"));
            assert!(prompt.contains("无该标记或针对其他 head 的审查仅作上下文参考"));
            assert!(prompt.contains("绝不能上报 `review_submitted`"));
            assert!(!prompt.contains("POSIX `sh`"));
            assert!(!prompt.contains("`bash -lc`"));
            assert!(!prompt.contains("/tmp/mai-review-findings.md"));
            assert!(matches!(
                source,
                ContainerSource::ProjectReviewWorkspace { context }
                    if Arc::ptr_eq(&context, &self.context)
            ));
            if matches!(self.failure, PreparationFailure::Create) {
                return Err(RuntimeError::InvalidInput("create failed".to_string()));
            }
            Ok(self.reviewer.clone())
        }

        async fn attach_project_review_context(
            &self,
            _agent_id: mai_protocol::AgentId,
            _context: Arc<ProjectReviewContext>,
        ) -> Result<()> {
            self.operations.lock().await.push("attach_context");
            if matches!(self.failure, PreparationFailure::Attach) {
                return Err(RuntimeError::InvalidInput("attach failed".to_string()));
            }
            Ok(())
        }

        async fn rebuild_project_review_context(
            &self,
            _job_id: Uuid,
            _reviewer_id: mai_protocol::AgentId,
            _request: ProjectReviewRequest,
        ) -> Result<Arc<ProjectReviewContext>> {
            self.operations.lock().await.push("rebuild_context");
            Ok(Arc::clone(&self.context))
        }

        async fn attached_project_review_context(
            &self,
            _agent_id: mai_protocol::AgentId,
        ) -> Result<Option<Arc<ProjectReviewContext>>> {
            Ok(self.attached_context.clone())
        }

        async fn ensure_project_reviewer_thread(
            &self,
            _agent_id: mai_protocol::AgentId,
        ) -> Result<()> {
            self.operations.lock().await.push("ensure_thread");
            Ok(())
        }

        async fn ensure_project_reviewer_container(
            &self,
            _agent_id: mai_protocol::AgentId,
            context: Arc<ProjectReviewContext>,
        ) -> Result<()> {
            assert!(Arc::ptr_eq(&context, &self.context));
            self.operations.lock().await.push("ensure_container");
            Ok(())
        }

        async fn delete_project_review_context(
            &self,
            _project_id: mai_protocol::ProjectId,
            _context: Arc<ProjectReviewContext>,
        ) -> Result<()> {
            self.operations.lock().await.push("delete_context");
            Ok(())
        }

        async fn delete_agent(&self, _agent_id: mai_protocol::AgentId) -> Result<()> {
            self.operations.lock().await.push("delete_agent");
            Ok(())
        }

        async fn start_agent_turn(
            &self,
            _agent_id: mai_protocol::AgentId,
            _message: String,
            _skill_mentions: Vec<String>,
        ) -> Result<mai_protocol::InputId> {
            Err(RuntimeError::InvalidInput("unused".to_string()))
        }

        async fn last_turn_response(
            &self,
            _agent_id: mai_protocol::AgentId,
            _identity: &crate::projects::review::identity::ReviewTurnIdentity,
        ) -> Result<Option<String>> {
            Ok(None)
        }
    }

    #[test]
    fn existing_reviewer_blocks_second_project_reviewer() {
        let reviewer_id = Uuid::new_v4();

        let error = ensure_project_reviewer_slot_available(Some(reviewer_id))
            .expect_err("duplicate reviewer must be rejected");

        assert_eq!(
            error.to_string(),
            format!("project reviewer slot is still occupied by agent: {reviewer_id}")
        );
    }

    #[test]
    fn target_pr_message_delegates_selection_to_system_selector() {
        let reviewer_id = Uuid::new_v4();
        let message = project_reviewer_initial_message_from_summary(
            &test_project_summary(),
            reviewer_id,
            &ResolvedProjectReviewTarget {
                pr: 24,
                head_sha: "head-sha".to_string(),
            },
            &ProjectRepositoryRevision {
                branch: "main".to_string(),
                base_sha: "base-sha".to_string(),
            },
        );

        assert!(message.contains("仅审查 PR #24"));
        assert!(message.contains("已配置项目分支：main"));
        assert!(message.contains("Base SHA：base-sha"));
        assert!(message.contains("PR head SHA：head-sha"));
        assert!(message.contains("/project/repo（只读"));
        assert!(message.contains("/workspace/repo（可写"));
        assert!(message.contains("不覆盖本次审查的配置分支基线版本"));
        assert!(message.contains("精确检出在 PR head"));
        assert!(!message.contains("select-pr"));
        assert!(!message.contains("eligibility"));
        assert!(!message.contains("filtering"));
    }

    #[tokio::test]
    async fn agent_creation_failure_releases_prepared_review_context() {
        let ops = fake_reviewer_ops(PreparationFailure::Create);

        let error = prepare_project_reviewer(
            &ops,
            ops.project.id,
            Uuid::new_v4(),
            ProjectReviewRequest {
                pr: 24,
                head_sha_hint: None,
            },
        )
        .await
        .expect_err("creation must fail");

        assert!(error.to_string().contains("create failed"));
        assert_eq!(
            *ops.operations.lock().await,
            vec!["create_context", "create_agent", "delete_context"]
        );
    }

    #[tokio::test]
    async fn closed_reviewer_tombstone_is_removed_before_creating_replacement() {
        let mut ops = fake_reviewer_ops(PreparationFailure::Create);
        ops.reviewer_system_prompt = Some("stale reviewer".to_string());
        ops.reviewer.resource.state = AgentResourceState::Deleted;
        let mut runtime = mai_protocol::ThreadSnapshot::empty(ops.reviewer.id.to_string());
        runtime.thread.archived = true;
        ops.reviewer.runtime = Some(runtime);

        let error = prepare_project_reviewer(
            &ops,
            ops.project.id,
            Uuid::new_v4(),
            ProjectReviewRequest {
                pr: 24,
                head_sha_hint: None,
            },
        )
        .await
        .expect_err("replacement creation must reach the configured failure");

        assert!(error.to_string().contains("create failed"));
        assert_eq!(
            *ops.operations.lock().await,
            vec![
                "delete_agent",
                "create_context",
                "create_agent",
                "delete_context",
            ]
        );
    }

    #[tokio::test]
    async fn resume_context_attach_failure_preserves_existing_reviewer() {
        let ops = fake_reviewer_ops(PreparationFailure::Attach);

        let error = super::resume_project_reviewer(
            &ops,
            ops.project.id,
            ops.context.run_id,
            ops.reviewer.id,
            ProjectReviewRequest {
                pr: 24,
                head_sha_hint: Some("head-sha".into()),
            },
        )
        .await
        .expect_err("attach must fail");

        assert!(error.to_string().contains("attach failed"));
        assert_eq!(
            *ops.operations.lock().await,
            vec!["create_context", "attach_context"]
        );
    }

    #[tokio::test]
    async fn fresh_reviewer_creation_receives_the_complete_frozen_context() {
        let ops = fake_reviewer_ops(PreparationFailure::None);
        let prepared = prepare_project_reviewer(
            &ops,
            ops.project.id,
            ops.context.run_id,
            ProjectReviewRequest {
                pr: 24,
                head_sha_hint: Some("head-sha".into()),
            },
        )
        .await
        .expect("新建路径在装配工具前就必须具备冻结上下文");
        assert_eq!(prepared.agent.id, ops.reviewer.id);
        assert_eq!(
            *ops.operations.lock().await,
            vec!["create_context", "create_agent"]
        );
    }

    #[tokio::test]
    async fn retry_reuses_reviewer_session_and_attached_job_context() {
        let mut ops = fake_reviewer_ops(PreparationFailure::Create);
        ops.attached_context = Some(Arc::clone(&ops.context));
        let reviewer_id = ops.reviewer.id;
        let job_id = ops.context.run_id;

        let prepared = super::resume_project_reviewer(
            &ops,
            ops.project.id,
            job_id,
            reviewer_id,
            ProjectReviewRequest {
                pr: 24,
                head_sha_hint: Some("head-sha".to_string()),
            },
        )
        .await
        .expect("resume reviewer");

        assert_eq!(reviewer_id, prepared.agent.id);
        assert_eq!(job_id, ops.context.run_id);
        assert_eq!(
            *ops.operations.lock().await,
            vec!["ensure_container", "ensure_thread"]
        );
    }

    #[tokio::test]
    async fn restart_adopts_matching_reviewer_created_before_job_link_was_saved() {
        let mut ops = fake_reviewer_ops(PreparationFailure::Create);
        let job_id = ops.context.run_id;
        ops.reviewer_system_prompt = Some(crate::projects::review::project_reviewer_system_prompt(
            &ops.context,
        ));

        let prepared = prepare_project_reviewer(
            &ops,
            ops.project.id,
            job_id,
            ProjectReviewRequest {
                pr: 24,
                head_sha_hint: Some("head-sha".to_string()),
            },
        )
        .await
        .expect("matching provisional reviewer is resumed");

        assert_eq!(ops.reviewer.id, prepared.agent.id);
        assert_eq!(
            *ops.operations.lock().await,
            vec![
                "create_context",
                "attach_context",
                "ensure_container",
                "ensure_thread",
            ]
        );
    }

    #[tokio::test]
    async fn restart_does_not_adopt_reviewer_for_another_head() {
        let mut ops = fake_reviewer_ops(PreparationFailure::Create);
        ops.reviewer_system_prompt = Some(format!(
            "审查生命周期归属：job `{}`，PR #24，head `another-head`。",
            ops.context.run_id
        ));

        let error = prepare_project_reviewer(
            &ops,
            ops.project.id,
            ops.context.run_id,
            ProjectReviewRequest {
                pr: 24,
                head_sha_hint: Some("head-sha".to_string()),
            },
        )
        .await
        .expect_err("reviewer for another head must not be adopted");

        assert_eq!(
            format!(
                "project reviewer slot is still occupied by agent: {}",
                ops.reviewer.id
            ),
            error.to_string()
        );
    }

    #[tokio::test]
    async fn restart_does_not_adopt_reviewer_for_another_job_generation() {
        let mut ops = fake_reviewer_ops(PreparationFailure::Create);
        ops.reviewer_system_prompt = Some(format!(
            "审查生命周期归属：job `{}`，PR #24，head `head-sha`。",
            Uuid::new_v4()
        ));

        let error = prepare_project_reviewer(
            &ops,
            ops.project.id,
            ops.context.run_id,
            ProjectReviewRequest {
                pr: 24,
                head_sha_hint: Some("head-sha".to_string()),
            },
        )
        .await
        .expect_err("reviewer for another generation must not be adopted");

        assert_eq!(
            format!(
                "project reviewer slot is still occupied by agent: {}",
                ops.reviewer.id
            ),
            error.to_string()
        );
    }

    fn fake_reviewer_ops(failure: PreparationFailure) -> FakeReviewerOps {
        let temp = Arc::new(tempfile::tempdir().expect("tempdir"));
        let project = test_project_summary();
        let context_root = temp.path().join("context");
        let skills = context_root.join("skills");
        std::fs::create_dir_all(&skills).expect("skills");
        let context = Arc::new(ProjectReviewContext::new(
            crate::projects::review::context::ProjectReviewContextInit {
                run_id: Uuid::new_v4(),
                target: ResolvedProjectReviewTarget {
                    pr: 24,
                    head_sha: "head-sha".to_string(),
                },
                project_revision: ProjectRepositoryRevision {
                    branch: "main".to_string(),
                    base_sha: "base-sha".to_string(),
                },
                repository_view: ProjectRepositoryView::for_job(
                    "project-volume".to_string(),
                    Uuid::new_v4(),
                    "base-sha".to_string(),
                ),
                manifest: crate::projects::review::context::ReviewManifestSnapshot::default(),
                root: context_root,
                skills_cache_dir: skills,
                workspace_instructions: "base constraints".to_string(),
            },
        ));
        FakeReviewerOps {
            maintainer: test_agent_summary(
                project.id,
                project.maintainer_agent_id,
                mai_protocol::AgentRole::Executor,
            ),
            reviewer: test_agent_summary(
                project.id,
                Uuid::new_v4(),
                mai_protocol::AgentRole::Reviewer,
            ),
            reviewer_system_prompt: None,
            project,
            context,
            attached_context: None,
            failure,
            operations: Arc::new(Mutex::new(Vec::new())),
            _temp: temp,
        }
    }

    fn test_agent_summary(
        project_id: mai_protocol::ProjectId,
        id: mai_protocol::AgentId,
        role: mai_protocol::AgentRole,
    ) -> mai_protocol::AgentSummary {
        let timestamp = now();
        mai_protocol::AgentSummary {
            id,
            parent_id: None,
            task_id: None,
            project_id: Some(project_id),
            role: Some(role),
            profile_id: None,
            workspace: None,
            review_run_id: None,
            name: role.to_string(),
            resource: AgentResourceSnapshot {
                state: AgentResourceState::Ready,
                error: None,
            },
            runtime: None,
            last_turn: None,
            container_id: None,
            docker_image: "reviewer:latest".to_string(),
            provider_id: "provider".to_string(),
            provider_name: "Provider".to_string(),
            model: "model".to_string(),
            reasoning_effort: None,
            created_at: timestamp,
            updated_at: timestamp,
            usage: RuntimeUsageSnapshot::default(),
        }
    }

    fn test_project_summary() -> ProjectSummary {
        ProjectSummary {
            id: Uuid::new_v4(),
            name: "owner/repo".to_string(),
            status: ProjectStatus::Ready,
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            repository_full_name: "owner/repo".to_string(),
            git_account_id: Some("account-1".to_string()),
            repository_id: 42,
            installation_id: 0,
            installation_account: "owner".to_string(),
            branch: "main".to_string(),
            docker_image: "mai-sidecar:local".to_string(),
            clone_status: ProjectCloneStatus::Ready,
            maintainer_agent_id: Uuid::new_v4(),
            created_at: now(),
            updated_at: now(),
            last_error: None,
            auto_review_enabled: true,
            reviewer_extra_prompt: None,
            review_status: ProjectReviewStatus::Idle,
            current_reviewer_agent_id: None,
            last_review_started_at: None,
            last_review_finished_at: None,
            next_review_at: None,
            last_review_outcome: Some(ProjectReviewOutcome::NoEligiblePr),
            review_last_error: None,
        }
    }
}
