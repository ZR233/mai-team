//! SDK 尚未覆盖的文本与目录读取能力，使用 SDK 已公开的 stat 值。

use std::future::Future;

use pl_tool_filesystem::StatBackend;
pub(crate) use pl_tool_filesystem::StatRequest;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceFileReadRequest {
    pub path: String,
    pub cwd: Option<String>,
}

/// 宿主授权后的容器文本与目录读取；不存在、拒绝访问和传输失败必须保持区别。
///
/// 实现必须约束词法路径和符号链接解析结果，不得把容器路径当作宿主路径读取。
pub(crate) trait WorkspaceFileReader:
    StatBackend + Clone + std::fmt::Debug + 'static
{
    fn default_cwd(&self) -> &str;
    fn read_text(
        &self,
        request: WorkspaceFileReadRequest,
    ) -> impl Future<Output = Result<String, Self::Error>> + Send;
    fn list(
        &self,
        request: WorkspaceFileListRequest,
    ) -> impl Future<Output = Result<WorkspaceFileListResult, Self::Error>> + Send;
}
