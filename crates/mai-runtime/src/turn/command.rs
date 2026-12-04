//! Docker 命令能力固定于已经核验的 Agent 环境；Anywork 持有执行状态与工具调用关联。

use super::{
    container::ensure_lease_active,
    workspace_registrations::{MaiWorkspaceAccess, WorkspaceReadScope},
};
use crate::{AgentRuntime, Result, RuntimeError};
use mai_references::AgentEnvironmentLease;
use pl_tool::command::{
    CommandBackend, CommandCapturePage, CommandCaptureStream, CommandOutputSizes,
    CommandOutputTarget, CommandSpawnRequest, CommandWaitError, ManagedCommand,
};
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

pub(crate) struct MaiDockerBackend {
    runtime: Arc<AgentRuntime>,
    lease: Arc<AgentEnvironmentLease>,
    workspace: MaiWorkspaceAccess,
}

impl MaiDockerBackend {
    pub(crate) fn new(
        runtime: Arc<AgentRuntime>,
        lease: Arc<AgentEnvironmentLease>,
        workspace: MaiWorkspaceAccess,
    ) -> Self {
        Self {
            runtime,
            lease,
            workspace,
        }
    }
}

impl CommandBackend for MaiDockerBackend {
    type Error = RuntimeError;

    async fn resolve_cwd(&self, cwd: Option<&Path>) -> Result<String> {
        ensure_lease_active(&self.lease)?;
        let candidate = match self.workspace.scope() {
            WorkspaceReadScope::Project => cwd.map_or_else(
                || Ok(self.workspace.root().to_path_buf()),
                |path| resolve_workspace_path(self.workspace.root(), path),
            )?,
            WorkspaceReadScope::Container => cwd.map_or_else(
                || self.workspace.root().to_path_buf(),
                |path| {
                    if path.is_absolute() {
                        path.to_owned()
                    } else {
                        self.workspace.root().join(path)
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
            || matches!(self.workspace.scope(), WorkspaceReadScope::Project)
                && !resolved.starts_with(self.workspace.root())
        {
            return Err(invalid("exec cwd 不存在或超出冻结工作区"));
        }
        Ok(resolved.to_string_lossy().into_owned())
    }

    async fn output_target(
        &self,
        thread_id: &str,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<CommandOutputTarget> {
        ensure_lease_active(&self.lease)?;
        if thread_id != self.lease.agent_id().to_string() {
            return Err(invalid("进程输出与环境租约身份不符"));
        }
        super::command_capture::prepare(&self.runtime, &self.lease).await
    }

    async fn spawn(&self, request: CommandSpawnRequest) -> Result<ManagedCommand> {
        let docker = self.runtime.deps.docker.clone();
        let lease = self.lease.clone();
        let workspace = self.workspace.clone();
        let cancelled = lease.cancellation().child_token();
        let cancel_on_drop = cancelled.clone().drop_guard();
        let (ready, started) = tokio::sync::oneshot::channel();
        let worker_cancel = cancelled.clone();
        let mut job = self.lease.spawn_tracked(async move {
            // 命令持有共享许可到回收后，补丁不能与受管进程交错。
            let _permit = match workspace.read(&worker_cancel).await {
                Ok(guard) => guard,
                Err(error) => {
                    let _ = ready.send(Err(invalid(error)));
                    return Err(CommandWaitError::Backend("命令未取得工作区许可".into()));
                }
            };
            if worker_cancel.is_cancelled() {
                let _ = ready.send(Err(RuntimeError::TurnCancelled));
                return Err(CommandWaitError::Backend("环境租约已撤销".into()));
            }
            let mut child = match docker
                .spawn_managed(lease.container_id().to_owned(), request)
                .await
            {
                Ok(child) => child,
                Err(error) => {
                    let _ = ready.send(Err(error.into()));
                    return Err(CommandWaitError::Backend("Docker 命令未启动".into()));
                }
            };
            if ready.send(Ok(child.take_io())).is_err() {
                worker_cancel.cancel();
            }
            let result = child.finish(worker_cancel).await;
            if let Err(error) = &result {
                lease
                    .lifecycle()
                    .record_cleanup_failure(mai_references::ReferenceError::new(
                        mai_protocol::ReferenceErrorCode::EnvironmentApplyFailed,
                        format!("容器命令未确认回收：{error}"),
                    ));
                // 避免在可能仍有物理进程运行的旧环境准入新命令或补丁。
                lease.revoke();
            }
            result
        })?;
        let (pid, io) = started.await.map_err(invalid)??;
        Ok(ManagedCommand::new(
            pid,
            io,
            move |cancellation| async move {
                let _cancel_on_drop = cancel_on_drop;
                let result = tokio::select! {
                    result = job.wait() => result,
                    () = cancellation.cancelled() => {
                        cancelled.cancel();
                        job.wait().await
                    }
                };
                result.map_err(|error| CommandWaitError::Backend(error.to_string()))?
            },
        ))
    }

    async fn prepare_output(
        &self,
        _: &CommandOutputTarget,
        _: &str,
        _: &str,
        _: u64,
    ) -> Result<()> {
        ensure_lease_active(&self.lease)
    }

    async fn publish_output(&self, _: &CommandOutputTarget) -> Result<()> {
        Ok(())
    }

    async fn collect_output_artifacts(
        &self,
        _: &CommandOutputTarget,
        _: CommandOutputSizes,
    ) -> Result<Vec<serde_json::Value>> {
        Ok(Vec::new())
    }

    async fn read_capture(
        &self,
        target: &CommandOutputTarget,
        stream: CommandCaptureStream,
        cursor: u64,
        limit: usize,
    ) -> std::result::Result<CommandCapturePage, pl_tool::command::ProcessError> {
        use pl_tool::command::{ProcessError, ProcessErrorCode};
        let store = crate::thread_resources::MaiResourceStore::new(
            crate::thread_resources::thread_resources_root(&self.runtime.artifact_files_root),
        );
        super::command_capture::read_page(
            &store,
            target.stream_capture_file(stream),
            stream,
            cursor,
            limit,
        )
        .await
        .map_err(|error| ProcessError::new(ProcessErrorCode::NotAvailable, error.to_string()))
    }

    fn capture_limit_bytes(&self) -> Option<u64> {
        Some(mai_docker::MAX_EXEC_CAPTURE_BYTES)
    }
}

impl std::fmt::Debug for MaiDockerBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MaiDockerBackend")
            .field("generation", &self.lease.generation())
            .field("workspace_root", &self.workspace.root())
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
