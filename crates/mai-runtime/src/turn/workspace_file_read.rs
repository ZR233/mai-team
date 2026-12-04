//! 产品文件读取的行分页、路径恢复提示、目录游标和内容摘要。

use super::{
    MaiWorkspaceAccess,
    files::{StatRequest, WorkspaceFileListRequest, WorkspaceFileReadRequest, WorkspaceFileReader},
};
use any_agent::{
    context::content_hash,
    tool::{ToolOutput, opaque::ToolError},
};
use base64::Engine;
use pl_output::text::{line_end_byte_offset, line_start_byte_offset, logical_line_count};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

const MODEL_PREVIEW_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReadFileInput {
    pub path: String,
    pub cwd: Option<String>,
    /// 第一行的行号，从 1 开始。超出文件末尾时返回空页。
    #[schemars(range(min = 1))]
    pub start_line: Option<usize>,
    /// 最多返回的行数，默认 200。预览预算较小时返回较少的完整行。
    #[schemars(range(min = 1))]
    pub max_lines: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReadFileOutput {
    path: String,
    start_line: usize,
    end_line: usize,
    next_start_line: Option<usize>,
    content_hash: String,
    text: String,
}

pub(super) async fn read_file<B: WorkspaceFileReader>(
    backend: &B,
    input: ReadFileInput,
) -> Result<ReadFileOutput, ToolError> {
    let start_line = input.start_line.unwrap_or(1);
    let max_lines = input.max_lines.unwrap_or(200);
    if start_line == 0 || max_lines == 0 {
        return Err(invalid("startLine 和 maxLines 必须为正整数"));
    }
    let stat = backend
        .stat_optional(StatRequest {
            path: input.path.clone(),
            cwd: input.cwd.clone(),
        })
        .await;
    let stat = match stat {
        Ok(Some(stat)) => stat,
        result => {
            let candidates = backend
                .list(WorkspaceFileListRequest {
                    path: ".".into(),
                    cwd: None,
                    glob: format!("**/{}", file_name(&input.path).unwrap_or("")),
                    max_files: 5,
                    include_dirs: false,
                })
                .await
                .map(|result| {
                    result
                        .files
                        .into_iter()
                        .filter(|path| file_name(path) == file_name(&input.path))
                        .take(5)
                        .map(|path| path.strip_prefix("./").unwrap_or(&path).replace('\\', "/"))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let detail = match result {
                Ok(None) => format!("文件不存在：{}", input.path),
                Err(error) => error.to_string(),
                Ok(Some(_)) => unreachable!(),
            };
            return Err(invalid(format!(
                "{detail}; recovery={}",
                json!({"candidatePaths": candidates})
            )));
        }
    };
    if !stat.is_file {
        return Err(invalid("read_file 只读取普通文件"));
    }
    let content = backend
        .read_text(WorkspaceFileReadRequest {
            path: input.path.clone(),
            cwd: input.cwd,
        })
        .await
        .map_err(ToolError::new)?;
    let start = line_start_byte_offset(&content, start_line).unwrap_or(content.len());
    let requested_end = line_end_byte_offset(&content, start, Some(max_lines));
    let mut page = ReadFileOutput {
        path: input.path,
        start_line,
        end_line: usize::MAX,
        next_start_line: Some(usize::MAX),
        content_hash: content_hash(content.as_bytes()),
        text: String::new(),
    };
    // 模型通过 JSON 预览读取。为响应元数据保留空间，页边界停在可以完整返回的最后一行。
    let metadata_bytes = serde_json::to_vec(&page).map_err(ToolError::new)?.len();
    let mut remaining_bytes = MODEL_PREVIEW_BYTES.saturating_sub(metadata_bytes);
    let mut last_complete_line = start;
    let mut end = requested_end;
    for (offset, ch) in content[start..requested_end].char_indices() {
        let json_bytes = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{0008}' | '\u{000c}' => 2,
            ch if ch <= '\u{001f}' => 6,
            ch => ch.len_utf8(),
        };
        if json_bytes > remaining_bytes {
            if last_complete_line == start {
                return Err(invalid("单行超过 read_file 的返回大小"));
            }
            end = last_complete_line;
            break;
        }
        remaining_bytes -= json_bytes;
        if ch == '\n' {
            last_complete_line = start + offset + 1;
        }
    }
    let text = &content[start..end];
    let lines = logical_line_count(text);
    page.end_line = if lines == 0 {
        logical_line_count(&content)
    } else {
        start_line.saturating_add(lines - 1)
    };
    page.next_start_line = (end < content.len()).then_some(page.end_line.saturating_add(1));
    page.text = text.to_owned();
    Ok(page)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ListFilesInput {
    pub path: Option<String>,
    pub cwd: Option<String>,
    pub glob: Option<String>,
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub include_dirs: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListFilesOutput {
    path: String,
    glob: String,
    include_dirs: bool,
    files: Vec<String>,
    count: usize,
    next_cursor: Option<String>,
    cursor_reset: bool,
    result_hash: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cursor {
    kind: String,
    key: String,
    offset: usize,
}

pub(super) async fn list_files<B: WorkspaceFileReader>(
    backend: &B,
    workspace: &MaiWorkspaceAccess,
    input: ListFilesInput,
) -> Result<ListFilesOutput, ToolError> {
    let path = input
        .path
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| ".".into());
    let glob = input
        .glob
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "*".into());
    let include_dirs = input.include_dirs.unwrap_or(false);
    let limit = input.limit.unwrap_or(100);
    if !(1..=200).contains(&limit) {
        return Err(invalid("limit 必须为 1..=200"));
    }
    let key = content_hash(
        json!({
            "path": path, "cwd": input.cwd, "glob": glob,
            "includeDirs": include_dirs, "revision": workspace.revision(),
        })
        .to_string()
        .as_bytes(),
    );
    let mut offset = 0;
    let mut reset = false;
    if let Some(cursor) = input.cursor.filter(|value| !value.trim().is_empty()) {
        let parsed = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(cursor)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Cursor>(&bytes).ok());
        match parsed {
            Some(cursor) if cursor.kind == "list" && cursor.key == key => offset = cursor.offset,
            Some(_) => return Err(invalid("cursor 不属于当前请求，或工作区已经改变")),
            None => reset = true,
        }
    }
    let result = backend
        .list(WorkspaceFileListRequest {
            path: path.clone(),
            cwd: input.cwd,
            glob: glob.clone(),
            max_files: offset.saturating_add(limit).saturating_add(1),
            include_dirs,
        })
        .await
        .map_err(ToolError::new)?;
    let end = offset.saturating_add(limit).min(result.files.len());
    let files = result.files.get(offset..end).unwrap_or_default().to_vec();
    let next_cursor = if end < result.files.len() || result.truncated {
        Some(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&Cursor {
                    kind: "list".into(),
                    key,
                    offset: end,
                })
                .map_err(ToolError::new)?,
            ),
        )
    } else {
        None
    };
    Ok(ListFilesOutput {
        path,
        glob,
        include_dirs,
        count: files.len(),
        next_cursor,
        cursor_reset: reset,
        result_hash: content_hash(
            serde_json::to_string(&files)
                .map_err(ToolError::new)?
                .as_bytes(),
        ),
        files,
    })
}

pub(super) fn output(value: impl Serialize) -> Result<ToolOutput, ToolError> {
    let data = serde_json::to_value(value).map_err(ToolError::new)?;
    let text = pl_output::bounded_text(&data.to_string(), MODEL_PREVIEW_BYTES, 0).text;
    Ok(ToolOutput::from_data(
        data,
        vec![any_agent::context::ContextContent::Text {
            text: Arc::from(text),
        }],
    ))
}

fn file_name(path: &str) -> Option<&str> {
    path.rsplit(['/', '\\']).find(|part| !part.is_empty())
}
fn invalid(error: impl std::fmt::Display) -> ToolError {
    ToolError::new(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        error.to_string(),
    ))
}
