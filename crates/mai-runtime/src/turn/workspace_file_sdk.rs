//! 独立文件工具只接收 Mai 已实施租约、只读根与路径约束的 capability。

use super::*;
use base64::Engine;
use pl_tool_filesystem::{FileStat, StatBackend, StatRequest, WriteBackend, WriteRequest};

impl StatBackend for MaiWorkspaceFileBackend {
    type Error = PureError;

    async fn stat_optional(&self, request: StatRequest) -> pl_protocol::Result<Option<FileStat>> {
        WorkspaceFileBackend::stat_optional(
            self,
            WorkspaceFileStatRequest {
                path: request.path,
                cwd: request.cwd,
            },
        )
        .await
        .map(|stat| {
            stat.map(|stat| FileStat {
                path: stat.path,
                is_file: stat.is_file,
                is_dir: stat.is_dir,
                len: stat.len,
                readonly: stat.readonly,
                modified_at: stat.modified_at,
            })
        })
    }
}

impl WriteBackend for MaiWorkspaceFileBackend {
    type Error = PureError;

    async fn write_text(&self, request: WriteRequest) -> pl_protocol::Result<()> {
        WorkspaceFileBackend::write_text(
            self,
            WorkspaceFileWriteRequest {
                mode: match request.mode {
                    pl_tool_filesystem::WriteMode::Create => pl_tool::workspace::WriteMode::Create,
                    pl_tool_filesystem::WriteMode::Overwrite => {
                        pl_tool::workspace::WriteMode::Overwrite
                    }
                    pl_tool_filesystem::WriteMode::Append => pl_tool::workspace::WriteMode::Append,
                },
                path: request.path,
                cwd: request.cwd,
                content: request.content,
            },
        )
        .await
    }
}

impl pl_tool_filesystem::apply_patch::PatchExecutor for MaiWorkspaceFileBackend {
    async fn execute_patch(
        &self,
        cwd: String,
        patch: &str,
    ) -> std::result::Result<pl_patch::PatchReport, pl_patch::PatchFailure> {
        // 当前公开接口提供的共享算法通过 WorkspaceFileBackend 回调到同一套读写授权。
        // 不在 Mai 复制 patch 语法、上下文匹配或部分失败归因。
        WorkspaceFileBackend::apply_patch(self, cwd, patch).await
    }
}

pub(super) async fn write_resolved(
    backend: &MaiWorkspaceFileBackend,
    path: String,
    request: WorkspaceFileWriteRequest,
) -> pl_protocol::Result<()> {
    let (redirect, prefix) = match request.mode {
        pl_tool::workspace::WriteMode::Create => (">", "set -C; "),
        pl_tool::workspace::WriteMode::Append => (">>", ""),
        pl_tool::workspace::WriteMode::Overwrite => {
            return backend
                .inner
                .write_text(WorkspaceFileWriteRequest {
                    path,
                    cwd: Some("/".into()),
                    ..request
                })
                .await;
        }
    };
    let parent = Path::new(&path).parent().unwrap_or_else(|| Path::new("/"));
    let encoded = base64::engine::general_purpose::STANDARD.encode(request.content);
    let output = backend.backend.exec(ContainerExecRequest {
        call_id: None,
        command: format!(
            "mkdir -p -- {parent} && {{ {prefix}printf '%s' {encoded} | base64 -d {redirect} {path}; }}",
            parent = shell_quote_word(&parent.to_string_lossy()),
            encoded = shell_quote_word(&encoded), path = shell_quote_word(&path),
        ),
        cwd: Some("/".into()), timeout_secs: Some(20),
        output_bytes_cap: None, cancellation_token: None,
    }).await.map_err(|error| file_error("write_file", error))?;
    if output.status != 0 {
        return Err(file_error("write_file", output.stderr));
    }
    Ok(())
}
