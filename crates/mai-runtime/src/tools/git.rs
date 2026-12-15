use std::collections::BTreeMap;

use any_agent::binding::{CallContext, OpaquePayload, ToolError, ToolOutput};
use any_agent::context::ContextContent;
use any_agent::tool::opaque::{Registration, RuntimeTool};
use any_agent::{Tool, ToolDefinition};
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use mai_docker::project_agent_workspace_volume;
#[cfg(test)]
use mai_protocol::AgentId;
use mai_protocol::ProjectId;
#[cfg(test)]
use mai_protocol::ProjectSummary;
#[cfg(test)]
use mai_workspace_git::GIT_TOKEN_ENV;
#[cfg(test)]
use mai_workspace_git::{GitCommand, GitCommandOutput};
use mai_workspace_git::{
    GitCredential, GitCredentialProvider, GitCredentialRequest, GitError, GitExecutor, GitNetwork,
    GitOutput, GitPolicy, GitRunner, GitWorkspaceConfig,
};
use mai_workspace_git::{
    branch, commit, diff, fetch, push, status, sync_default_branch, workspace_info,
};
use serde_json::json;
#[cfg(test)]
use tokio::process::Command;

use crate::github::github_clone_url;
use crate::projects;
use crate::state::AgentRecord;
use crate::tools::git_execution::MaiGitExecutionBackend;
use crate::{AgentRuntime, Result, RuntimeError};

#[cfg(test)]
pub(crate) struct GitToolContext<'a> {
    pub(crate) backend: GitToolBackend<'a>,
    pub(crate) agent_id: AgentId,
    pub(crate) project: ProjectSummary,
    pub(crate) token: Option<String>,
}

#[cfg(test)]
pub(crate) enum GitToolBackend<'a> {
    Host {
        git_binary: &'a str,
        projects_root: &'a std::path::Path,
    },
}

/// Mai 工作区、凭据与环境租约组成的 Git 宿主绑定。
pub(crate) struct NativeGitToolRuntime {
    config: GitWorkspaceConfig,
    backend: Arc<MaiGitExecutionBackend>,
    credential_provider: Arc<MaiGitCredentialProvider>,
}

impl NativeGitToolRuntime {
    pub(crate) fn registrations(
        &self,
        workspace: crate::turn::workspace_registrations::MaiWorkspaceAccess,
        summary: &mai_protocol::AgentSummary,
    ) -> Result<Vec<Registration>> {
        git_tools(&self.config, &self.backend, &self.credential_provider)
            .into_iter()
            .filter(|(definition, _)| {
                (!workspace.is_readonly() && summary.review_run_id.is_none())
                    || matches!(
                        definition.name(),
                        status::NAME | diff::NAME | workspace_info::NAME
                    )
            })
            .map(|(definition, tool)| {
                let name = definition.name();
                let programmatic = matches!(name, status::NAME | diff::NAME | workspace_info::NAME);
                Registration::prepare(name.to_owned(), definition, programmatic)
                    .map(|prepared| {
                        prepared
                            .attach(tool)
                            .with_authorization(workspace.authorization())
                            .with_exposure(any_agent::tool::opaque::ToolExposure::Program {
                                parallel: programmatic,
                            })
                            .with_presentation_contract(
                                any_agent::model::ToolPresentationContract::new("mai.git@1"),
                            )
                    })
                    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
            })
            .collect()
    }
}

fn git_tools<E, P>(
    config: &GitWorkspaceConfig,
    backend: &Arc<E>,
    provider: &Arc<P>,
) -> [(ToolDefinition, RuntimeTool); 8]
where
    E: GitExecutor + 'static,
    P: GitCredentialProvider + 'static,
{
    let runner = || GitRunner::new(config.clone(), Arc::clone(backend));
    let network = || GitNetwork::new(runner(), Arc::clone(provider));
    [
        bind_git(status::GitStatus::new(runner(), status::definition())),
        bind_git(diff::GitDiff::new(runner(), diff::definition())),
        bind_git(branch::GitBranch::new(runner(), branch::definition())),
        bind_git(fetch::GitFetch::new(network(), fetch::definition())),
        bind_git(commit::GitCommit::new(runner(), commit::definition())),
        bind_git(push::GitPush::new(network(), push::definition())),
        bind_git(workspace_info::GitWorkspaceInfo::new(
            config.clone(),
            workspace_info::definition(),
        )),
        bind_git(sync_default_branch::GitSyncDefaultBranch::new(
            network(),
            sync_default_branch::definition(),
        )),
    ]
}

fn bind_git<T>(tool: T) -> (ToolDefinition, RuntimeTool)
where
    T: Tool<Input = String, Context = (), Output = GitOutput, Error = GitError> + 'static,
{
    (
        tool.definition().clone(),
        RuntimeTool::new(GitInvocation(tool)),
    )
}

struct GitInvocation<T>(T);

impl<T> Tool for GitInvocation<T>
where
    T: Tool<Input = String, Context = (), Output = GitOutput, Error = GitError>,
{
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    fn definition(&self) -> &ToolDefinition {
        self.0.definition()
    }

    async fn execute(
        &self,
        input: OpaquePayload,
        call: CallContext,
    ) -> std::result::Result<ToolOutput, ToolError> {
        if input.format() != "application/json" || input.version() != 1 {
            return Err(ToolError::new(RuntimeError::InvalidInput(
                "unsupported Git argument encoding".to_string(),
            )));
        }
        if call.cancellation.is_cancelled() {
            return Err(ToolError::new(any_agent::ThreadError::Cancelled));
        }
        match self.0.execute(input.content().to_owned(), ()).await {
            Ok(output) => Ok(project_git_output(&output)),
            Err(error) => Err(match error.observed() {
                Some(output) => ToolError::operation(error, project_git_output(&output)),
                None => ToolError::new(error),
            }),
        }
    }
}

fn project_git_output(output: &GitOutput) -> ToolOutput {
    let text = output.data().to_string();
    let mut boundary = text.len().min(12 * 1024);
    while !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let preview = if boundary < text.len() {
        format!(
            "{}\n[Git preview omitted {} bytes; full result retained in history.]",
            &text[..boundary],
            text.len() - boundary
        )
    } else {
        text
    };
    ToolOutput::from_data(
        output.data().clone(),
        vec![ContextContent::Text {
            text: preview.into(),
        }],
    )
}

pub(crate) async fn native_git_tool_runtime(
    runtime: Arc<AgentRuntime>,
    agent: &AgentRecord,
    lease: Arc<mai_references::AgentEnvironmentLease>,
) -> Result<Option<NativeGitToolRuntime>> {
    let summary = agent.summary.read().await.clone();
    let Some(project_id) = summary.project_id else {
        return Ok(None);
    };
    let project = runtime.project(project_id).await?;
    let project_summary = project.summary.read().await.clone();
    let workspace_volume =
        project_agent_workspace_volume(&project_id.to_string(), &summary.id.to_string());
    // Git 工具与命令/文件工具一样冻结本 Thread 的环境 generation：装配时取一次租约，
    // 运行前确认它仍然有效，运行中被撤销则清理本次 sidecar（见 `git_execution`）。
    let mut workspace_info = BTreeMap::new();
    workspace_info.insert("project_id".to_string(), json!(project_id));
    workspace_info.insert("workspace_volume".to_string(), json!(workspace_volume));
    let remote_url = github_clone_url(&project_summary.owner, &project_summary.repo);
    let config = GitWorkspaceConfig {
        worktree: std::path::PathBuf::from(projects::workspace::AGENT_WORKSPACE_REPO_PATH),
        git_binary: std::path::PathBuf::from("git"),
        policy: GitPolicy::new(project_summary.branch),
        native_credentials: false,
        default_push_branch: Some(format!("mai-agent/{}", summary.id)),
        remote_url: Some(remote_url),
        workspace_info,
    };
    let backend = Arc::new(MaiGitExecutionBackend::new(
        runtime.deps.docker.clone(),
        runtime.sidecar_image.clone(),
        workspace_volume,
        projects::workspace::AGENT_WORKSPACE_REPO_PATH,
        summary.id,
        lease,
    ));
    let credential_provider = Arc::new(MaiGitCredentialProvider::Project {
        runtime,
        project_id,
    });
    Ok(Some(NativeGitToolRuntime {
        config,
        backend,
        credential_provider,
    }))
}

#[cfg(test)]
fn git_workspace_config(context: &GitToolContext<'_>) -> GitWorkspaceConfig {
    let mut workspace_info = BTreeMap::new();
    workspace_info.insert("project_id".to_string(), json!(context.project.id));
    let GitToolBackend::Host {
        git_binary,
        projects_root,
    } = &context.backend;
    let repo_cache =
        projects::workspace::project_repo_cache_path(projects_root, context.project.id);
    let clone =
        projects::workspace::agent_clone_path(projects_root, context.project.id, context.agent_id);
    workspace_info.insert("repo_cache".to_string(), json!(repo_cache));
    GitWorkspaceConfig {
        worktree: clone,
        git_binary: std::path::PathBuf::from(git_binary),
        policy: GitPolicy::new(context.project.branch.clone()),
        native_credentials: false,
        default_push_branch: Some(format!("mai-agent/{}", context.agent_id)),
        remote_url: Some(github_clone_url(
            &context.project.owner,
            &context.project.repo,
        )),
        workspace_info,
    }
}

#[derive(Clone)]
pub(crate) enum MaiGitCredentialProvider {
    #[cfg(test)]
    Static { token: Option<String> },
    Project {
        runtime: Arc<AgentRuntime>,
        project_id: ProjectId,
    },
}

impl fmt::Debug for MaiGitCredentialProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(test)]
            Self::Static { token } => f
                .debug_struct("MaiGitCredentialProvider::Static")
                .field(
                    "has_token",
                    &token.as_ref().is_some_and(|value| !value.trim().is_empty()),
                )
                .finish(),
            Self::Project { project_id, .. } => f
                .debug_struct("MaiGitCredentialProvider::Project")
                .field("project_id", project_id)
                .finish(),
        }
    }
}

impl GitCredentialProvider for MaiGitCredentialProvider {
    type Error = RuntimeError;

    fn credential(
        &self,
        _request: GitCredentialRequest,
    ) -> impl Future<Output = Result<Option<GitCredential>>> + Send {
        let provider = self.clone();
        async move {
            let token = match provider {
                #[cfg(test)]
                MaiGitCredentialProvider::Static { token } => token,
                MaiGitCredentialProvider::Project {
                    runtime,
                    project_id,
                } => runtime.project_git_token(project_id).await?,
            };
            Ok(token
                .filter(|token| !token.trim().is_empty())
                .map(GitCredential::new))
        }
    }
}

#[cfg(test)]
struct ProjectGitExecutionBackend;

#[cfg(test)]
impl fmt::Debug for ProjectGitExecutionBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProjectGitExecutionBackend::Host")
    }
}

#[cfg(test)]
impl GitExecutor for ProjectGitExecutionBackend {
    type Error = RuntimeError;

    async fn run(&self, request: GitCommand) -> Result<GitCommandOutput> {
        run_host_git_request(request).await
    }
}

#[cfg(test)]
async fn run_host_git_request(request: GitCommand) -> Result<GitCommandOutput> {
    let mut command = Command::new(&request.program);
    command.current_dir(&request.cwd).args(&request.args);
    apply_host_git_safety_environment(&mut command, &request.cwd);
    command.envs(&request.env);
    let output = match request.timeout {
        Some(timeout) => tokio::time::timeout(timeout, command.output())
            .await
            .map_err(|_| RuntimeError::InvalidInput("git command timed out".to_string()))?,
        None => command.output().await,
    }?;
    Ok(GitCommandOutput {
        status: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    })
}

#[cfg(test)]
fn apply_host_git_safety_environment(command: &mut Command, cwd: &std::path::Path) {
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "3")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "/dev/null")
        .env("GIT_CONFIG_KEY_1", "safe.directory")
        .env("GIT_CONFIG_VALUE_1", cwd)
        .env("GIT_CONFIG_KEY_2", "credential.helper")
        .env("GIT_CONFIG_VALUE_2", "")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .env_remove(GIT_TOKEN_ENV);
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use chrono::Utc;
    use mai_protocol::{ProjectCloneStatus, ProjectStatus, ProjectSummary};
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::*;
    use crate::projects::workspace;

    async fn execute_git_tool(
        context: GitToolContext<'_>,
        name: &str,
        arguments: Value,
    ) -> Result<ToolOutput> {
        let config = git_workspace_config(&context);
        if !config.worktree.exists() {
            return Err(RuntimeError::InvalidInput(
                "project git workspace is not available".to_string(),
            ));
        }
        let tools = git_tools(
            &config,
            &Arc::new(ProjectGitExecutionBackend),
            &Arc::new(MaiGitCredentialProvider::Static {
                token: context.token,
            }),
        );
        let (_, tool) = tools
            .into_iter()
            .find(|(definition, _)| definition.name() == name)
            .expect("git tool registered");
        let input = OpaquePayload::new("application/json", 1, arguments.to_string())
            .expect("JSON arguments");
        let call = CallContext {
            grant: Default::default(),
            context: Default::default(),
            model_projection: None,
            tasks: None,
            thread_id: "test-thread".to_string(),
            turn_id: "test-turn".to_string(),
            call_id: "test-call".to_string(),
            cancellation: tokio_util::sync::CancellationToken::new(),
            extensions: Default::default(),
            catalog: Arc::from([]),
            extension_sequence: 0,
            history_fence: 0,
        };
        tool.execute(input, call)
            .await
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
    }

    fn output_text(output: &ToolOutput) -> String {
        output.data().expect("git output data").to_string()
    }

    #[tokio::test]
    async fn git_status_runs_inside_agent_clone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: None,
            },
            status::NAME,
            json!({}),
        )
        .await
        .expect("execute git status");

        assert_eq!(
            read_git_log(dir.path()),
            format!("{}|status --short --branch\n", clone_path.to_string_lossy())
        );
    }

    #[tokio::test]
    async fn git_workspace_info_returns_clone_oriented_payload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        let execution = execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: None,
            },
            workspace_info::NAME,
            json!({}),
        )
        .await
        .expect("execute info");

        let payload: Value = serde_json::from_str(&output_text(&execution)).expect("json payload");
        assert_eq!(payload["metadata"]["project_id"], json!(project_id));
        assert_eq!(
            payload["metadata"]["repo_cache"],
            json!(workspace::paths::project_repo_cache_path(
                dir.path(),
                project_id
            ))
        );
        assert_eq!(payload["clone"], json!(clone_path));
    }

    #[tokio::test]
    async fn git_workspace_info_matches_clone_payload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        let execution = execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: None,
            },
            workspace_info::NAME,
            json!({}),
        )
        .await
        .expect("execute workspace info");

        let payload: Value = serde_json::from_str(&output_text(&execution)).expect("json payload");
        assert_eq!(payload["clone"], json!(clone_path));
    }

    #[tokio::test]
    async fn git_diff_rejects_unsafe_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        let err = execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: None,
            },
            diff::NAME,
            json!({ "path": "../secret" }),
        )
        .await
        .expect_err("unsafe path rejected");

        assert!(err.to_string().contains("unsafe git path"));
        assert_eq!(read_git_log(dir.path()), "");
    }

    #[tokio::test]
    async fn git_branch_rejects_unsafe_branch_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        let err = execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: None,
            },
            branch::NAME,
            json!({ "action": "create", "name": "../escape" }),
        )
        .await
        .expect_err("unsafe branch rejected");

        assert!(err.to_string().contains("unsafe git branch"));
        assert_eq!(read_git_log(dir.path()), "");
    }

    #[tokio::test]
    async fn git_fetch_rejects_non_origin_remote() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        let err = execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: Some("secret-token".to_string()),
            },
            fetch::NAME,
            json!({ "remote": "upstream" }),
        )
        .await
        .expect_err("non-origin remote rejected");

        assert!(err.to_string().contains("unsupported git remote"));
        assert_eq!(read_git_log(dir.path()), "");
    }

    #[tokio::test]
    async fn git_fetch_allows_pull_request_refspec_destination() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: Some("secret-token".to_string()),
            },
            fetch::NAME,
            json!({ "refspec": "pull/679/head:refs/pull/679/head" }),
        )
        .await
        .expect("fetch pull request refspec");

        assert_eq!(
            read_git_log(dir.path()),
            format!(
                "{}|fetch --prune origin pull/679/head:refs/pull/679/head\n",
                clone_path.to_string_lossy()
            )
        );
    }

    #[tokio::test]
    async fn git_commit_and_push_disable_hooks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path(dir.path());
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: None,
            },
            commit::NAME,
            json!({ "message": "save work" }),
        )
        .await
        .expect("commit");
        execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: Some("secret-token".to_string()),
            },
            push::NAME,
            json!({}),
        )
        .await
        .expect("push");

        let git_log = read_git_log(dir.path());
        assert!(git_log.contains("commit --no-verify -m save work"));
        assert!(git_log.contains(&format!(
            "push --no-verify origin HEAD:refs/heads/mai-agent/{agent_id}"
        )));
    }

    #[tokio::test]
    async fn git_sync_default_branch_refuses_dirty_clone_by_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path_with_status(dir.path(), " M README.md\n");
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");
        std::fs::create_dir_all(workspace::project_repo_cache_path(dir.path(), project_id))
            .expect("repo cache");

        let err = execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: Some("secret-token".to_string()),
            },
            sync_default_branch::NAME,
            json!({}),
        )
        .await
        .expect_err("dirty sync rejected");

        assert!(err.to_string().contains("uncommitted changes"));
    }

    #[tokio::test]
    async fn git_sync_default_branch_accepts_camel_case_input() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = fake_git_path_with_status(dir.path(), " M README.md\n");
        let project_id = uuid::Uuid::new_v4();
        let agent_id = uuid::Uuid::new_v4();
        let clone_path = workspace::agent_clone_path(dir.path(), project_id, agent_id);
        std::fs::create_dir_all(&clone_path).expect("clone");

        let execution = execute_git_tool(
            GitToolContext {
                backend: GitToolBackend::Host {
                    git_binary: &git,
                    projects_root: dir.path(),
                },
                agent_id,
                project: test_project(project_id, agent_id),
                token: Some("secret-token".to_string()),
            },
            sync_default_branch::NAME,
            json!({ "preserveChanges": true }),
        )
        .await
        .expect("sync default branch");

        let payload: Value = serde_json::from_str(&output_text(&execution)).expect("sync payload");
        assert_eq!(payload["preservedChanges"], json!(true));
        let git_log = read_git_log(dir.path());
        assert!(git_log.contains("stash push -u -m pl-core sync default branch"));
        assert!(git_log.contains("stash pop"));
    }

    fn test_project(project_id: uuid::Uuid, agent_id: uuid::Uuid) -> ProjectSummary {
        let timestamp = Utc::now();
        ProjectSummary {
            id: project_id,
            name: "owner/repo".to_string(),
            status: ProjectStatus::Ready,
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            repository_full_name: "owner/repo".to_string(),
            git_account_id: Some("account-1".to_string()),
            repository_id: 1,
            installation_id: 2,
            installation_account: "owner".to_string(),
            branch: "main".to_string(),
            docker_image: "image".to_string(),
            clone_status: ProjectCloneStatus::Ready,
            maintainer_agent_id: agent_id,
            created_at: timestamp,
            updated_at: timestamp,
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

    fn fake_git_path(root: &Path) -> String {
        fake_git_path_with_status(root, "")
    }

    fn fake_git_path_with_status(root: &Path, status_output: &str) -> String {
        let path = root.join("fake-git.sh");
        let log_path = git_log_path(root);
        let script = format!(
            r#"#!/bin/sh
LOG={}
if [ "$1" = "status" ] && [ "$2" = "--porcelain" ]; then
  printf '{}'
  exit 0
fi
printf '%s|%s\n' "$PWD" "$*" >> "$LOG"
exit 0
"#,
            shell_quote(&log_path),
            status_output.replace('\'', "'\\''")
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
