mod directory;
mod read_tools;
#[cfg(test)]
mod tests;

pub(crate) use read_tools::registrations as read_registrations;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mai_references::AgentEnvironmentLease;
use pl_protocol::PureError;
use pl_remote_helper::Executor;
use pl_tool::workspace::{AgentWorkspace, WorkspaceBoundary, WorkspaceMutability};
use pl_tool::workspace_file::{
    DeferredWorkspaceFile, ExecutorWorkspaceFileBackend, WorkspaceFileBackend,
    WorkspaceFileReadBytesRequest, WorkspaceFileReadRequest, WorkspaceFileRemoveRequest,
    WorkspaceFileStat, WorkspaceFileStatRequest, WorkspaceFileWriteRequest,
};

use super::container::{ContainerWritePolicy, normalize_container_path, path_is_within};

pub(super) const PROJECT_VIEW: &str = "/project/repo";

/// 将冻结的 Mai 容器路径授权应用到 PL 文件后端。每个额外读取根各自保留 PL 路径检查。
#[derive(Debug, Clone)]
pub(crate) struct MaiWorkspaceFileBackend {
    lease: Arc<AgentEnvironmentLease>,
    root: PathBuf,
    read_views: Vec<ExecutorWorkspaceFileBackend>,
    write_view: ExecutorWorkspaceFileBackend,
    write_policy: ContainerWritePolicy,
}

impl MaiWorkspaceFileBackend {
    pub(crate) fn new(
        executor: Executor,
        lease: Arc<AgentEnvironmentLease>,
        workspace: &AgentWorkspace,
        project_view: Option<&Path>,
    ) -> pl_protocol::Result<Self> {
        let root = workspace.root().to_path_buf();
        let review = workspace.mutability() == WorkspaceMutability::ReadOnly;
        let base = match workspace.boundary() {
            WorkspaceBoundary::Confined => root.as_path(),
            WorkspaceBoundary::HostPermitted => Path::new("/"),
        };
        let mut read_roots: Vec<&Path> = lease
            .references()
            .references
            .iter()
            .map(|reference| Path::new(&reference.container_path))
            .collect();
        read_roots.extend(project_view);
        // HostPermitted 不扩大文件读取域；读取与命令/写权限分别使用各自的冻结边界。
        read_roots.push(root.as_path());
        let read_views = read_roots
            .into_iter()
            .map(|path| {
                ExecutorWorkspaceFileBackend::new(executor.clone(), utf8(path)?).map_err(file_error)
            })
            .collect::<pl_protocol::Result<_>>()?;
        let writable_roots = if review {
            Vec::new()
        } else if let Some(paths) = workspace.writable_paths() {
            let mut roots = paths
                .iter()
                .map(|path| normalize_container_path(&root, None, utf8(path)?).map_err(file_error))
                .collect::<pl_protocol::Result<Vec<_>>>()?;
            if let Some(files) = workspace.session_files() {
                roots.extend([root.join(files.scratch()), root.join(files.artifacts())]);
            }
            roots
        } else {
            vec![base.to_path_buf()]
        };
        Ok(Self {
            lease,
            write_view: ExecutorWorkspaceFileBackend::new(executor, utf8(base)?)
                .map_err(file_error)?,
            write_policy: ContainerWritePolicy::within(root.clone(), writable_roots),
            read_views,
            root,
        })
    }

    fn read_view(
        &self,
        path: &str,
        cwd: Option<&str>,
    ) -> pl_protocol::Result<(&ExecutorWorkspaceFileBackend, String)> {
        self.lease.ensure_active().map_err(file_error)?;
        let path = normalize_container_path(&self.root, cwd, path).map_err(file_error)?;
        let view = self
            .read_views
            .iter()
            .find(|view| path_is_within(&path, Path::new(view.canonical_path())))
            .ok_or_else(|| file_error(format!("路径 `{}` 超出冻结的容器读取根", path.display())))?;
        Ok((view, utf8(&path)?.to_owned()))
    }

    async fn write_path(&self, path: &str, cwd: Option<&str>) -> pl_protocol::Result<String> {
        self.lease.ensure_active().map_err(file_error)?;
        let path = normalize_container_path(&self.root, cwd, path).map_err(file_error)?;
        if path_is_within(&path, Path::new(PROJECT_VIEW)) {
            return Err(file_error(format!(
                "项目视图 `{}` 为只读路径",
                path.display()
            )));
        }
        self.write_policy
            .authorize(&path)
            .map_err(|error| file_error(error.message()))?;
        // PL 后端检查存在的祖先和末端，允许创建缺失的后缀。
        let path = self
            .write_view
            .resolve_query_path(utf8(&path)?, false)
            .await
            .map_err(file_error)?;
        self.write_policy
            .authorize(Path::new(path.as_str()))
            .map_err(|error| file_error(error.message()))?;
        Ok(path.as_str().to_owned())
    }
}

impl WorkspaceFileBackend for MaiWorkspaceFileBackend {
    async fn default_cwd(&self) -> pl_protocol::Result<String> {
        self.lease.ensure_active().map_err(file_error)?;
        Ok(utf8(&self.root)?.to_owned())
    }

    async fn defer_file(&self, path: &str) -> pl_protocol::Result<DeferredWorkspaceFile> {
        let (view, path) = self.read_view(path, None)?;
        view.defer_file(&path).await
    }

    async fn stat_optional(
        &self,
        mut request: WorkspaceFileStatRequest,
    ) -> pl_protocol::Result<Option<WorkspaceFileStat>> {
        let (view, path) = self.read_view(&request.path, request.cwd.take().as_deref())?;
        request.path = path;
        let result = view.stat_optional(request).await?;
        self.lease.ensure_active().map_err(file_error)?;
        Ok(result)
    }

    async fn read_text(
        &self,
        mut request: WorkspaceFileReadRequest,
    ) -> pl_protocol::Result<String> {
        let (view, path) = self.read_view(&request.path, request.cwd.take().as_deref())?;
        request.path = path;
        let result = view.read_text(request).await?;
        self.lease.ensure_active().map_err(file_error)?;
        Ok(result)
    }

    async fn read_bytes(
        &self,
        mut request: WorkspaceFileReadBytesRequest,
    ) -> pl_protocol::Result<Vec<u8>> {
        let (view, path) = self.read_view(&request.path, request.cwd.take().as_deref())?;
        request.path = path;
        let result = view.read_bytes(request).await?;
        self.lease.ensure_active().map_err(file_error)?;
        Ok(result)
    }

    async fn write_text(&self, mut request: WorkspaceFileWriteRequest) -> pl_protocol::Result<()> {
        request.path = self
            .write_path(&request.path, request.cwd.take().as_deref())
            .await?;
        self.write_view.write_text(request).await
    }

    async fn remove_file(
        &self,
        mut request: WorkspaceFileRemoveRequest,
    ) -> pl_protocol::Result<()> {
        request.path = self
            .write_path(&request.path, request.cwd.take().as_deref())
            .await?;
        self.write_view.remove_file(request).await
    }

    async fn create_directory(&self, path: String, cwd: Option<String>) -> pl_protocol::Result<()> {
        let path = self.write_path(&path, cwd.as_deref()).await?;
        self.write_view.create_directory(path, None).await
    }
}

fn utf8(path: &Path) -> pl_protocol::Result<&str> {
    path.to_str()
        .ok_or_else(|| file_error("容器路径必须是 UTF-8"))
}

fn file_error(error: impl std::fmt::Display) -> PureError {
    PureError::ToolExecutionFailed {
        tool: "file".to_string(),
        error: error.to_string(),
    }
}
