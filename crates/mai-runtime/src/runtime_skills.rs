use pl_tool::skill::{FrozenSkillCatalog, SkillSourceKind};
use std::collections::BTreeMap;

use super::*;

impl AgentRuntime {
    pub(super) async fn set_agent_resource_state(
        &self,
        agent: &Arc<AgentRecord>,
        state: AgentResourceState,
        error: Option<String>,
    ) -> Result<()> {
        {
            let mut summary = agent.summary.write().await;
            summary.resource = AgentResourceSnapshot { state, error };
            summary.updated_at = now();
        }
        self.persist_agent(agent).await?;
        if agent.is_registered() {
            let summary = agent.summary.read().await.clone();
            self.events
                .publish(MaiProductEventKind::AgentUpdated { agent: summary })
                .await;
        }
        Ok(())
    }

    pub(super) async fn persist_agent(&self, agent: &AgentRecord) -> Result<()> {
        let summary = agent.summary.read().await.clone();
        self.deps
            .store
            .save_agent(&summary, agent.system_prompt.as_deref())
            .await?;
        Ok(())
    }

    pub(super) async fn task(&self, task_id: TaskId) -> Result<Arc<TaskRecord>> {
        tasks::task(&self.state, task_id).await
    }

    pub(super) async fn project(&self, project_id: ProjectId) -> Result<Arc<ProjectRecord>> {
        projects::service::project(&self.state, project_id).await
    }

    pub(super) async fn project_skill_lock(&self, project_id: ProjectId) -> Arc<RwLock<()>> {
        self.state
            .project_skill_locks
            .write()
            .await
            .entry(project_id)
            .or_insert_with(|| Arc::new(RwLock::new(())))
            .clone()
    }

    pub(super) async fn project_auto_reviewer_agents(
        &self,
        project_id: ProjectId,
    ) -> Vec<AgentSummary> {
        projects::service::project_auto_reviewer_agents(&self.state, project_id).await
    }

    pub(super) async fn project_skills_from_cache(
        &self,
        project_id: ProjectId,
    ) -> Result<SkillsListResponse> {
        let lock = self.project_skill_lock(project_id).await;
        let policy = self.mai_config.read().await.skills.clone();
        projects::skills::list_from_cache(
            &self.deps.store,
            &self.cache_root,
            &lock,
            project_id,
            &policy,
        )
        .await
    }

    /// 普通项目的读锁只覆盖快照复制，不阻塞此 Thread 生命周期内的项目刷新。
    pub(super) async fn snapshot_project_skills(
        &self,
        project_id: ProjectId,
    ) -> Result<tempfile::TempDir> {
        let guard = self.project_skill_lock(project_id).await.read_owned().await;
        let cache = projects::skills::cache_dir(&self.cache_root, project_id);
        let parent = self.cache_root.join("thread-skill-snapshots");
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            std::fs::create_dir_all(&parent)?;
            let snapshot = tempfile::tempdir_in(parent)?;
            projects::skills::snapshot_cache_dir(&cache, snapshot.path())?;
            Ok(snapshot)
        })
        .await
        .map_err(|error| RuntimeError::Io(std::io::Error::other(error)))?
    }

    pub(super) async fn sync_agent_skills_to_container(
        &self,
        container_id: &str,
        catalog: &FrozenSkillCatalog,
    ) -> Result<BTreeMap<PathBuf, PathBuf>> {
        let mounts = catalog
            .snapshot()
            .skills
            .iter()
            .filter_map(|skill| {
                let scope = match skill.source {
                    SkillSourceKind::Project => SkillScope::Project,
                    SkillSourceKind::System => SkillScope::System,
                    SkillSourceKind::External | SkillSourceKind::User => return None,
                };
                Some((
                    skill.path.clone(),
                    instructions::container_skill_dir(scope, &skill.name),
                ))
            })
            .collect::<BTreeMap<_, _>>();

        let cleanup = self
            .deps
            .docker
            .exec_shell(
                container_id,
                &container_skills_cleanup_command(),
                Some("/"),
                Some(10),
            )
            .await
            .map_err(|err| {
                RuntimeError::InvalidInput(format!(
                    "failed to sync skills into agent container: {err}"
                ))
            })?;
        if cleanup.status != 0 {
            let message = preview(
                format!("{}\n{}", cleanup.stderr, cleanup.stdout).trim(),
                500,
            );
            return Err(RuntimeError::InvalidInput(format!(
                "failed to sync skills into agent container: {message}"
            )));
        }

        for (skill_dir, container_dir) in &mounts {
            self.deps
                .docker
                .copy_to_container(container_id, skill_dir, &container_dir.to_string_lossy())
                .await
                .map_err(|err| {
                    RuntimeError::InvalidInput(format!(
                        "failed to sync skills into agent container: {err}"
                    ))
                })?;
        }
        Ok(mounts)
    }

    pub(super) async fn refresh_project_skills_from_project_sidecar_if_ready(
        &self,
        project_id: ProjectId,
    ) -> Result<()> {
        let project = self.project(project_id).await?;
        let summary = project.summary.read().await.clone();
        if summary.status != ProjectStatus::Ready
            || summary.clone_status != ProjectCloneStatus::Ready
        {
            return Ok(());
        }
        self.refresh_project_skill_cache_from_project_repository(project_id)
            .await
    }

    pub(super) fn project_skill_cache_dir(&self, project_id: ProjectId) -> PathBuf {
        projects::skills::cache_dir(&self.cache_root, project_id)
    }

    pub(super) async fn refresh_project_skill_cache(
        &self,
        project_id: ProjectId,
        sources: &[ProjectSkillSourceDir],
    ) -> Result<()> {
        let lock = self.project_skill_lock(project_id).await;
        projects::skills::refresh_cache(&self.cache_root, &lock, project_id, sources).await
    }

    pub(super) async fn refresh_project_skill_cache_from_project_repository(
        &self,
        project_id: ProjectId,
    ) -> Result<()> {
        let stage_root = self
            .cache_root
            .join("project-skill-stage")
            .join(project_id.to_string())
            .join(Uuid::new_v4().to_string());
        let result = async {
            let repository_volume = project_cache_volume(&project_id.to_string());
            let sources = self
                .project_skill_sources_from_workspace_volume(
                    project_id,
                    &repository_volume,
                    projects::mcp::PROJECT_WORKSPACE_PATH,
                    &stage_root,
                )
                .await?;
            self.refresh_project_skill_cache(project_id, &sources).await
        }
        .await;
        let _ = std::fs::remove_dir_all(&stage_root);
        result
    }

    pub(super) async fn project_skill_sources_from_workspace_volume(
        &self,
        project_id: ProjectId,
        workspace_volume: &str,
        workspace_root: &str,
        stage_root: &Path,
    ) -> Result<Vec<ProjectSkillSourceDir>> {
        let command = projects::skills::detect_existing_dirs_command(workspace_root);
        let sidecar_name = format!("mai-tool-skill-detect-{project_id}-{}", Uuid::new_v4());
        let output = self
            .deps
            .docker
            .run_sidecar_shell_env(&SidecarParams {
                name: &sidecar_name,
                image: &self.sidecar_image,
                command: &command,
                args: &[],
                cwd: None,
                env: &[],
                workspace_volume: Some(workspace_volume),
                mounts: &[],
                timeout_secs: Some(120),
            })
            .await?;
        if output.status != 0 {
            let message = preview(format!("{}{}", output.stdout, output.stderr).trim(), 500);
            return Err(RuntimeError::InvalidInput(format!(
                "project skill discovery sidecar failed: {message}"
            )));
        }

        let mut sources =
            projects::skills::detected_dirs_from_stdout(workspace_root, &output.stdout)?;
        if sources.is_empty() {
            return Ok(sources);
        }

        std::fs::create_dir_all(stage_root)?;
        let repository_stage = stage_root.join("repository");
        let _ = std::fs::remove_dir_all(&repository_stage);
        let relative_paths = sources
            .iter()
            .map(|source| source.relative_path.clone())
            .collect::<Vec<_>>();
        let export_name = format!("mai-tool-skill-export-{project_id}-{}", Uuid::new_v4());
        self.deps
            .docker
            .export_workspace_paths(&WorkspaceExportRequest {
                name: &export_name,
                image: &self.sidecar_image,
                workspace_volume,
                workspace_root,
                relative_paths: &relative_paths,
                host_path: &repository_stage,
            })
            .await
            .map_err(|err| {
                RuntimeError::InvalidInput(format!(
                    "failed to export project skill sources from workspace volume: {err}"
                ))
            })?;
        for source in &mut sources {
            source.host_path = Some(repository_stage.join(&source.relative_path));
            source.host_repository_root = Some(repository_stage.clone());
        }
        Ok(sources)
    }

    pub(super) async fn project_instruction_sources_from_workspace_volume(
        &self,
        project_id: ProjectId,
        workspace_volume: &str,
        workspace_root: &str,
        stage_root: &Path,
    ) -> Result<Vec<ProjectInstructionSourceFile>> {
        let command = projects::instructions::detect_existing_files_command(workspace_root);
        let sidecar_name = format!(
            "mai-tool-instruction-detect-{project_id}-{}",
            Uuid::new_v4()
        );
        let output = self
            .deps
            .docker
            .run_sidecar_shell_env(&SidecarParams {
                name: &sidecar_name,
                image: &self.sidecar_image,
                command: &command,
                args: &[],
                cwd: None,
                env: &[],
                workspace_volume: Some(workspace_volume),
                mounts: &[],
                timeout_secs: Some(120),
            })
            .await?;
        if output.status != 0 {
            let message = preview(format!("{}{}", output.stdout, output.stderr).trim(), 500);
            return Err(RuntimeError::InvalidInput(format!(
                "project instruction discovery sidecar failed: {message}"
            )));
        }

        let mut sources =
            projects::instructions::detected_files_from_stdout(workspace_root, &output.stdout)?;
        if sources.is_empty() {
            return Ok(sources);
        }

        std::fs::create_dir_all(stage_root)?;
        for source in &mut sources {
            let target = stage_root.join(&source.file_name);
            let copy_name = format!("mai-tool-instruction-copy-{project_id}-{}", Uuid::new_v4());
            self.deps
                .docker
                .copy_from_workspace_volume_to_file(
                    &copy_name,
                    &self.sidecar_image,
                    workspace_volume,
                    &source.container_path,
                    &target,
                )
                .await
                .map_err(|err| {
                    RuntimeError::InvalidInput(format!(
                        "failed to copy project instruction source from workspace volume: {err}"
                    ))
                })?;
            source.host_path = Some(target);
        }
        Ok(sources)
    }
}

fn container_skills_cleanup_command() -> String {
    let root = shell_quote_word(CONTAINER_SKILLS_ROOT);
    format!("mkdir -p -- {root} && find {root} -mindepth 1 -maxdepth 1 -exec rm -rf -- {{}} +",)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use mai_protocol::{SkillScope, SkillsConfigRequest};
    use pl_tool::skill::{SKILL_FILE_NAME, SkillLoadInvocation};
    use pretty_assertions::assert_eq;
    use tokio_util::sync::CancellationToken;

    use super::container_skills_cleanup_command;
    use crate::config::MaiSkillsConfig;
    use crate::projects::skills;
    use crate::skills::SkillCatalogService;

    #[test]
    fn skill_cleanup_preserves_container_root() {
        let command = container_skills_cleanup_command();
        assert!(command.starts_with("mkdir -p -- /tmp/.mai-team/skills && find "));
        assert!(command.contains("-mindepth 1 -maxdepth 1"));
        assert!(command.contains("-exec rm -rf -- {} +"));
        assert!(!command.starts_with("rm -rf /tmp/.mai-team/skills"));
    }

    #[tokio::test]
    async fn refreshed_project_cache_cannot_change_a_frozen_threads_content() {
        let shared_cache = tempfile::tempdir().unwrap();
        let thread_snapshot = tempfile::tempdir().unwrap();
        let source = shared_cache.path().join("agents/project-guide");
        let support = "references/guide.md";
        fs::create_dir_all(source.join("references")).unwrap();
        let original = "---\nname: project-guide\ndescription: 项目指南\n---\n旧版正文\n";
        fs::write(source.join(SKILL_FILE_NAME), original).unwrap();
        fs::write(source.join(support), "旧版参考").unwrap();
        skills::snapshot_cache_dir(shared_cache.path(), thread_snapshot.path()).unwrap();
        let catalog = SkillCatalogService::with_roots(skills::roots(thread_snapshot.path()))
            .discover(
                &SkillsConfigRequest { disabled: vec![] },
                &MaiSkillsConfig::default(),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        fs::remove_dir_all(&source).unwrap();
        fs::create_dir_all(source.join("references")).unwrap();
        fs::write(
            source.join(SKILL_FILE_NAME),
            original.replace("旧版", "新版"),
        )
        .unwrap();
        fs::write(source.join(support), "新版参考").unwrap();
        let entry = catalog
            .load(
                "project-guide",
                SkillLoadInvocation::Model,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let reference = catalog
            .read_resource(
                "project-guide",
                support,
                SkillLoadInvocation::Model,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            (
                skills::roots(thread_snapshot.path()),
                entry.content,
                reference
            ),
            (
                vec![(thread_snapshot.path().join("agents"), SkillScope::Project)],
                original.to_owned(),
                "旧版参考".to_owned(),
            )
        );
    }
}

/// Review Context 晚于 Thread 装配，首帧也必须使用同一 Run 的独立目录。
pub(crate) fn review_run_skills_cache_dir(cache_root: &Path, run_id: Uuid) -> PathBuf {
    cache_root
        .join(projects::review::context::PROJECT_REVIEW_CONTEXT_CACHE_DIR)
        .join(run_id.to_string())
        .join("skills")
}
