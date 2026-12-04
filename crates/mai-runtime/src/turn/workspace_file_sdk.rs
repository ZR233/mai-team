//! SDK 写入与 patch capability；文件匹配算法只由 pl-patch 实施。

use super::*;
use pl_patch::{PatchBackend, PatchError, PatchPathDisplay, PatchResult};
use pl_tool_filesystem::apply_patch::PatchExecutor;
impl PatchExecutor for MaiWorkspaceFileBackend {
    async fn execute_patch(
        &self,
        cwd: String,
        patch: &str,
    ) -> Result<pl_patch::PatchReport, pl_patch::PatchFailure> {
        let backend = self.clone();
        let patch = patch.to_owned();
        // 登记先于任何读取或写入；换代必须等待本次有序 patch 的真实结果。
        let mut task = self
            .backend
            .lease()
            .spawn_tracked(async move {
                let adapter = WorkspacePatch {
                    backend: &backend,
                    cwd,
                };
                PatchExecutor::execute_patch(&adapter, String::new(), &patch).await
            })
            .map_err(failure)?;
        task.wait().await.map_err(failure)?
    }
}

struct WorkspacePatch<'a> {
    backend: &'a MaiWorkspaceFileBackend,
    cwd: String,
}

impl PatchPathDisplay for WorkspacePatch<'_> {
    fn display_path(&self, path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }
}

impl PatchBackend for WorkspacePatch<'_> {
    async fn resolve_existing<'a>(&'a self, path: &'a str) -> PatchResult<PathBuf> {
        let path = self
            .backend
            .resolve_read(path, Some(&self.cwd))
            .await
            .map_err(patch_error)?;
        self.backend
            .stat_optional(&path)
            .await
            .map_err(patch_error)?
            .ok_or_else(|| PatchError::new(format!("文件不存在：{path}")))?;
        Ok(path.into())
    }

    async fn resolve_for_write<'a>(&'a self, path: &'a str) -> PatchResult<PathBuf> {
        self.backend
            .resolve_write(path, Some(&self.cwd))
            .await
            .map(PathBuf::from)
            .map_err(patch_error)
    }

    async fn reject_symlink_write<'a>(&'a self, path: &'a Path) -> PatchResult<()> {
        self.backend
            .resolve_write(&self.display_path(path), None)
            .await
            .map_err(patch_error)?;
        Ok(())
    }

    async fn ensure_file<'a>(&'a self, path: &'a Path) -> PatchResult<()> {
        let stat = self
            .backend
            .stat_optional(&self.display_path(path))
            .await
            .map_err(patch_error)?;
        if stat.is_some_and(|stat| stat.is_file) {
            Ok(())
        } else {
            Err(PatchError::new("patch 目标不是普通文件"))
        }
    }

    async fn read_to_string<'a>(&'a self, path: &'a Path) -> PatchResult<String> {
        self.backend
            .read_bytes(WorkspaceFileReadBytesRequest {
                path: self.display_path(path),
                cwd: None,
                max_bytes: None,
            })
            .await
            .map_err(patch_error)
            .and_then(|bytes| String::from_utf8(bytes).map_err(patch_error))
    }

    async fn read_optional_text<'a>(&'a self, path: &'a Path) -> PatchResult<Option<String>> {
        let stat = self
            .backend
            .stat_optional(&self.display_path(path))
            .await
            .map_err(patch_error)?;
        match stat {
            None => Ok(None),
            Some(stat) if stat.is_file => self.read_to_string(path).await.map(Some),
            Some(_) => Err(PatchError::new("patch 目标不是普通文件")),
        }
    }

    async fn create_parent_dirs<'a>(&'a self, _path: &'a Path) -> PatchResult<()> {
        // 上传会在已授权的最终位置创建父目录，不在 patch 规划阶段提前变更目录。
        Ok(())
    }

    async fn write_text<'a>(&'a self, path: &'a Path, content: &'a str) -> PatchResult<()> {
        let path = self
            .backend
            .resolve_write(&self.display_path(path), None)
            .await
            .map_err(patch_error)?;
        self.backend
            .backend
            .write_bytes(&path, content.as_bytes())
            .await
            .map_err(patch_error)
    }

    async fn remove_file<'a>(&'a self, path: &'a Path) -> PatchResult<()> {
        self.backend
            .remove_file(&self.display_path(path), None)
            .await
            .map_err(patch_error)
    }
}

fn patch_error(error: impl std::fmt::Display) -> PatchError {
    PatchError::new(error.to_string())
}
fn failure(error: impl std::fmt::Display) -> pl_patch::PatchFailure {
    pl_patch::PatchFailure {
        diagnostic: error.to_string(),
        applied_changes: Vec::new(),
        changes_may_be_incomplete: false,
    }
}
