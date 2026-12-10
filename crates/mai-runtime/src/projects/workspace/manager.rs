use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(test)]
use mai_docker::project_agent_workspace_volume;
use mai_protocol::{AgentId, AgentSummary, ProjectId, ProjectSummary};

use super::delete_project_workspace;
#[cfg(test)]
use super::git_plain;
#[cfg(test)]
use super::git_with_token;
use super::lease::ProjectWorkspaceLocks;
use super::reconcile::{WorkspaceReconcileReport, reconcile_project_workspaces};
use crate::Result;
#[cfg(test)]
use crate::RuntimeError;
#[cfg(test)]
use crate::github::github_clone_url;
use crate::projects::workspace::paths::agent_clone_path;
#[cfg(test)]
use crate::projects::workspace::paths::{project_paths, project_repo_cache_path, project_tmp_path};

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepoCacheHandle {
    pub(crate) project_id: ProjectId,
    pub(crate) path: PathBuf,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepoSyncReport {
    pub(crate) cache: RepoCacheHandle,
}

pub(crate) const AGENT_WORKSPACE_REPO_PATH: &str = "/workspace/repo";

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentWorkspaceHandle {
    pub(crate) project_id: ProjectId,
    pub(crate) agent_id: AgentId,
    pub(crate) volume: String,
    pub(crate) repo_path: String,
    pub(crate) branch: String,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CloneSeed {
    DefaultBranch,
    AgentBranch {
        branch: String,
    },
    ParentHead {
        parent_agent_id: AgentId,
    },
    ParentSnapshot {
        parent_agent_id: AgentId,
        include_uncommitted: bool,
    },
    PullRequest {
        pr_number: u64,
        head_ref: String,
    },
}

/// 管理项目仓库缓存、agent workspace 准备、清理和启动时 reconcile。
///
/// 实现方必须保证 GitHub token 只在受控执行边界内使用，序列化同一项目的
/// workspace 变更，并返回不包含 secret 的 workspace handle。
pub(crate) trait ProjectWorkspaceManager: Send + Sync {
    #[cfg(test)]
    fn ensure_repo_cache(
        &self,
        project: &ProjectSummary,
        token: &str,
    ) -> impl std::future::Future<Output = Result<RepoCacheHandle>> + Send;

    #[cfg(test)]
    fn sync_repo_cache(
        &self,
        project: &ProjectSummary,
        token: &str,
    ) -> impl std::future::Future<Output = Result<RepoSyncReport>> + Send;

    #[cfg(test)]
    fn prepare_agent_workspace(
        &self,
        project: &ProjectSummary,
        agent_id: AgentId,
        seed: CloneSeed,
    ) -> impl std::future::Future<Output = Result<AgentWorkspaceHandle>> + Send;

    fn cleanup_agent_workspace(
        &self,
        project_id: ProjectId,
        agent_id: AgentId,
    ) -> impl std::future::Future<Output = Result<()>> + Send;

    fn delete_project_workspace(
        &self,
        project_id: ProjectId,
    ) -> impl std::future::Future<Output = Result<()>> + Send;

    fn reconcile(
        &self,
        live_projects: &[ProjectSummary],
        live_agents: &[AgentSummary],
    ) -> impl std::future::Future<Output = Result<WorkspaceReconcileReport>> + Send;
}

#[derive(Clone)]
pub(crate) struct LocalProjectWorkspaceManager {
    #[cfg(test)]
    git_binary: String,
    projects_root: PathBuf,
    locks: Arc<ProjectWorkspaceLocks>,
}

impl LocalProjectWorkspaceManager {
    pub(crate) fn new(_git_binary: String, projects_root: PathBuf) -> Self {
        Self {
            #[cfg(test)]
            git_binary: _git_binary,
            projects_root,
            locks: Arc::new(ProjectWorkspaceLocks::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn repo_cache_path(&self, project_id: ProjectId) -> PathBuf {
        project_repo_cache_path(&self.projects_root, project_id)
    }

    #[cfg(test)]
    fn repo_cache_handle(&self, project_id: ProjectId) -> RepoCacheHandle {
        RepoCacheHandle {
            project_id,
            path: self.repo_cache_path(project_id),
        }
    }
}

impl ProjectWorkspaceManager for LocalProjectWorkspaceManager {
    #[cfg(test)]
    async fn ensure_repo_cache(
        &self,
        project: &ProjectSummary,
        token: &str,
    ) -> Result<RepoCacheHandle> {
        let _lease = self.locks.lock(project.id).await;
        if !self.repo_cache_path(project.id).exists() {
            sync_project_repo_cache_unlocked(&self.git_binary, &self.projects_root, project, token)
                .await?;
        }
        Ok(self.repo_cache_handle(project.id))
    }

    #[cfg(test)]
    async fn sync_repo_cache(
        &self,
        project: &ProjectSummary,
        token: &str,
    ) -> Result<RepoSyncReport> {
        let _lease = self.locks.lock(project.id).await;
        let cache =
            sync_project_repo_cache_unlocked(&self.git_binary, &self.projects_root, project, token)
                .await?;
        Ok(RepoSyncReport { cache })
    }

    #[cfg(test)]
    async fn prepare_agent_workspace(
        &self,
        project: &ProjectSummary,
        agent_id: AgentId,
        seed: CloneSeed,
    ) -> Result<AgentWorkspaceHandle> {
        let _lease = self.locks.lock(project.id).await;
        prepare_project_agent_clone_unlocked(
            &self.git_binary,
            &self.projects_root,
            project,
            agent_id,
            seed,
        )
        .await
    }

    async fn cleanup_agent_workspace(
        &self,
        project_id: ProjectId,
        agent_id: AgentId,
    ) -> Result<()> {
        let _lease = self.locks.lock(project_id).await;
        cleanup_project_agent_clone_unlocked(&self.projects_root, project_id, agent_id)
    }

    async fn delete_project_workspace(&self, project_id: ProjectId) -> Result<()> {
        let _lease = self.locks.lock(project_id).await;
        delete_project_workspace(&self.projects_root, project_id)
    }

    async fn reconcile(
        &self,
        live_projects: &[ProjectSummary],
        live_agents: &[AgentSummary],
    ) -> Result<WorkspaceReconcileReport> {
        reconcile_project_workspaces(&self.projects_root, live_projects, live_agents)
    }
}

#[cfg(test)]
pub(crate) async fn sync_project_repo_cache(
    git_binary: &str,
    projects_root: &Path,
    project: &ProjectSummary,
    token: &str,
) -> Result<()> {
    let manager =
        LocalProjectWorkspaceManager::new(git_binary.to_string(), projects_root.to_path_buf());
    manager.sync_repo_cache(project, token).await?;
    Ok(())
}

#[cfg(test)]
async fn sync_project_repo_cache_unlocked(
    git_binary: &str,
    projects_root: &Path,
    project: &ProjectSummary,
    token: &str,
) -> Result<RepoCacheHandle> {
    let paths = project_paths(projects_root, project.id);
    let tmp_path = project_tmp_path(projects_root, project.id);
    let repo_url = github_clone_url(&project.owner, &project.repo);
    std::fs::create_dir_all(&paths.project_dir)?;
    std::fs::create_dir_all(&tmp_path)?;

    if paths.repo_cache_path.exists() {
        git_with_token(
            git_binary,
            &paths.repo_cache_path,
            token,
            ["remote", "set-url", "origin", &repo_url],
        )
        .await?;
        git_with_token(
            git_binary,
            &paths.repo_cache_path,
            token,
            ["fetch", "--prune", "origin"],
        )
        .await?;
        return Ok(RepoCacheHandle {
            project_id: project.id,
            path: paths.repo_cache_path,
        });
    }

    let _ = std::fs::remove_dir_all(&paths.repo_cache_path);
    let repo_cache_path = paths.repo_cache_path.to_string_lossy().into_owned();
    git_with_token(
        git_binary,
        &paths.project_dir,
        token,
        ["clone", "--mirror", "--", &repo_url, &repo_cache_path],
    )
    .await?;
    Ok(RepoCacheHandle {
        project_id: project.id,
        path: paths.repo_cache_path,
    })
}

#[cfg(test)]
pub(crate) async fn prepare_project_agent_clone(
    git_binary: &str,
    projects_root: &Path,
    project: &ProjectSummary,
    agent_id: AgentId,
) -> Result<PathBuf> {
    let manager =
        LocalProjectWorkspaceManager::new(git_binary.to_string(), projects_root.to_path_buf());
    manager
        .prepare_agent_workspace(project, agent_id, CloneSeed::DefaultBranch)
        .await?;
    Ok(agent_clone_path(projects_root, project.id, agent_id))
}

#[cfg(test)]
async fn prepare_project_agent_clone_unlocked(
    git_binary: &str,
    projects_root: &Path,
    project: &ProjectSummary,
    agent_id: AgentId,
    seed: CloneSeed,
) -> Result<AgentWorkspaceHandle> {
    let repo_cache_path = project_repo_cache_path(projects_root, project.id);
    if !repo_cache_path.exists() {
        return Err(RuntimeError::InvalidInput(
            "project repository cache is not ready".to_string(),
        ));
    }

    let clone_path = agent_clone_path(projects_root, project.id, agent_id);
    if clone_path.exists() {
        cleanup_project_agent_clone_unlocked(projects_root, project.id, agent_id)?;
    }
    std::fs::create_dir_all(clone_path.parent().ok_or_else(|| {
        RuntimeError::InvalidInput("project clone path has no parent".to_string())
    })?)?;

    let repo_cache_arg = repo_cache_path.to_string_lossy().into_owned();
    let clone_arg = clone_path.to_string_lossy().into_owned();
    git_plain(
        git_binary,
        projects_root,
        [
            "clone",
            "--local",
            "--no-checkout",
            &repo_cache_arg,
            &clone_arg,
        ],
    )
    .await?;

    let repo_url = github_clone_url(&project.owner, &project.repo);
    git_plain(
        git_binary,
        &clone_path,
        ["remote", "set-url", "origin", &repo_url],
    )
    .await?;

    let (branch, start_point) = clone_checkout_target(project, agent_id, seed)?;
    git_plain(
        git_binary,
        &clone_path,
        ["checkout", "-B", &branch, &start_point],
    )
    .await?;
    Ok(AgentWorkspaceHandle {
        project_id: project.id,
        agent_id,
        volume: project_agent_workspace_volume(&project.id.to_string(), &agent_id.to_string()),
        repo_path: AGENT_WORKSPACE_REPO_PATH.to_string(),
        branch,
    })
}

#[cfg(test)]
fn clone_checkout_target(
    project: &ProjectSummary,
    agent_id: AgentId,
    seed: CloneSeed,
) -> Result<(String, String)> {
    match seed {
        CloneSeed::DefaultBranch => Ok((
            format!("mai-agent/{agent_id}"),
            format!("origin/{}", project.branch),
        )),
        CloneSeed::AgentBranch { branch } => Ok((branch.clone(), format!("origin/{branch}"))),
        CloneSeed::ParentHead { parent_agent_id } => Err(RuntimeError::InvalidInput(format!(
            "clone seed from parent agent {parent_agent_id} is not implemented"
        ))),
        CloneSeed::ParentSnapshot {
            parent_agent_id,
            include_uncommitted,
        } => Err(RuntimeError::InvalidInput(format!(
            "clone seed from parent agent {parent_agent_id} with include_uncommitted={include_uncommitted} is not implemented"
        ))),
        CloneSeed::PullRequest {
            pr_number,
            head_ref,
        } => Err(RuntimeError::InvalidInput(format!(
            "clone seed for pull request #{pr_number} ({head_ref}) is not implemented"
        ))),
    }
}

#[cfg(test)]
pub(crate) async fn cleanup_project_agent_clone(
    projects_root: &Path,
    project_id: ProjectId,
    agent_id: AgentId,
) -> Result<()> {
    let manager = LocalProjectWorkspaceManager::new("git".to_string(), projects_root.to_path_buf());
    manager.cleanup_agent_workspace(project_id, agent_id).await
}

fn cleanup_project_agent_clone_unlocked(
    projects_root: &Path,
    project_id: ProjectId,
    agent_id: AgentId,
) -> Result<()> {
    let clone_path = agent_clone_path(projects_root, project_id, agent_id);
    let _ = std::fs::remove_dir_all(clone_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use chrono::Utc;
    use mai_protocol::{
        AgentResourceSnapshot, AgentResourceState, AgentSummary, ProjectCloneStatus, ProjectStatus,
        ProjectSummary,
    };
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::projects::workspace::paths::{
        agent_clone_path, project_paths, project_repo_cache_path,
    };

    #[tokio::test]
    async fn sync_project_repo_cache_clones_bare_mirror_with_host_token() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, agent_id);

        sync_project_repo_cache(&git, dir.path(), &project, "secret-token")
            .await
            .expect("sync repo cache");

        let paths = project_paths(dir.path(), project_id);
        assert!(paths.repo_cache_path.exists());
        assert!(paths.tmp_dir.exists());

        let git_log = read_git_log(dir.path());
        assert!(git_log.contains("token-present"));
        assert!(!git_log.contains("secret-token"));
        assert!(git_log.contains(&format!(
            "clone --mirror -- https://github.com/owner/repo.git {}",
            paths.repo_cache_path.display()
        )));
    }

    #[tokio::test]
    async fn prepare_project_agent_clone_uses_repo_cache_and_agent_branch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, agent_id);
        std::fs::create_dir_all(project_repo_cache_path(dir.path(), project_id))
            .expect("repo cache");

        let clone_path = prepare_project_agent_clone(&git, dir.path(), &project, agent_id)
            .await
            .expect("prepare clone");

        assert_eq!(
            clone_path,
            agent_clone_path(dir.path(), project_id, agent_id)
        );
        assert!(clone_path.join(".git").exists());

        let git_log = read_git_log(dir.path());
        assert!(git_log.contains(&format!(
            "clone --local --no-checkout {} {}",
            project_repo_cache_path(dir.path(), project_id).display(),
            clone_path.display()
        )));
        assert!(git_log.contains("remote set-url origin https://github.com/owner/repo.git"));
        assert!(git_log.contains(&format!("checkout -B mai-agent/{agent_id} origin/main")));
    }

    #[tokio::test]
    async fn local_workspace_manager_prepares_workspace_handle_from_default_branch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, agent_id);
        std::fs::create_dir_all(project_repo_cache_path(dir.path(), project_id))
            .expect("repo cache");
        let manager = LocalProjectWorkspaceManager::new(git, dir.path().to_path_buf());

        let workspace = manager
            .prepare_agent_workspace(&project, agent_id, CloneSeed::DefaultBranch)
            .await
            .expect("prepare workspace");

        assert_eq!(
            workspace,
            AgentWorkspaceHandle {
                project_id,
                agent_id,
                volume: project_agent_workspace_volume(
                    &project_id.to_string(),
                    &agent_id.to_string()
                ),
                repo_path: AGENT_WORKSPACE_REPO_PATH.to_string(),
                branch: format!("mai-agent/{agent_id}"),
            }
        );
    }

    #[tokio::test]
    async fn local_workspace_manager_ensures_repo_cache_handle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, agent_id);
        let manager = LocalProjectWorkspaceManager::new(git, dir.path().to_path_buf());

        let cache = manager
            .ensure_repo_cache(&project, "secret-token")
            .await
            .expect("ensure cache");

        assert_eq!(
            cache,
            RepoCacheHandle {
                project_id,
                path: manager.repo_cache_path(project_id),
            }
        );
    }

    #[tokio::test]
    async fn local_workspace_manager_supports_named_agent_branch_seed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, agent_id);
        std::fs::create_dir_all(project_repo_cache_path(dir.path(), project_id))
            .expect("repo cache");
        let manager = LocalProjectWorkspaceManager::new(git, dir.path().to_path_buf());

        let workspace = manager
            .prepare_agent_workspace(
                &project,
                agent_id,
                CloneSeed::AgentBranch {
                    branch: "feature/demo".to_string(),
                },
            )
            .await
            .expect("prepare workspace");

        assert_eq!(workspace.branch, "feature/demo");
        assert!(read_git_log(dir.path()).contains("checkout -B feature/demo origin/feature/demo"));
    }

    #[tokio::test]
    async fn local_workspace_manager_rejects_unsupported_clone_seeds_explicitly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let parent_agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, agent_id);
        std::fs::create_dir_all(project_repo_cache_path(dir.path(), project_id))
            .expect("repo cache");
        let manager = LocalProjectWorkspaceManager::new(git, dir.path().to_path_buf());
        let seeds = [
            CloneSeed::ParentHead { parent_agent_id },
            CloneSeed::ParentSnapshot {
                parent_agent_id,
                include_uncommitted: true,
            },
            CloneSeed::PullRequest {
                pr_number: 7,
                head_ref: "refs/pull/7/head".to_string(),
            },
        ];

        let mut errors = Vec::new();
        for seed in seeds {
            let result = manager
                .prepare_agent_workspace(&project, agent_id, seed)
                .await;
            if let Err(err) = result {
                errors.push(err.to_string());
            }
            let _ = manager.cleanup_agent_workspace(project_id, agent_id).await;
        }

        assert_eq!(
            errors,
            vec![
                format!("invalid input: clone seed from parent agent {parent_agent_id} is not implemented"),
                format!(
                    "invalid input: clone seed from parent agent {parent_agent_id} with include_uncommitted=true is not implemented"
                ),
                "invalid input: clone seed for pull request #7 (refs/pull/7/head) is not implemented".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn local_workspace_manager_reconcile_removes_orphan_agent_clones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let live_agent_id = uuid::Uuid::new_v4();
        let orphan_agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, live_agent_id);
        let live_agent = test_agent(live_agent_id, project_id);
        std::fs::create_dir_all(project_repo_cache_path(dir.path(), project_id))
            .expect("repo cache");
        let live_clone = agent_clone_path(dir.path(), project_id, live_agent_id);
        let orphan_clone = agent_clone_path(dir.path(), project_id, orphan_agent_id);
        std::fs::create_dir_all(&live_clone).expect("live clone");
        std::fs::create_dir_all(&orphan_clone).expect("orphan clone");
        let manager = LocalProjectWorkspaceManager::new(git, dir.path().to_path_buf());

        let report = manager
            .reconcile(&[project], &[live_agent])
            .await
            .expect("reconcile");

        assert_eq!(
            report,
            WorkspaceReconcileReport {
                orphan_clones_removed: vec![orphan_agent_id],
                orphan_clone_removal_failed: Vec::new(),
                orphan_project_dirs_archived: Vec::new(),
                legacy_worktree_dirs_archived: Vec::new(),
                invalid_clone_dirs: Vec::new(),
            }
        );
        assert!(live_clone.exists());
        assert!(!orphan_clone.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_workspace_manager_reconcile_keeps_running_when_orphan_clone_removal_fails() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let live_agent_id = uuid::Uuid::new_v4();
        let orphan_agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, live_agent_id);
        let live_agent = test_agent(live_agent_id, project_id);
        let orphan_clone = agent_clone_path(dir.path(), project_id, orphan_agent_id);
        std::fs::create_dir_all(&orphan_clone).expect("orphan clone");
        let clones_dir = project_paths(dir.path(), project_id).clones_dir;
        std::fs::set_permissions(&clones_dir, std::fs::Permissions::from_mode(0o555))
            .expect("readonly clones dir");
        let manager = LocalProjectWorkspaceManager::new(git, dir.path().to_path_buf());

        let result = manager.reconcile(&[project], &[live_agent]).await;

        std::fs::set_permissions(&clones_dir, std::fs::Permissions::from_mode(0o755))
            .expect("restore clones dir permissions");
        let report = result.expect("reconcile");
        assert!(report.orphan_clones_removed.is_empty());
        let orphan_agent_clone = orphan_clone
            .parent()
            .expect("orphan agent clone")
            .to_path_buf();
        assert_eq!(report.orphan_clone_removal_failed, vec![orphan_agent_clone]);
        assert!(orphan_clone.parent().expect("orphan agent clone").exists());
    }

    #[tokio::test]
    async fn local_workspace_manager_reconcile_archives_legacy_worktree_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let project = test_project(project_id, agent_id);
        let mut live_agent = test_agent(agent_id, project_id);
        live_agent.resource.state = AgentResourceState::Deleted;
        let legacy_worktrees = project_paths(dir.path(), project_id)
            .project_dir
            .join("worktrees");
        std::fs::create_dir_all(legacy_worktrees.join(agent_id.to_string()))
            .expect("legacy worktree dir");
        let manager = LocalProjectWorkspaceManager::new(git, dir.path().to_path_buf());

        let report = manager
            .reconcile(&[project], &[live_agent])
            .await
            .expect("reconcile");

        assert_eq!(
            report,
            WorkspaceReconcileReport {
                orphan_clones_removed: Vec::new(),
                orphan_clone_removal_failed: Vec::new(),
                orphan_project_dirs_archived: Vec::new(),
                legacy_worktree_dirs_archived: vec![project_id],
                invalid_clone_dirs: Vec::new(),
            }
        );
        assert!(!legacy_worktrees.exists());
        assert!(
            project_paths(dir.path(), project_id)
                .project_dir
                .join("legacy-worktrees")
                .join(agent_id.to_string())
                .exists()
        );
    }

    #[tokio::test]
    async fn local_workspace_manager_reconcile_archives_orphan_project_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let orphan_project_id = uuid::Uuid::new_v4();
        let orphan_project_dir = project_paths(dir.path(), orphan_project_id).project_dir;
        std::fs::create_dir_all(&orphan_project_dir).expect("orphan project dir");
        std::fs::write(orphan_project_dir.join("state.txt"), "legacy").expect("state");
        let manager = LocalProjectWorkspaceManager::new(git, dir.path().to_path_buf());

        let report = manager.reconcile(&[], &[]).await.expect("reconcile");

        assert_eq!(
            report,
            WorkspaceReconcileReport {
                orphan_clones_removed: Vec::new(),
                orphan_clone_removal_failed: Vec::new(),
                orphan_project_dirs_archived: vec![orphan_project_id],
                legacy_worktree_dirs_archived: Vec::new(),
                invalid_clone_dirs: Vec::new(),
            }
        );
        assert!(!orphan_project_dir.exists());
        assert!(
            dir.path()
                .join("orphaned")
                .join(orphan_project_id.to_string())
                .join("state.txt")
                .exists()
        );
    }

    #[test]
    fn local_workspace_manager_implements_workspace_manager_trait() {
        fn assert_manager<T: ProjectWorkspaceManager>() {}

        assert_manager::<LocalProjectWorkspaceManager>();
    }

    #[tokio::test]
    async fn cleanup_project_agent_clone_removes_only_agent_clone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project_id = uuid::Uuid::new_v4();
        let removed_agent_id = uuid::Uuid::new_v4();
        let kept_agent_id = uuid::Uuid::new_v4();
        let removed = agent_clone_path(dir.path(), project_id, removed_agent_id);
        let kept = agent_clone_path(dir.path(), project_id, kept_agent_id);
        std::fs::create_dir_all(&removed).expect("removed clone");
        std::fs::create_dir_all(&kept).expect("kept clone");

        cleanup_project_agent_clone(dir.path(), project_id, removed_agent_id)
            .await
            .expect("cleanup clone");

        assert!(!removed.exists());
        assert!(kept.exists());
    }

    fn test_project(project_id: uuid::Uuid, agent_id: uuid::Uuid) -> ProjectSummary {
        ProjectSummary {
            id: project_id,
            name: "owner/repo".to_string(),
            status: ProjectStatus::Creating,
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            repository_full_name: "owner/repo".to_string(),
            git_account_id: Some("account-1".to_string()),
            repository_id: 1,
            installation_id: 2,
            installation_account: "owner".to_string(),
            branch: "main".to_string(),
            docker_image: "image".to_string(),
            clone_status: ProjectCloneStatus::Pending,
            maintainer_agent_id: agent_id,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            last_error: None,
            auto_review_enabled: false,
            reviewer_extra_prompt: None,
            review_status: Default::default(),
            current_reviewer_agent_ids: Vec::new(),
            max_concurrent_reviews: Default::default(),
            last_review_started_at: None,
            last_review_finished_at: None,
            next_review_at: None,
            last_review_outcome: None,
            review_last_error: None,
        }
    }

    fn test_agent(agent_id: uuid::Uuid, project_id: uuid::Uuid) -> AgentSummary {
        AgentSummary {
            id: agent_id,
            name: "agent".to_string(),
            task_id: None,
            project_id: Some(project_id),
            parent_id: None,
            role: None,
            profile_id: None,
            workspace: None,
            review_run_id: None,
            resource: AgentResourceSnapshot {
                state: AgentResourceState::Ready,
                error: None,
            },
            runtime: None,
            last_turn: None,
            model: "model".to_string(),
            provider_id: "provider".to_string(),
            provider_name: "provider".to_string(),
            reasoning_effort: None,
            docker_image: "image".to_string(),
            container_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            usage: Default::default(),
        }
    }

    fn fake_git_path(root: &Path) -> String {
        let path = root.join("fake-git.sh");
        let log_path = git_log_path(root);
        let script = format!(
            r#"#!/bin/sh
LOG={}
echo "$*" >> "$LOG"
if [ -n "$PL_GIT_TOKEN" ]; then
  echo "token-present" >> "$LOG"
fi
case "$1" in
  clone)
    last=""
    for arg in "$@"; do
      last="$arg"
    done
    mkdir -p "$last"
    case "$*" in
      *"--no-checkout"*) mkdir -p "$last/.git" ;;
    esac
    ;;
esac
exit 0
"#,
            shell_quote(&log_path)
        );
        std::fs::write(&path, script).expect("fake git");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).expect("chmod");
        }
        path.to_string_lossy().to_string()
    }

    fn read_git_log(root: &Path) -> String {
        std::fs::read_to_string(git_log_path(root)).unwrap_or_default()
    }

    fn git_log_path(root: &Path) -> PathBuf {
        root.join("git.log")
    }

    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }
}
