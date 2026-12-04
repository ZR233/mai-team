//! Mai 容器文件能力：只接受冻结许可，在词法和容器物理解析后各检查一次。

use any_agent::model::PureError;
use mai_docker::shell_quote_word;
use pl_tool_filesystem::{FileStat, StatBackend, StatRequest};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use super::container::{
    ContainerWritePolicy, MaiContainerBackend, normalize_container_path, path_is_within,
};
use super::workspace_registrations::files::WorkspaceFileReader;
pub(crate) use super::workspace_registrations::files::{
    WorkspaceFileListRequest, WorkspaceFileListResult, WorkspaceFileReadRequest,
};
use super::workspace_registrations::{MaiWorkspaceAccess, WorkspaceReadScope};
#[path = "workspace_file_list.rs"]
mod listing;
#[path = "workspace_file_sdk.rs"]
mod sdk;

#[derive(Debug, Clone)]
pub(crate) struct MaiWorkspaceFileBackend {
    backend: Arc<MaiContainerBackend>,
    default_cwd: String,
    policy: WorkspaceFilePolicy,
}

#[derive(Debug, Clone)]
pub(crate) struct WorkspaceFileReadBytesRequest {
    pub path: String,
    pub cwd: Option<String>,
    pub max_bytes: Option<usize>,
}

impl MaiWorkspaceFileBackend {
    pub(crate) fn new(
        backend: Arc<MaiContainerBackend>,
        workspace: &MaiWorkspaceAccess,
        mut read_only_roots: Vec<PathBuf>,
    ) -> Self {
        read_only_roots.extend(
            backend
                .lease()
                .references()
                .references
                .iter()
                .map(|reference| PathBuf::from(&reference.container_path)),
        );
        Self {
            backend,
            default_cwd: workspace.root().to_string_lossy().into_owned(),
            policy: WorkspaceFilePolicy::from_workspace(workspace, read_only_roots),
        }
    }

    async fn resolve_read(
        &self,
        path: &str,
        cwd: Option<&str>,
    ) -> std::result::Result<String, PureError> {
        let lexical = self.policy.resolve_read(path, cwd)?;
        let output = self
            .backend
            .exec(&format!(
                "resolved=$(readlink -m -- {path}) || exit 2; printf '%s' \"$resolved\"",
                path = shell_quote_word(&lexical),
            ))
            .await
            .map_err(|error| file_error("read_file", error))?;
        let resolved = PathBuf::from(output.stdout.trim());
        if output.status != 0 || !resolved.is_absolute() {
            return Err(file_error("read_file", "容器路径不能解析"));
        }
        self.policy.authorize_read(&resolved)
    }

    async fn resolve_write(
        &self,
        path: &str,
        cwd: Option<&str>,
    ) -> std::result::Result<String, PureError> {
        self.backend
            .authorize_container_write(&self.policy.write_policy, cwd, path)
            .await
            .map_err(|error| file_error("apply_patch", error.message()))
    }

    pub(crate) async fn read_bytes(
        &self,
        request: WorkspaceFileReadBytesRequest,
    ) -> std::result::Result<Vec<u8>, PureError> {
        let path = self
            .resolve_read(&request.path, request.cwd.as_deref())
            .await?;
        let stat = self
            .stat_optional(StatRequest {
                path: path.clone(),
                cwd: None,
            })
            .await?
            .ok_or_else(|| file_error("read_file", "文件不存在"))?;
        if !stat.is_file {
            return Err(file_error("read_file", "路径不是普通文件"));
        }
        if request
            .max_bytes
            .is_some_and(|cap| stat.len.is_some_and(|len| len > cap as u64))
        {
            return Err(file_error("read_file", "文件超过读取上限"));
        }
        let bytes = self
            .backend
            .read_bytes(&path)
            .await
            .map_err(|error| file_error("read_file", error))?;
        if request.max_bytes.is_some_and(|cap| bytes.len() > cap) {
            return Err(file_error("read_file", "文件在读取期间增大并超过上限"));
        }
        Ok(bytes)
    }

    async fn remove_file(
        &self,
        path: &str,
        cwd: Option<&str>,
    ) -> std::result::Result<(), PureError> {
        let path = self.resolve_write(path, cwd).await?;
        let output = self
            .backend
            .exec(&format!("rm -f -- {}", shell_quote_word(&path)))
            .await
            .map_err(|error| file_error("apply_patch", error))?;
        if output.status != 0 {
            return Err(file_error("apply_patch", output.stderr));
        }
        Ok(())
    }
}

impl StatBackend for MaiWorkspaceFileBackend {
    type Error = PureError;

    async fn stat_optional(
        &self,
        request: StatRequest,
    ) -> std::result::Result<Option<FileStat>, PureError> {
        let path = self
            .resolve_read(&request.path, request.cwd.as_deref())
            .await?;
        let command = format!(
            "p={path}; if test -f \"$p\"; then printf 'file\\t'; wc -c < \"$p\"; elif test -d \"$p\"; then printf 'dir\\t0'; elif test -e \"$p\" || test -L \"$p\"; then printf 'other\\t0'; else parent=\"$p\"; while test \"$parent\" != /; do parent=$(dirname -- \"$parent\") || exit 14; if test -d \"$parent\"; then test -x \"$parent\" || exit 13; elif test -e \"$parent\" || test -L \"$parent\"; then exit 14; fi; done; printf 'missing\\t0'; fi",
            path = shell_quote_word(&path),
        );
        let output = self
            .backend
            .exec(&command)
            .await
            .map_err(|error| file_error("stat_path", error))?;
        if output.status != 0 {
            return Err(file_error("stat_path", output.stderr));
        }
        let mut values = output.stdout.split_whitespace();
        let kind = values
            .next()
            .ok_or_else(|| file_error("stat_path", "缺少文件类型"))?;
        let len = values
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| file_error("stat_path", "缺少有效字节长度"))?;
        if kind == "missing" {
            return Ok(None);
        }
        if !matches!(kind, "file" | "dir" | "other") {
            return Err(file_error("stat_path", "未知文件类型"));
        }
        Ok(Some(FileStat {
            path: request.path,
            is_file: kind == "file",
            is_dir: kind == "dir",
            len: (kind == "file").then_some(len),
            readonly: None,
            modified_at: None,
        }))
    }
}

impl WorkspaceFileReader for MaiWorkspaceFileBackend {
    fn default_cwd(&self) -> &str {
        &self.default_cwd
    }

    async fn read_text(
        &self,
        request: WorkspaceFileReadRequest,
    ) -> std::result::Result<String, PureError> {
        let bytes = self
            .read_bytes(WorkspaceFileReadBytesRequest {
                path: request.path,
                cwd: request.cwd,
                max_bytes: None,
            })
            .await?;
        String::from_utf8(bytes).map_err(|error| file_error("read_file", error))
    }

    async fn list(
        &self,
        request: WorkspaceFileListRequest,
    ) -> std::result::Result<WorkspaceFileListResult, PureError> {
        self.list_files(request).await
    }
}

#[derive(Debug, Clone)]
struct WorkspaceFilePolicy {
    default_cwd: PathBuf,
    read_roots: Vec<PathBuf>,
    write_policy: ContainerWritePolicy,
}

impl WorkspaceFilePolicy {
    fn from_workspace(workspace: &MaiWorkspaceAccess, read_only_roots: Vec<PathBuf>) -> Self {
        let mut read_roots = match workspace.scope() {
            WorkspaceReadScope::Project => vec![workspace.root().to_owned()],
            WorkspaceReadScope::Container => vec!["/".into()],
        };
        read_roots.extend(read_only_roots);
        Self {
            default_cwd: workspace.root().to_owned(),
            read_roots,
            write_policy: ContainerWritePolicy::within(
                workspace.root(),
                workspace.writable_roots().to_vec(),
            ),
        }
    }

    fn resolve_read(
        &self,
        path: &str,
        cwd: Option<&str>,
    ) -> std::result::Result<String, PureError> {
        let path = normalize_container_path(&self.default_cwd, cwd, path)
            .map_err(|error| file_error("read_file", error))?;
        self.authorize_read(&path)
    }

    fn authorize_read(&self, path: &Path) -> std::result::Result<String, PureError> {
        if self
            .read_roots
            .iter()
            .any(|root| path_is_within(path, root))
        {
            return Ok(path.to_string_lossy().into_owned());
        }
        Err(file_error(
            "read_file",
            "路径超出冻结的工作区或只读参考范围",
        ))
    }
}

fn file_error(tool: &str, error: impl std::fmt::Display) -> PureError {
    PureError::ToolExecutionFailed {
        tool: tool.to_owned(),
        error: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn frozen_reviewer_view_is_readable_and_all_writes_are_denied() {
        let workspace = MaiWorkspaceAccess::readonly("/workspace/repo".into());
        let policy = WorkspaceFilePolicy::from_workspace(&workspace, vec!["/project/repo".into()]);
        assert_eq!(
            policy
                .resolve_read("/project/repo/AGENTS.md", None)
                .unwrap(),
            "/project/repo/AGENTS.md"
        );
        for path in [
            "/project/repo/file",
            "/workspace/repo/file",
            "/references/linux/file",
        ] {
            assert!(policy.write_policy.authorize(Path::new(path)).is_err());
        }
        assert!(
            policy
                .resolve_read("/project/repo-other/secret", None)
                .is_err()
        );
        assert!(policy.authorize_read(Path::new("/etc/passwd")).is_err());
    }

    #[test]
    fn directory_writes_and_reference_reads_keep_distinct_roots() {
        let workspace = MaiWorkspaceAccess::confined("/workspace/repo".into());
        let mut policy =
            WorkspaceFilePolicy::from_workspace(&workspace, vec!["/references/linux".into()]);
        policy.write_policy =
            ContainerWritePolicy::within("/workspace/repo", vec!["/workspace/repo/src".into()]);
        assert_eq!(
            policy
                .resolve_read("/references/linux/README", None)
                .unwrap(),
            "/references/linux/README"
        );
        assert!(
            policy
                .write_policy
                .authorize(Path::new("/workspace/repo/src/lib.rs"))
                .is_ok()
        );
        assert!(
            policy
                .write_policy
                .authorize(Path::new("/workspace/repo/Cargo.toml"))
                .is_err()
        );
        assert!(policy.resolve_read("../outside", None).is_err());
        let unrestricted = ContainerWritePolicy::references_denied("/");
        assert!(
            unrestricted
                .authorize(Path::new("/references/linux/file"))
                .is_err()
        );
        assert!(
            unrestricted
                .authorize(Path::new("/references-evil/file"))
                .is_ok()
        );
        assert!(policy.authorize_read(Path::new("/etc/passwd")).is_err());
    }
}
