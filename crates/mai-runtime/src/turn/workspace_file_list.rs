//! 保留 Mai 的文件目录读取契约；独立 filesystem crate 目前没有 list capability。

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceFileListRequest {
    pub path: String,
    pub cwd: Option<String>,
    pub glob: String,
    pub max_files: usize,
    pub include_dirs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceFileListResult {
    pub files: Vec<String>,
    pub truncated: bool,
}

impl MaiWorkspaceFileBackend {
    pub(crate) async fn list(
        &self,
        request: WorkspaceFileListRequest,
    ) -> pl_protocol::Result<WorkspaceFileListResult> {
        let path = self
            .resolve_read(&request.path, request.cwd.as_deref())
            .await?;
        let limit = request.max_files.saturating_add(1);
        let command = format!(
            "if ! test -e {path}; then exit 0; elif command -v rg >/dev/null 2>&1; then rg --files -g {glob} {path} | sort | head -n {limit}; else exit 127; fi",
            path = shell_quote_word(&path),
            glob = shell_quote_word(&request.glob),
        );
        let mut output = self
            .backend
            .exec(ContainerExecRequest {
                call_id: None,
                command,
                cwd: Some("/".into()),
                timeout_secs: Some(20),
                output_bytes_cap: None,
                cancellation_token: None,
            })
            .await
            .map_err(|error| file_error("list_files", error))?;
        let missing_rg = output.status == 127;
        if missing_rg || request.include_dirs {
            let type_filter = match (missing_rg, request.include_dirs) {
                (true, true) => "",
                (true, false) => "-type f ",
                (false, true) | (false, false) => "-type d ",
            };
            let output_dirs = self.backend.exec(ContainerExecRequest {
                call_id: None,
                command: format!(
                    "if test -e {path}; then find {path} {type_filter}-name {glob} | sort | head -n {limit}; fi",
                    path = shell_quote_word(&path), glob = shell_quote_word(&request.glob),
                ),
                cwd: Some("/".into()), timeout_secs: Some(20),
                output_bytes_cap: None, cancellation_token: None,
            }).await.map_err(|error| file_error("list_files", error))?;
            if output_dirs.status != 0 {
                return Err(file_error("list_files", output_dirs.stderr));
            }
            if missing_rg {
                output = output_dirs;
            } else {
                output.stdout.push_str(&output_dirs.stdout);
            }
        }
        if output.status != 0 && output.status != 1 {
            return Err(file_error("list_files", output.stderr));
        }
        let mut files = output
            .stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter(|line| line.trim_end_matches('/') != path.trim_end_matches('/'))
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .take(limit)
            .collect::<Vec<_>>();
        let truncated = files.len() > request.max_files;
        files.truncate(request.max_files);
        Ok(WorkspaceFileListResult { files, truncated })
    }
}
