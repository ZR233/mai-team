//! 目录遍历只使用已冻结读取视图的 PL 原生目录端口，不启动进程或跟随符号链接。

use pl_tool::workspace_file::{WorkspaceFileBackend, WorkspaceFileStatRequest};
use tokio_util::sync::CancellationToken;

use super::{MaiWorkspaceFileBackend, file_error};

const MAX_VISITED_ENTRIES: usize = 100_000;

pub(super) struct DirectoryQuery<'a> {
    pub path: &'a str,
    pub cwd: Option<&'a str>,
    pub glob: &'a str,
    pub include_dirs: bool,
}

impl MaiWorkspaceFileBackend {
    pub(super) async fn list_names(
        &self,
        query: DirectoryQuery<'_>,
        cancellation: &CancellationToken,
    ) -> pl_protocol::Result<Vec<String>> {
        let DirectoryQuery {
            path,
            cwd,
            glob,
            include_dirs,
        } = query;
        let (view, absolute) = self.read_view(path, cwd)?;
        if cancellation.is_cancelled() {
            return Err(file_error("目录读取已取消"));
        }
        let stat = view
            .stat_optional(WorkspaceFileStatRequest {
                path: absolute.clone(),
                cwd: None,
            })
            .await?;
        self.lease.ensure_active().map_err(file_error)?;
        if cancellation.is_cancelled() {
            return Err(file_error("目录读取已取消"));
        }
        let Some(stat) = stat else {
            return Ok(Vec::new());
        };
        let display = |path: &std::path::Path| {
            path.strip_prefix(&self.root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned()
        };
        let matches = |path: &std::path::Path, directory: bool| {
            let shown = display(path);
            let relative = path
                .strip_prefix(&absolute)
                .unwrap_or(path)
                .to_string_lossy();
            [shown.as_str(), relative.as_ref()]
                .into_iter()
                .any(|candidate| {
                    pl_tool::file::matches_pattern(candidate, Some(glob))
                        || (directory
                            && pl_tool::file::matches_pattern(&format!("{candidate}/"), Some(glob)))
                })
        };
        if stat.is_file {
            return Ok(if matches(std::path::Path::new(&absolute), false) {
                vec![display(std::path::Path::new(&absolute))]
            } else {
                Vec::new()
            });
        }
        let mut pending = vec![absolute.clone()];
        let mut files = Vec::new();
        let mut visited = 0;
        while let Some(directory) = pending.pop() {
            self.lease.ensure_active().map_err(file_error)?;
            if cancellation.is_cancelled() {
                return Err(file_error("目录读取已取消"));
            }
            if std::path::Path::new(&directory)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| matches!(name, ".git" | "target" | "node_modules"))
            {
                continue;
            }
            // PL 对当前目录和每个祖先做 no-link 检查；子目录始终留在最初选择的读取域内。
            let mut entries = view.open_directory(directory).await?;
            while let Some(entry) = entries.next().await? {
                self.lease.ensure_active().map_err(file_error)?;
                if cancellation.is_cancelled() {
                    return Err(file_error("目录读取已取消"));
                }
                visited += 1;
                if visited > MAX_VISITED_ENTRIES {
                    return Err(file_error(
                        "目录超过 100000 个条目，请通过 path 缩小读取范围",
                    ));
                }
                if entry.is_symlink {
                    continue;
                }
                let target = super::normalize_container_path(
                    std::path::Path::new(view.canonical_path()),
                    None,
                    &entry.path,
                )
                .map_err(file_error)?;
                if entry.is_directory {
                    if matches!(entry.name.as_str(), ".git" | "target" | "node_modules") {
                        continue;
                    }
                    if include_dirs && matches(&target, true) {
                        files.push(format!("{}/", display(&target)));
                    }
                    pending.push(super::utf8(&target)?.to_owned());
                } else if matches(&target, false) {
                    // 重新通过同一 PL 视图 stat，避免把目录枚举后的符号链接替换当作普通文件。
                    if view
                        .stat_optional(WorkspaceFileStatRequest {
                            path: super::utf8(&target)?.into(),
                            cwd: None,
                        })
                        .await?
                        .is_some_and(|metadata| metadata.is_file)
                    {
                        files.push(display(&target));
                    }
                }
            }
        }
        self.lease.ensure_active().map_err(file_error)?;
        files.sort();
        files.dedup();
        Ok(files)
    }
}
