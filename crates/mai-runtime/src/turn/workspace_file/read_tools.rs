//! 保留产品 read_file/list_files 输入与输出；声明、JSON 解码和调度使用 PL typed 边界。

mod pagination;

use std::sync::Arc;

use pl_agent_tool::{ToolHandle, typed::TypedTool};
use pl_core::tool::opaque::{CallContext, Registration, ToolAuthorization, ToolError};
use pl_tool::{
    binding::{ToolCallPolicy, prepare_json_tool, prepare_registration},
    invocation::WorkspaceInvocation,
    workspace_file::{WorkspaceFileBackend, WorkspaceFileReadRequest, WorkspaceFileStatRequest},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{MaiWorkspaceFileBackend, directory::DirectoryQuery, file_error};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ReadFileInput {
    /// UTF-8 文件路径，绝对路径或相对 cwd 的路径。
    path: String,
    /// 相对 agent root 的工作目录，也可使用授权域内绝对路径。
    cwd: Option<String>,
    /// 从 1 开始的源文件行号；默认为 1。
    #[schemars(range(min = 1))]
    start_line: Option<usize>,
    /// 最多返回的源文件行数；默认 200，最大 500。
    #[schemars(range(min = 1, max = 500))]
    max_lines: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReadFileOutput {
    path: String,
    start_line: usize,
    end_line: usize,
    next_start_line: Option<usize>,
    content_hash: String,
    text: String,
}

pub(super) struct ReadFile(pub(super) Arc<MaiWorkspaceFileBackend>);

impl TypedTool for ReadFile {
    const NAME: &'static str = "read_file";
    const DESCRIPTION: &'static str = "Read a UTF-8 text file by 1-based source lines. Use startLine and nextStartLine for deterministic paging; each call returns at most 500 lines. Reads are confined to the frozen agent workspace, reference roots and project view; symbolic links are rejected.";
    type Args = ReadFileInput;
    type Context = WorkspaceInvocation;
    type Output = ReadFileOutput;
    type Error = pl_protocol::PureError;

    async fn execute(
        &self,
        input: Self::Args,
        context: Self::Context,
    ) -> Result<Self::Output, Self::Error> {
        let start_line = input.start_line.unwrap_or(1);
        let max_lines = input.max_lines.unwrap_or(200);
        if start_line == 0 || !(1..=500).contains(&max_lines) {
            return Err(file_error(
                "startLine 必须从 1 开始，maxLines 必须在 1..=500 之间",
            ));
        }
        if context.cancellation.is_cancelled() {
            return Err(file_error("文件读取已取消"));
        }
        let stat = match self
            .0
            .stat(WorkspaceFileStatRequest {
                path: input.path.clone(),
                cwd: input.cwd.clone(),
            })
            .await
        {
            Ok(stat) => stat,
            Err(error) => {
                let name = input
                    .path
                    .rsplit('/')
                    .find(|part| !part.is_empty())
                    .unwrap_or("");
                let candidates = self
                    .0
                    .list_names(
                        DirectoryQuery {
                            path: ".",
                            cwd: None,
                            glob: &format!("**/{name}"),
                            include_dirs: false,
                        },
                        &context.cancellation,
                    )
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|path| path.rsplit('/').next() == Some(name))
                    .take(5)
                    .collect::<Vec<_>>();
                return Err(file_error(format!(
                    "{error}; recovery={}",
                    serde_json::json!({"candidatePaths":candidates})
                )));
            }
        };
        if !stat.is_file {
            return Err(file_error("read_file 只能读取普通文件"));
        }
        let content = self
            .0
            .read_text(WorkspaceFileReadRequest {
                path: input.path.clone(),
                cwd: input.cwd,
            })
            .await?;
        if context.cancellation.is_cancelled() {
            return Err(file_error("文件读取已取消"));
        }
        let start = if start_line == 1 {
            0
        } else {
            content
                .match_indices('\n')
                .nth(start_line - 2)
                .map(|(offset, _)| offset + 1)
                .ok_or_else(|| file_error(format!("源文件没有第 {start_line} 行")))?
        };
        let text = content[start..]
            .split_inclusive('\n')
            .take(max_lines)
            .collect::<String>();
        let returned_lines = text.lines().count();
        let end_line = start_line.saturating_add(returned_lines).saturating_sub(1);
        Ok(ReadFileOutput {
            path: input.path,
            start_line,
            end_line,
            next_start_line: (start + text.len() < content.len())
                .then_some(end_line.saturating_add(1)),
            content_hash: pl_core::context::content_hash(content.as_bytes()),
            text,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ListFilesInput {
    /// 目录路径；省略或空白使用当前工作目录。
    path: Option<String>,
    /// 相对 agent root 的工作目录，也可使用授权域内绝对路径。
    cwd: Option<String>,
    /// 可选 glob；省略或空白使用 *。
    glob: Option<String>,
    /// 默认 100，每页最多 200 项。
    #[schemars(range(min = 1, max = 200))]
    limit: Option<usize>,
    /// 上一页的 nextCursor；除 limit 外其余筛选条件必须保持一致。
    cursor: Option<String>,
    /// 是否包含目录项，默认 false。
    include_dirs: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListFilesOutput {
    path: String,
    glob: String,
    include_dirs: bool,
    files: Vec<String>,
    count: usize,
    next_cursor: Option<String>,
    cursor_reset: bool,
    result_hash: String,
}

pub(super) struct ListFiles(pub(super) Arc<MaiWorkspaceFileBackend>);

impl TypedTool for ListFiles {
    const NAME: &'static str = "list_files";
    const DESCRIPTION: &'static str = "List descendants with an optional glob. Omit path or use `.` for the current workspace root. Reuse nextCursor with unchanged path, cwd, glob and includeDirs; limit may change. Changed directory entries reset pagination. Internal Git/build paths and symbolic links are filtered. A missing or empty directory returns an empty list; an empty list does not prove the physical directory is empty. Only frozen workspace/reference/project read roots are accessible.";
    type Args = ListFilesInput;
    type Context = WorkspaceInvocation;
    type Output = ListFilesOutput;
    type Error = pl_protocol::PureError;

    async fn execute(
        &self,
        input: Self::Args,
        context: Self::Context,
    ) -> Result<Self::Output, Self::Error> {
        let path = input
            .path
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| ".".into());
        let glob = input
            .glob
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "*".into());
        let limit = input.limit.unwrap_or(100);
        let include_dirs = input.include_dirs.unwrap_or(false);
        if !(1..=200).contains(&limit) {
            return Err(file_error("limit 必须在 1..=200 之间"));
        }
        let files = self
            .0
            .list_names(
                DirectoryQuery {
                    path: &path,
                    cwd: input.cwd.as_deref(),
                    glob: &glob,
                    include_dirs,
                },
                &context.cancellation,
            )
            .await?;
        let key = pl_core::context::content_hash(
            serde_json::json!({"path":path,"cwd":input.cwd,"glob":glob,"includeDirs":include_dirs,
            "root":self.0.root,"agent":self.0.lease.agent_id(),"generation":self.0.lease.generation()})
            .to_string()
            .as_bytes(),
        );
        let snapshot = pl_core::context::content_hash(serde_json::to_string(&files)?.as_bytes());
        let (offset, reset) = pagination::resolve(input.cursor.as_deref(), &key, &snapshot)?;
        let end = offset.saturating_add(limit).min(files.len());
        let selected = files.get(offset..end).unwrap_or_default().to_vec();
        let result_hash =
            pl_core::context::content_hash(serde_json::to_string(&selected)?.as_bytes());
        Ok(ListFilesOutput {
            path,
            glob,
            include_dirs,
            count: selected.len(),
            files: selected,
            next_cursor: (end < files.len()).then(|| pagination::encode(&key, &snapshot, end)),
            cursor_reset: reset,
            result_hash,
        })
    }
}

/// 读取工具无须写权限；使用与 patch 相同的冻结工作区授权身份。
pub(crate) fn registrations(
    backend: Arc<MaiWorkspaceFileBackend>,
    authorization: ToolAuthorization,
) -> crate::Result<Vec<Registration>> {
    Ok(vec![
        register(ReadFile(backend.clone()), authorization.clone())?,
        register(ListFiles(backend), authorization)?,
    ])
}

fn register<T>(author: T, authorization: ToolAuthorization) -> crate::Result<Registration>
where
    T: TypedTool<Context = WorkspaceInvocation, Error = pl_protocol::PureError>,
    T::Output: Serialize + JsonSchema,
{
    let adapter = prepare_json_tool::<T>(CallContext::into, ToolError::new)
        .and_then(|adapter| adapter.with_output_schema())
        .map_err(|error| crate::RuntimeError::InvalidInput(error.to_string()))?;
    let prepared = prepare_registration(
        T::NAME,
        adapter.definition(),
        ToolCallPolicy::DirectAndProgrammatic,
    )
    .map_err(|error| crate::RuntimeError::InvalidInput(error.to_string()))?;
    Ok(prepared
        .attach(ToolHandle::new(adapter.attach(author)))
        .with_authorization(authorization)
        .with_exposure(pl_core::tool::opaque::ToolExposure::Dual { parallel: true }))
}
