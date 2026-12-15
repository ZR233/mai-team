use super::*;

use crate::shell_quote_word;
use mai_workspace_git::GIT_TOKEN_ENV;

use crate::projects::workspace::{git_shell_credential_prelude, git_shell_retry_function};

impl AgentRuntime {
    /// 发布一次克隆结果。
    ///
    /// 两个顺序保证：
    /// 1. 项目已经进入 `Deleting` 时直接拒绝：删除终态不允许被迟到的克隆结果改写（store 的
    ///    UPDATE 守卫也会拒绝把 `Deleting` 改回其它状态，这里提前给出明确错误）。
    /// 2. 先写库、再替换内存投影：数据库拒绝（状态守卫、行已删除等）时内存不能显示成功。
    pub(super) async fn set_project_clone_result(
        &self,
        project_id: ProjectId,
        status: ProjectStatus,
        clone_status: ProjectCloneStatus,
        last_error: Option<String>,
    ) -> Result<ProjectSummary> {
        let project = self.project(project_id).await?;
        let mut summary = project.summary.write().await;
        if summary.status == ProjectStatus::Deleting {
            return Err(RuntimeError::InvalidInput(format!(
                "project `{project_id}` is being deleted; the clone result is discarded"
            )));
        }
        let mut updated = summary.clone();
        updated.status = status;
        updated.clone_status = clone_status;
        updated.last_error = last_error;
        updated.updated_at = now();
        self.deps.store.save_project(&updated).await?;
        *summary = updated.clone();
        self.events
            .publish(MaiProductEventKind::ProjectUpdated {
                project: updated.clone(),
            })
            .await;
        Ok(updated)
    }

    pub(super) async fn start_project_workspace(
        self: &Arc<Self>,
        project_id: ProjectId,
        maintainer_agent_id: AgentId,
    ) -> Result<()> {
        self.set_project_clone_result(
            project_id,
            ProjectStatus::Creating,
            ProjectCloneStatus::Cloning,
            None,
        )
        .await?;

        if let Err(err) = self
            .clone_project_repository(project_id, maintainer_agent_id)
            .await
        {
            let _ = self.delete_project_sidecar(project_id).await;
            self.set_project_clone_result(
                project_id,
                ProjectStatus::Failed,
                ProjectCloneStatus::Failed,
                Some(err.to_string()),
            )
            .await?;
            tracing::warn!(project_id = %project_id, "project workspace clone failed: {err}");
            return Ok(());
        }

        let maintainer = self.agent(maintainer_agent_id).await?;
        let source = agents::ContainerSource::ProjectWorkspace {
            workspace_volume: project_agent_workspace_volume(
                &project_id.to_string(),
                &maintainer_agent_id.to_string(),
            ),
            repo_path: projects::workspace::AGENT_WORKSPACE_REPO_PATH.to_string(),
            repository_view: None,
        };
        let prepared = async {
            agents::ensure_agent_container_with_source(self.as_ref(), &maintainer, &source).await?;
            let summary = maintainer.summary.read().await.clone();
            let resource = runtime_agent_creation::PreparedAgentResource::new(self, summary);
            Box::pin(self.register_prepared_agent(resource)).await
        }
        .await;
        if let Err(error) = prepared {
            self.set_project_clone_result(
                project_id,
                ProjectStatus::Failed,
                ProjectCloneStatus::Failed,
                Some(error.to_string()),
            )
            .await?;
            return Err(error);
        }
        self.set_project_clone_result(
            project_id,
            ProjectStatus::Ready,
            ProjectCloneStatus::Ready,
            None,
        )
        .await?;
        self.start_project_review_loop_if_ready(project_id).await?;
        Ok(())
    }

    pub(super) async fn start_enabled_project_review_workers(self: &Arc<Self>) {
        projects::review::worker::start_enabled_project_review_workers(Arc::clone(self)).await
    }

    pub(super) async fn start_project_review_loop_if_ready(
        self: &Arc<Self>,
        project_id: ProjectId,
    ) -> Result<()> {
        let result = projects::review::worker::start_project_review_loop_if_ready(
            Arc::clone(self),
            project_id,
        )
        .await;
        self.review_discovery_scheduler.notify();
        result
    }

    pub(super) async fn stop_project_review_loop(self: &Arc<Self>, project_id: ProjectId) {
        projects::review::worker::stop_project_review_loop(Arc::clone(self), project_id).await;
        self.review_discovery_scheduler.notify();
    }

    #[cfg(test)]
    pub(super) async fn run_project_review_once(
        self: &Arc<Self>,
        project_id: ProjectId,
        cancellation_token: CancellationToken,
        request: projects::review::target::ProjectReviewRequest,
    ) -> Result<ProjectReviewCycleResult> {
        let project = self.project(project_id).await?;
        let _review_cycle_guard = project.review_cycle_lock.lock().await;
        projects::review::cycle::run_project_review_once(
            self,
            project_id,
            cancellation_token,
            request,
        )
        .await
    }

    pub(super) async fn run_project_review_job_attempt(
        self: &Arc<Self>,
        job: ProjectReviewJobSummary,
        owner: String,
        cancellation_token: CancellationToken,
    ) -> Result<ProjectReviewCycleResult> {
        let _claim =
            self.local_review_attempts
                .register(job.id, &owner, cancellation_token.clone())?;
        if !cancellation_token.is_cancelled() {
            self.restore_claimed_review_agent(&job).await?;
        }
        projects::review::job_attempt::run_project_review_job_attempt(
            self,
            job,
            owner,
            cancellation_token,
        )
        .await
    }

    pub(super) async fn ensure_project_repository_ready(
        &self,
        project_id: ProjectId,
    ) -> Result<()> {
        self.sync_project_repository(
            project_id,
            projects::workspace::ProjectRepositorySyncTarget::DefaultBranch,
        )
        .await
        .map(|_| ())
    }

    pub(super) async fn restore_project_repositories(&self) {
        let projects = self.list_projects().await;
        for project in projects {
            if project.status != ProjectStatus::Ready
                || project.clone_status != ProjectCloneStatus::Ready
            {
                continue;
            }
            let result = async {
                self.sync_project_repository(
                    project.id,
                    projects::workspace::ProjectRepositorySyncTarget::DefaultBranch,
                )
                .await?;
                self.refresh_project_skill_cache_from_project_repository(project.id)
                    .await
            }
            .await;
            if let Err(error) = result {
                tracing::warn!(
                    project_id = %project.id,
                    "failed to restore project repository during startup: {error}"
                );
            }
        }
    }

    pub(super) async fn sync_project_repository(
        &self,
        project_id: ProjectId,
        target: projects::workspace::ProjectRepositorySyncTarget,
    ) -> Result<projects::workspace::ProjectRepositoryRevision> {
        let project = self.project(project_id).await?;
        let _repo_sync_guard = project.repo_sync_lock.lock().await;
        let summary = project.summary.read().await.clone();
        let token = self.project_git_token(project_id).await?.ok_or_else(|| {
            RuntimeError::InvalidInput("project git account token is not configured".to_string())
        })?;
        self.ensure_project_cache_volume(project_id).await?;
        self.sync_project_repository_volume(&summary, &token, &target)
            .await
    }

    pub(super) async fn ensure_agent_workspace_volume(
        &self,
        agent_id: AgentId,
        volume: &str,
        role_override: Option<AgentRole>,
    ) -> Result<()> {
        let agent = self.agent(agent_id).await?;
        let summary = agent.summary.read().await.clone();
        let Some(project_id) = summary.project_id else {
            return Ok(());
        };
        let role = role_override.or(summary.role).unwrap_or_default();
        self.deps
            .docker
            .ensure_volume(
                volume,
                &[
                    ("mai.team.managed", "true".to_string()),
                    ("mai.team.kind", "agent-workspace".to_string()),
                    ("mai.team.project", project_id.to_string()),
                    ("mai.team.agent", agent_id.to_string()),
                    ("mai.team.role", role.to_string()),
                ],
            )
            .await?;
        Ok(())
    }

    pub(super) async fn ensure_project_cache_volume(&self, project_id: ProjectId) -> Result<()> {
        let volume = project_cache_volume(&project_id.to_string());
        self.deps
            .docker
            .ensure_volume(
                &volume,
                &[
                    ("mai.team.managed", "true".to_string()),
                    ("mai.team.kind", "project-cache".to_string()),
                    ("mai.team.project", project_id.to_string()),
                ],
            )
            .await?;
        Ok(())
    }

    pub(super) async fn sync_agent_workspace_volume_repo(
        &self,
        project: &ProjectSummary,
        agent_id: AgentId,
        token: &str,
    ) -> Result<()> {
        let project_record = self.project(project.id).await?;
        let _repo_sync_guard = project_record.repo_sync_lock.lock().await;
        self.sync_project_repository_volume(
            project,
            token,
            &projects::workspace::ProjectRepositorySyncTarget::DefaultBranch,
        )
        .await?;
        self.sync_agent_workspace_volume_from_cache_repo(project, agent_id, token)
            .await
    }

    pub(super) async fn sync_agent_workspace_volume_from_cache_repo(
        &self,
        project: &ProjectSummary,
        agent_id: AgentId,
        token: &str,
    ) -> Result<()> {
        let volume = project_agent_workspace_volume(&project.id.to_string(), &agent_id.to_string());
        let cache_volume = project_cache_volume(&project.id.to_string());
        self.ensure_agent_workspace_volume(agent_id, &volume, None)
            .await?;
        let repo_url = github::github_clone_url(&project.owner, &project.repo);
        let branch = format!("mai-agent/{agent_id}");
        let origin_branch = format!("origin/{}", project.branch);
        let command = format!(
            "set -eu\n{}{}\
             rm -rf /workspace/repo\n\
             mkdir -p /workspace /workspace/.mai/install-log /workspace/.mai/tool-state /workspace/tmp\n\
             git_with_retry clone --no-checkout -- /cache/repo.git /workspace/repo\n\
             cd /workspace/repo\n\
             git_with_retry fetch /cache/repo.git '+refs/pull/*/head:refs/remotes/origin/pr/*'\n\
             git remote set-url origin {}\n\
             git checkout -B {} {}",
            git_shell_credential_prelude(),
            git_shell_retry_function(),
            shell_quote_word(&repo_url),
            shell_quote_word(&branch),
            shell_quote_word(&origin_branch),
        );
        let env = [(GIT_TOKEN_ENV.to_string(), token.to_string())];
        let sidecar_name = format!("mai-tool-git-clone-{agent_id}");
        let cache_mounts = [ContainerVolumeMount::read_only(&cache_volume, "/cache")?];
        let output = self
            .deps
            .docker
            .run_sidecar_shell_env(&SidecarParams {
                name: &sidecar_name,
                image: &self.sidecar_image,
                command: &command,
                args: &[],
                cwd: None,
                env: &env,
                workspace_volume: Some(&volume),
                mounts: &cache_mounts,
                timeout_secs: Some(600),
            })
            .await?;
        if output.status != 0 {
            let message = redact_secret(&format!("{}{}", output.stdout, output.stderr), token);
            return Err(RuntimeError::InvalidInput(format!(
                "project agent workspace volume clone failed: {message}"
            )));
        }
        Ok(())
    }

    pub(super) async fn sync_project_review_workspace_volume_from_repository(
        &self,
        project: &ProjectSummary,
        agent_id: AgentId,
        target: &projects::workspace::ProjectRepositoryReviewTarget,
        revision: &projects::workspace::ProjectRepositoryRevision,
        token: &str,
    ) -> Result<()> {
        let volume = project_agent_workspace_volume(&project.id.to_string(), &agent_id.to_string());
        let repository_volume = project_cache_volume(&project.id.to_string());
        self.ensure_agent_workspace_volume(agent_id, &volume, Some(AgentRole::Reviewer))
            .await?;
        let repo_url = github::github_clone_url(&project.owner, &project.repo);
        let command =
            projects::workspace::repository::reviewer_checkout_command(&repo_url, target, revision);
        let env = [(GIT_TOKEN_ENV.to_string(), token.to_string())];
        let sidecar_name = format!("mai-tool-review-clone-{agent_id}");
        let mounts = [ContainerVolumeMount::read_only(
            &repository_volume,
            "/project",
        )?];
        let output = self
            .deps
            .docker
            .run_sidecar_shell_env(&SidecarParams {
                name: &sidecar_name,
                image: &self.sidecar_image,
                command: &command,
                args: &[],
                cwd: None,
                env: &env,
                workspace_volume: Some(&volume),
                mounts: &mounts,
                timeout_secs: Some(600),
            })
            .await?;
        if output.status != 0 {
            let message = redact_secret(&format!("{}{}", output.stdout, output.stderr), token);
            return Err(RuntimeError::InvalidInput(format!(
                "project reviewer workspace preparation failed: {message}"
            )));
        }
        Ok(())
    }

    pub(super) async fn sync_project_repository_volume(
        &self,
        project: &ProjectSummary,
        token: &str,
        target: &projects::workspace::ProjectRepositorySyncTarget,
    ) -> Result<projects::workspace::ProjectRepositoryRevision> {
        let volume = project_cache_volume(&project.id.to_string());
        self.ensure_project_cache_volume(project.id).await?;
        let repo_url = github::github_clone_url(&project.owner, &project.repo);
        let branch_ref = format!("refs/heads/{}", project.branch);
        let default_fetch = format!("+{branch_ref}:{branch_ref}");
        let review_fetch = target
            .review()
            .map(|target| {
                let pull_ref = format!("refs/pull/{}/head", target.pr);
                format!(
                    "git_with_retry -C /workspace/repo.git fetch origin {}\n",
                    shell_quote_word(&format!("+{pull_ref}:{pull_ref}"))
                )
            })
            .unwrap_or_default();
        let review_resolution = target
            .review()
            .map(|target| {
                let pull_ref = format!("refs/pull/{}/head^{{commit}}", target.pr);
                let (_, head_marker) = projects::workspace::repository::sync_result_markers();
                format!(
                    "expected_head={}\n\
                     head_sha=$(git -C /workspace/repo.git rev-parse {})\n\
                     if [ \"$head_sha\" != \"$expected_head\" ]; then\n\
                       echo \"project PR ref mismatch: expected $expected_head, found $head_sha\" >&2\n\
                       exit 1\n\
                     fi\n\
                     printf '{}%s\\n' \"$head_sha\"\n",
                    shell_quote_word(&target.head_sha),
                    shell_quote_word(&pull_ref),
                    head_marker,
                )
            })
            .unwrap_or_default();
        let (base_marker, _) = projects::workspace::repository::sync_result_markers();
        // Review 只写裸库对象及对应 PR ref，不改变其它消费者或项目默认分支的 worktree。
        let update_default_workspace = if target.review().is_none() {
            r#"common_dir=$(git -C /workspace/repo rev-parse --git-common-dir 2>/dev/null || true)
if [ "$common_dir" = /workspace/repo.git ] && (
  git -C /workspace/repo reset --hard &&
  git -C /workspace/repo clean -fdx &&
  git -C /workspace/repo checkout --detach "$base_sha"
); then
  :
else
  rm -rf /workspace/repo
  git --git-dir=/workspace/repo.git worktree prune
  git --git-dir=/workspace/repo.git worktree add --detach /workspace/repo "$base_sha"
fi
git -C /workspace/repo reset --hard "$base_sha"
git -C /workspace/repo clean -fdx
test "$(git -C /workspace/repo rev-parse HEAD)" = "$base_sha"
test -z "$(git -C /workspace/repo status --porcelain)"
"#
        } else {
            ""
        };
        let command = format!(
            r#"set -eu
{credential}{retry}mkdir -p /workspace
if [ -d /workspace/repo.git ] && [ "$(git -C /workspace/repo.git rev-parse --is-bare-repository 2>/dev/null || true)" = true ]; then
  git -C /workspace/repo.git remote set-url origin {repo_url}
else
  rm -rf /workspace/repo /workspace/repo.git
  git init --bare /workspace/repo.git
  git -C /workspace/repo.git remote add origin {repo_url}
fi
git_with_retry -C /workspace/repo.git fetch --prune origin {default_fetch}
{review_fetch}base_sha=$(git -C /workspace/repo.git rev-parse {base_commit})
{review_resolution}{update_default_workspace}
printf '{base_marker}%s\n' "$base_sha"
"#,
            credential = git_shell_credential_prelude(),
            retry = git_shell_retry_function(),
            repo_url = shell_quote_word(&repo_url),
            default_fetch = shell_quote_word(&default_fetch),
            base_commit = shell_quote_word(&format!("{branch_ref}^{{commit}}")),
        );
        let env = [(GIT_TOKEN_ENV.to_string(), token.to_string())];
        let sidecar_name = format!("mai-tool-git-cache-{}-{}", project.id, Uuid::new_v4());
        let output = self
            .deps
            .docker
            .run_sidecar_shell_env(&SidecarParams {
                name: &sidecar_name,
                image: &self.sidecar_image,
                command: &command,
                args: &[],
                cwd: None,
                env: &env,
                workspace_volume: Some(&volume),
                mounts: &[],
                timeout_secs: Some(1800),
            })
            .await?;
        if output.status != 0 {
            let message = redact_secret(&format!("{}{}", output.stdout, output.stderr), token);
            return Err(RuntimeError::InvalidInput(format!(
                "project repository volume sync failed: {message}"
            )));
        }
        projects::workspace::repository::parse_sync_result(
            &project.branch,
            &output.stdout,
            target.review().map(|target| target.head_sha.as_str()),
        )
    }

    pub(super) async fn refresh_project_review_projection(
        &self,
        project_id: ProjectId,
        outcome: Option<ProjectReviewOutcome>,
    ) -> Result<ProjectSummary> {
        let project = self.project(project_id).await?;
        let mut summary = project.summary.write().await;
        let updated = self
            .deps
            .store
            .refresh_project_review_projection(summary.clone(), outcome)
            .await?;
        let changed = summary.review_status != updated.review_status
            || summary.current_reviewer_agent_ids != updated.current_reviewer_agent_ids
            || summary.next_review_at != updated.next_review_at
            || summary.review_last_error != updated.review_last_error
            || summary.auto_review_enabled != updated.auto_review_enabled
            || summary.max_concurrent_reviews != updated.max_concurrent_reviews
            || summary.last_review_finished_at != updated.last_review_finished_at;
        *summary = updated.clone();
        if changed {
            self.events
                .publish(MaiProductEventKind::ProjectUpdated {
                    project: updated.clone(),
                })
                .await;
        }
        Ok(updated)
    }

    #[cfg(test)]
    pub(super) async fn set_project_review_state(
        &self,
        project_id: ProjectId,
        status: ProjectReviewStatus,
        update: ReviewStateUpdate,
    ) -> Result<ProjectSummary> {
        projects::review::state::set_project_review_state(self, project_id, status, update).await
    }

    pub(super) async fn delete_project_workspace(&self, project_id: ProjectId) -> Result<()> {
        self.workspace_manager
            .delete_project_workspace(project_id)
            .await?;
        projects::workspace::docker_reconcile::delete_project_volumes(&self.deps.docker, project_id)
            .await
    }
}
