//! Agent 容器的单 generation 执行绑定，及其命令、归档和文件端口。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mai_docker::{DockerClient, DockerError};
use mai_protocol::ReferenceErrorCode;
use mai_references::{AgentEnvironmentLease, ReferenceError, TrackedTask};
use pl_remote_helper::Executor;
use pl_tool::command::{
    CommandBackend, CommandOutputSizes, CommandOutputTarget, CommandSpawnRequest, ManagedCommand,
};
use pl_tool::workspace::{AgentWorkspace, WorkspaceMutability};
use tokio::sync::oneshot;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::command_capture::{CAPTURE_LIMIT_BYTES, CommandCaptures};
use super::command_process::CommandScope;
use super::container::{ensure_lease_active, normalize_container_path, path_is_within};
use super::workspace_file::{MaiWorkspaceFileBackend, PROJECT_VIEW};
use crate::thread_resources::{MaiResourceStore, thread_resources_root};
use crate::{AgentRuntime, Result, RuntimeError};

pub(crate) use super::command_capture::MaiCommandArchive;

/// 同一 generation 的命令与文件连接，撤销等待包含命令、helper 和 Docker CLI。
#[derive(Debug)]
pub(crate) struct MaiDockerExecutionBinding {
    files: Arc<MaiWorkspaceFileBackend>,
    commands: Arc<MaiCommandBackend>,
    archive: Arc<MaiCommandArchive>,
    stopping: DropGuard,
    owner: TrackedTask<Result<()>>,
}

impl MaiDockerExecutionBinding {
    pub(crate) async fn open(
        runtime: Arc<AgentRuntime>,
        lease: Arc<AgentEnvironmentLease>,
        workspace: &AgentWorkspace,
    ) -> Result<Self> {
        let root = workspace
            .root()
            .to_str()
            .filter(|root| root.starts_with('/'))
            .ok_or_else(|| RuntimeError::InvalidInput("工作区必须是 POSIX 绝对路径".into()))?
            .to_owned();
        ensure_lease_active(&lease)?;
        let docker = runtime.deps.docker.clone();
        let project_view = if workspace.mutability() == WorkspaceMutability::ReadOnly {
            let facts = docker
                .inspect_container_environment(lease.container_id())
                .await?;
            match facts.mount_at(PROJECT_VIEW) {
                Some(mount) if mount.read_only => Some(std::path::Path::new(PROJECT_VIEW)),
                Some(_) => {
                    return Err(RuntimeError::InvalidInput(format!(
                        "项目视图 `{PROJECT_VIEW}` 未以只读方式挂载"
                    )));
                }
                None => None,
            }
        } else {
            None
        };
        let (ready, opened) = oneshot::channel();
        let scope = Arc::new(CommandScope::new(lease.cancellation().child_token()));
        let stopping = scope.stop.clone().drop_guard();
        let mut owner = lease.spawn_tracked(run_binding(
            docker,
            Arc::clone(&lease),
            root,
            Arc::clone(&scope),
            ready,
        ))?;
        let executor = match opened.await {
            Ok(executor) => executor,
            Err(_) => {
                owner.wait().await.map_err(binding_task_error)??;
                return Err(RuntimeError::InvalidInput(
                    "容器 Executor 未完成装配".into(),
                ));
            }
        };
        ensure_lease_active(&lease)?;
        let files = Arc::new(MaiWorkspaceFileBackend::new(
            executor.clone(),
            Arc::clone(&lease),
            workspace,
            project_view,
        )?);
        let captures = Arc::new(CommandCaptures::default());
        let commands = Arc::new(MaiCommandBackend {
            executor,
            lease,
            root: workspace.root().to_owned(),
            scope,
            captures: Arc::clone(&captures),
        });
        let archive = Arc::new(MaiCommandArchive::new(
            captures,
            MaiResourceStore::new(thread_resources_root(&runtime.artifact_files_root)),
        ));
        Ok(Self {
            files,
            commands,
            archive,
            stopping,
            owner,
        })
    }

    pub(crate) fn files(&self) -> Arc<MaiWorkspaceFileBackend> {
        Arc::clone(&self.files)
    }

    pub(crate) fn commands(&self) -> Arc<MaiCommandBackend> {
        Arc::clone(&self.commands)
    }

    pub(crate) fn command_archive(&self) -> Arc<MaiCommandArchive> {
        Arc::clone(&self.archive)
    }

    pub(crate) async fn close(mut self) -> Result<()> {
        drop(self.stopping);
        self.owner.wait().await.map_err(binding_task_error)?
    }
}

/// 将 PL 的命令调度绑定到租约冻结的容器，并把输出留在宿主。
#[derive(Debug)]
pub(crate) struct MaiCommandBackend {
    pub(super) executor: Executor,
    pub(super) lease: Arc<AgentEnvironmentLease>,
    root: PathBuf,
    pub(super) scope: Arc<CommandScope>,
    pub(super) captures: Arc<CommandCaptures>,
}

impl CommandBackend for MaiCommandBackend {
    type Error = RuntimeError;

    async fn resolve_cwd(
        &self,
        cwd: Option<&Path>,
        allow_workspace_escape: bool,
    ) -> Result<String> {
        ensure_lease_active(&self.lease)?;
        let cwd = cwd
            .unwrap_or(Path::new("."))
            .to_str()
            .ok_or_else(|| RuntimeError::InvalidInput("命令工作目录必须是 UTF-8".into()))?;
        let candidate =
            normalize_container_path(&self.root, None, cwd).map_err(RuntimeError::InvalidInput)?;
        if !allow_workspace_escape && !path_is_within(&candidate, &self.root) {
            return Err(RuntimeError::InvalidInput(
                "命令工作目录超出本工作区".into(),
            ));
        }
        let fs = self.executor.fs();
        let target = self
            .executor
            .path(candidate.to_string_lossy())
            .map_err(DockerError::from)?;
        let resolved = fs.canonicalize(&target).await.map_err(DockerError::from)?;
        if !allow_workspace_escape && !path_is_within(Path::new(resolved.as_str()), &self.root) {
            return Err(RuntimeError::InvalidInput(
                "命令工作目录超出本工作区".into(),
            ));
        }
        if !fs
            .metadata(&resolved)
            .await
            .map_err(DockerError::from)?
            .is_some_and(|entry| entry.is_dir)
        {
            return Err(RuntimeError::InvalidInput("命令工作目录必须是目录".into()));
        }
        Ok(resolved.as_str().to_owned())
    }

    async fn output_target(
        &self,
        _session_id: &str,
        _tool_id: &str,
        _call_id: &str,
        _command: &str,
    ) -> Result<CommandOutputTarget> {
        ensure_lease_active(&self.lease)?;
        Ok(CommandCaptures::target())
    }

    async fn prepare_output(
        &self,
        _target: &CommandOutputTarget,
        _command: &str,
        _cwd: &str,
        _limit: u64,
    ) -> Result<()> {
        ensure_lease_active(&self.lease)
    }

    async fn spawn(&self, request: CommandSpawnRequest) -> Result<ManagedCommand> {
        ensure_lease_active(&self.lease)?;
        if request.capture_limit_bytes > CAPTURE_LIMIT_BYTES {
            return Err(RuntimeError::InvalidInput(
                "超出宿主允许的命令捕获预算".into(),
            ));
        }
        let files = self.captures.open(&request.output_target)?;
        super::command_process::spawn(self, request, files).await
    }

    async fn publish_output(&self, _target: &CommandOutputTarget) -> Result<()> {
        // PL 读取快照和每路确认字节数后，由 MaiCommandArchive 发布正式资源。
        Ok(())
    }

    async fn collect_output_artifacts(
        &self,
        _target: &CommandOutputTarget,
        _sizes: CommandOutputSizes,
    ) -> Result<Vec<serde_json::Value>> {
        Ok(Vec::new())
    }

    fn capture_limit_bytes(&self) -> Option<u64> {
        Some(CAPTURE_LIMIT_BYTES)
    }

    fn model_output_bytes_cap(&self) -> Option<u64> {
        Some(32 * 1024)
    }
}

async fn run_binding(
    docker: DockerClient,
    lease: Arc<AgentEnvironmentLease>,
    root: String,
    scope: Arc<CommandScope>,
    ready: oneshot::Sender<Executor>,
) -> Result<()> {
    let mut receipt = BindingCleanupReceipt {
        lease: &lease,
        known: false,
    };
    let outcome = async {
        let connection = docker
            .open_executor(lease.container_id(), &root, CancellationToken::new())
            .await?;
        let executor = connection.executor();
        let validate = async {
            if !executor.supervises_process_tree() {
                return Err(DockerError::CommandFailed(
                    "容器 helper 缺少业务进程树收敛能力".into(),
                ));
            }
            let path = executor.path(&root)?;
            let canonical = executor.fs().canonicalize(&path).await?;
            if path != canonical {
                return Err(DockerError::CommandFailed(format!(
                    "工作区 `{root}` 的物理路径已变化"
                )));
            }
            Ok(())
        };
        let validated = tokio::select! {
            _ = scope.stop.cancelled() => Err(DockerError::Cancelled),
            validated = validate => validated,
        };
        if validated.is_ok() && ready.send(executor.clone()).is_ok() {
            tokio::select! {
                _ = scope.stop.cancelled() => {}
                _ = executor.closed() => {}
            }
        }
        scope.drain().await;
        let cleanup = connection.close().await;
        scope.wait_after_transport_close().await;
        cleanup.and(validated)
    }
    .await;
    if let Err(error @ DockerError::ExecutorCleanup(_)) = &outcome {
        lease
            .lifecycle()
            .record_cleanup_failure(ReferenceError::new(
                ReferenceErrorCode::EnvironmentApplyFailed,
                format!("容器 Executor 关闭未确认：{error}"),
            ));
    }
    receipt.known = true;
    outcome.map_err(RuntimeError::from)
}

struct BindingCleanupReceipt<'a> {
    lease: &'a AgentEnvironmentLease,
    known: bool,
}

impl Drop for BindingCleanupReceipt<'_> {
    fn drop(&mut self) {
        if !self.known {
            self.lease
                .lifecycle()
                .record_cleanup_failure(ReferenceError::new(
                    ReferenceErrorCode::EnvironmentApplyFailed,
                    "容器 Executor 所有者提前结束，关闭未确认",
                ));
        }
    }
}

fn binding_task_error(error: tokio::task::JoinError) -> RuntimeError {
    RuntimeError::Io(std::io::Error::other(format!(
        "容器 Executor 任务失败：{error}"
    )))
}
