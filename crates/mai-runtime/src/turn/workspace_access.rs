//! Mai 的冻结路径许可与共享授权身份，不承载 SDK 工作区或宿主文件系统。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use any_agent::{
    thread::ThreadError,
    tool::opaque::{ToolAuthorization, ToolError},
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use tokio_util::sync::CancellationToken;

/// 容器读取与命令 cwd 的范围；目录写根另行实施，不推断 shell 内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceReadScope {
    Project,
    Container,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceMutations {
    Allowed,
    ReadOnly,
}

/// 冻结的产品路径事实。Git、命令和文件注册克隆同一个 authorization。
#[derive(Debug, Clone)]
pub(crate) struct MaiWorkspaceAccess {
    root: PathBuf,
    scope: WorkspaceReadScope,
    writable_roots: Vec<PathBuf>,
    mutations: WorkspaceMutations,
    authorization: ToolAuthorization,
    mutation: Arc<RwLock<()>>,
}

impl MaiWorkspaceAccess {
    pub(crate) fn confined(root: PathBuf) -> Self {
        Self::new(
            root.clone(),
            WorkspaceReadScope::Project,
            vec![root],
            WorkspaceMutations::Allowed,
        )
    }

    pub(crate) fn readonly(root: PathBuf) -> Self {
        Self::new(
            root,
            WorkspaceReadScope::Project,
            Vec::new(),
            WorkspaceMutations::ReadOnly,
        )
    }

    pub(crate) fn container(root: PathBuf) -> Self {
        Self::directory(root, vec!["/".into()])
    }

    pub(crate) fn directory(root: PathBuf, writable_roots: Vec<PathBuf>) -> Self {
        Self::new(
            root,
            WorkspaceReadScope::Container,
            writable_roots,
            WorkspaceMutations::Allowed,
        )
    }

    fn new(
        root: PathBuf,
        scope: WorkspaceReadScope,
        writable_roots: Vec<PathBuf>,
        mutations: WorkspaceMutations,
    ) -> Self {
        Self {
            root,
            scope,
            writable_roots,
            mutations,
            authorization: ToolAuthorization::unique(),
            mutation: Arc::new(RwLock::new(())),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
    pub(crate) fn scope(&self) -> WorkspaceReadScope {
        self.scope
    }
    pub(crate) fn writable_roots(&self) -> &[PathBuf] {
        &self.writable_roots
    }
    pub(crate) fn is_readonly(&self) -> bool {
        self.mutations == WorkspaceMutations::ReadOnly
    }
    pub(crate) fn authorization(&self) -> ToolAuthorization {
        self.authorization.clone()
    }

    pub(crate) fn check(&self, cancellation: &CancellationToken) -> Result<(), ToolError> {
        if cancellation.is_cancelled() {
            return Err(ToolError::new(ThreadError::Cancelled));
        }
        if !self.authorization.is_active() {
            return Err(ToolError::new(ThreadError::ToolPermissionRevoked));
        }
        Ok(())
    }

    pub(crate) async fn read(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<OwnedRwLockReadGuard<()>, ToolError> {
        self.check(cancellation)?;
        let guard = tokio::select! {
            _ = cancellation.cancelled() => return Err(ToolError::new(ThreadError::Cancelled)),
            guard = self.mutation.clone().read_owned() => guard,
        };
        self.check(cancellation)?;
        Ok(guard)
    }

    pub(crate) fn try_write(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<OwnedRwLockWriteGuard<()>, ToolError> {
        self.check(cancellation)?;
        if self.is_readonly() {
            return Err(ToolError::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "冻结工作区只读",
            )));
        }
        let guard = self.mutation.clone().try_write_owned().map_err(|_| {
            const BUSY: &str =
                "workspace_busy: 先关闭 stdin 或等待在途命令完成，再重试 apply_patch";
            ToolError::operation(
                std::io::Error::new(std::io::ErrorKind::WouldBlock, BUSY),
                any_agent::tool::ToolOutput::from_data(
                    serde_json::json!({"code":"workspace_busy","message":BUSY}),
                    vec![any_agent::context::ContextContent::Text { text: BUSY.into() }],
                ),
            )
        })?;
        self.check(cancellation)?;
        Ok(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn patch_rejects_while_same_program_still_owns_interactive_command() {
        let workspace = MaiWorkspaceAccess::confined("/workspace/repo".into());
        let cancellation = CancellationToken::new();
        // 交互命令保持读许可，只有 Program 从补丁调用返回，才有机会发送 EOF。
        let running_command = workspace.read(&cancellation).await.unwrap();
        let error = workspace.try_write(&cancellation).unwrap_err();
        assert!(error.to_string().contains("workspace_busy"));
        drop(running_command);
        assert!(workspace.try_write(&cancellation).is_ok());
        cancellation.cancel();
        assert!(
            workspace
                .try_write(&cancellation)
                .unwrap_err()
                .to_string()
                .contains("cancel")
        );
    }
}
