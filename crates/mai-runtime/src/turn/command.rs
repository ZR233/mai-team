//! 冻结租约与命令 capability；Docker 层独占进程、捕获和 stdin。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::workspace_registrations::{CommandCapabilities, MaiWorkspaceAccess, WorkspaceReadScope};
use mai_docker::{DockerInputTarget, DockerProcessOwner};
use mai_references::AgentEnvironmentLease;
use pl_tool_command::process::{
    CommandOutputSnapshot, InputRequest, InputTarget, ProcessExecutor, ProcessInput, ProcessRequest,
};

use super::container::ensure_lease_active;
use crate::{AgentRuntime, Result, RuntimeError};

/// 一个 Thread 的命令边界；任何物理操作都绑定构造时的 generation。
pub(crate) struct MaiCommandBackend {
    runtime: Arc<AgentRuntime>,
    lease: Arc<AgentEnvironmentLease>,
    workspace_root: PathBuf,
    boundary: WorkspaceReadScope,
    processes: DockerProcessOwner,
}

/// 宿主完成工具授权后，为当前原始任务回执创建的单次 capability。
pub(crate) struct MaiCommandInvocation {
    backend: Arc<MaiCommandBackend>,
    receipt: String,
    started: AtomicBool,
}

/// stdin 工具的可克隆 capability；它和 exec 共用同一个 Thread 进程所有者。
#[derive(Debug, Clone)]
pub(crate) struct MaiCommandInput(Arc<MaiCommandBackend>);

impl MaiCommandBackend {
    pub(crate) fn new(
        runtime: Arc<AgentRuntime>,
        lease: Arc<AgentEnvironmentLease>,
        workspace: &MaiWorkspaceAccess,
    ) -> Self {
        let processes = DockerProcessOwner::new(runtime.deps.docker.clone(), lease.container_id());
        Self {
            runtime,
            lease,
            workspace_root: workspace.root().to_path_buf(),
            boundary: workspace.scope(),
            processes,
        }
    }

    /// `receipt` 必须来自宿主当前 Thread 的原始 exec 任务，不能取自模型提供的 PID/路径。
    pub(crate) fn invocation(self: &Arc<Self>, receipt: String) -> MaiCommandInvocation {
        MaiCommandInvocation {
            backend: self.clone(),
            receipt,
            started: AtomicBool::new(false),
        }
    }

    pub(crate) fn input(self: &Arc<Self>) -> MaiCommandInput {
        MaiCommandInput(self.clone())
    }

    async fn resolve_cwd(&self, cwd: Option<&Path>) -> Result<String> {
        ensure_lease_active(&self.lease)?;
        let candidate = match self.boundary {
            WorkspaceReadScope::Project => cwd.map_or_else(
                || Ok(self.workspace_root.clone()),
                |path| resolve_workspace_path(&self.workspace_root, path),
            )?,
            WorkspaceReadScope::Container => cwd.map_or_else(
                || self.workspace_root.clone(),
                |path| {
                    if path.is_absolute() {
                        path.to_owned()
                    } else {
                        self.workspace_root.join(path)
                    }
                },
            ),
        };
        let candidate = candidate
            .to_str()
            .ok_or_else(|| invalid("exec cwd 必须是 UTF-8"))?;
        let output = self.runtime.deps.docker.exec_shell(
            self.lease.container_id(),
            &format!(
                "resolved=$(readlink -f -- {path}) && test -d \"$resolved\" || exit 2; printf '%s' \"$resolved\"",
                path = mai_docker::shell_quote_word(candidate),
            ),
            Some("/"), Some(10),
        ).await?;
        let resolved = PathBuf::from(output.stdout.trim());
        if output.status != 0
            || !resolved.is_absolute()
            || matches!(self.boundary, WorkspaceReadScope::Project)
                && !resolved.starts_with(&self.workspace_root)
        {
            return Err(invalid("exec cwd 不存在或超出冻结工作区"));
        }
        Ok(resolved.to_string_lossy().into_owned())
    }
}

impl ProcessExecutor for MaiCommandInvocation {
    type Error = RuntimeError;

    async fn run(&self, mut request: ProcessRequest) -> Result<CommandOutputSnapshot> {
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(invalid("同一个 exec capability 不能执行两次"));
        }
        if request
            .domain
            .as_deref()
            .is_some_and(|domain| domain != "workspace")
        {
            return Err(invalid("此 Agent 只提供 workspace 执行域"));
        }
        if request.cancellation.is_cancelled() {
            return Err(RuntimeError::TurnCancelled);
        }
        ensure_lease_active(&self.backend.lease)?;
        let admitted = tokio::time::Instant::now();
        let cancellation = request.cancellation.child_token();
        request.cancellation = cancellation.clone();
        let guard = cancellation.clone().drop_guard();
        let backend = self.backend.clone();
        let receipt = self.receipt.clone();
        // 登记先于路径解析与物理 spawn；换代不能漏掉任何已经受理的调用。
        let mut task = self.backend.lease.spawn_tracked(async move {
            let revoked = backend.lease.cancellation();
            let operation = async {
                if request.cancellation.is_cancelled() {
                    return Err(RuntimeError::TurnCancelled);
                }
                request.cwd = Some(backend.resolve_cwd(request.cwd.as_deref()).await?.into());
                let capture = super::command_capture::prepare(
                    &backend.runtime,
                    &backend.lease,
                    &receipt,
                    &request.command,
                    &backend.workspace_root,
                )
                .await?;
                let invocation = backend
                    .processes
                    .invocation(receipt, capture.paths.clone())?;
                request.timeout = request
                    .timeout
                    .checked_sub(admitted.elapsed())
                    .ok_or_else(|| invalid("命令在准备期间已超过截止时间，进程未启动"))?;
                let snapshot = invocation.run(request).await.map_err(|error| {
                    // Docker 的 Cancelled 错误仅用于启动前拒绝；运行后取消会返回已回收的观察值。
                    if matches!(&error, mai_docker::DockerError::Cancelled) {
                        return RuntimeError::TurnCancelled;
                    }
                    // Docker 没有产出最终观察时，禁止把换代清理视为成功。
                    backend.lease.lifecycle().record_cleanup_failure(
                        mai_references::ReferenceError::new(
                            mai_protocol::ReferenceErrorCode::EnvironmentApplyFailed,
                            format!("容器命令未能确认完成：{error}"),
                        ),
                    );
                    RuntimeError::from(error)
                })?;
                capture
                    .finish(&backend.runtime, &backend.lease, snapshot)
                    .await
            };
            tokio::pin!(operation);
            tokio::select! {
                result = &mut operation => result,
                _ = revoked.cancelled() => {
                    cancellation.cancel();
                    operation.await
                },
            }
        })?;
        let result = task.wait().await.map_err(invalid)?;
        guard.disarm();
        result
    }
}

impl ProcessInput for MaiCommandInput {
    type Target = DockerInputTarget;
    type Error = RuntimeError;

    fn resolve(&self, receipt: &str, terminal_eof: bool) -> Result<InputTarget<Self::Target>> {
        ensure_lease_active(&self.0.lease)?;
        self.0
            .processes
            .resolve(receipt, terminal_eof)
            .map_err(Into::into)
    }

    async fn write(&self, request: InputRequest<Self::Target>) -> Result<CommandOutputSnapshot> {
        ensure_lease_active(&self.0.lease)?;
        self.0.processes.write(request).await.map_err(Into::into)
    }
}

impl CommandCapabilities for Arc<MaiCommandBackend> {
    type Executor = MaiCommandInvocation;
    type Input = MaiCommandInput;
    fn invocation(&self, receipt: String) -> Self::Executor {
        MaiCommandBackend::invocation(self, receipt)
    }
    fn input(&self) -> Self::Input {
        MaiCommandBackend::input(self)
    }
}
impl std::fmt::Debug for MaiCommandBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MaiCommandBackend")
            .field("container_id", &self.lease.container_id())
            .field("generation", &self.lease.generation())
            .field("workspace_root", &self.workspace_root)
            .finish_non_exhaustive()
    }
}

fn resolve_workspace_path(root: &Path, path: &Path) -> Result<PathBuf> {
    let candidate = if path.is_absolute() {
        path.to_owned()
    } else {
        root.join(path)
    };
    if !candidate.starts_with(root)
        || candidate
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(invalid("exec cwd 必须位于冻结工作区内"));
    }
    Ok(candidate)
}

fn invalid(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::InvalidInput(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn cwd_rejects_parent_escape_and_external_absolute_path() {
        let root = Path::new("/workspace/repo");
        assert!(resolve_workspace_path(root, Path::new("../secret")).is_err());
        assert!(resolve_workspace_path(root, Path::new("/etc")).is_err());
        assert_eq!(
            resolve_workspace_path(root, Path::new("src")).unwrap(),
            root.join("src")
        );
    }
}
