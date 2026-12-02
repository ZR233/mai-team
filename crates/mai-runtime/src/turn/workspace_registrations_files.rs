//! JSON 文本读取采用 typed author；原始 patch 直接进入 SDK 的 grammar 工具。

use super::{MaiWorkspaceAccess, files::WorkspaceFileReader, read};
use any_agent::{Tool, ToolDefinition, TypedTool};
use any_agent::{
    context::OpaquePayload,
    tool::{
        ToolOutput,
        opaque::{CallContext, ToolError},
    },
};
use pl_tool_filesystem::apply_patch::{ApplyPatchTool, PatchContext, PatchExecutor};
use std::sync::Arc;

pub(super) struct ReadBinding<B> {
    backend: Arc<B>,
    workspace: MaiWorkspaceAccess,
}
impl<B> ReadBinding<B> {
    pub(super) fn new(backend: Arc<B>, workspace: MaiWorkspaceAccess) -> Self {
        Self { backend, workspace }
    }
}

impl<B: WorkspaceFileReader> TypedTool for ReadBinding<B> {
    const NAME: &'static str = "read_file";
    const DESCRIPTION: &'static str = "按行读取已知文件路径的 UTF-8 文本。路径不确定时，用 list_files 在目标目录中查找；一个仓库视图中的路径可能不存在于另一视图。startLine 从 1 开始，maxLines 默认 200。每页在响应大小内返回完整行，使用 nextStartLine 继续读取。超过文件末尾返回空文本，endLine 为文件总行数。单行超过响应大小时，用 exec_command 读取片段。contentHash 是整个原文件的摘要。";
    type Args = read::ReadFileInput;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;
    async fn execute(
        &self,
        input: Self::Args,
        context: CallContext,
    ) -> Result<ToolOutput, ToolError> {
        let _read = self.workspace.read(&context.cancellation).await?;
        read::output(read::read_file(self.backend.as_ref(), input).await?)
    }
}

pub(super) struct ListBinding<B> {
    backend: Arc<B>,
    workspace: MaiWorkspaceAccess,
}
impl<B> ListBinding<B> {
    pub(super) fn new(backend: Arc<B>, workspace: MaiWorkspaceAccess) -> Self {
        Self { backend, workspace }
    }
}

impl<B: WorkspaceFileReader> TypedTool for ListBinding<B> {
    const NAME: &'static str = "list_files";
    const DESCRIPTION: &'static str = "列出工作区后代路径，可指定 glob 和 includeDirs。默认 100 条，最多 200 条；继续分页须原样使用 nextCursor，保持 path/cwd/glob/includeDirs 不变。命令或写操作会使游标失效。resultHash 是本页结果摘要；忽略规则可能隐藏 Git/build 内部路径，空结果不证明物理目录为空。";
    type Args = read::ListFilesInput;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;
    async fn execute(
        &self,
        input: Self::Args,
        context: CallContext,
    ) -> Result<ToolOutput, ToolError> {
        let _read = self.workspace.read(&context.cancellation).await?;
        read::output(read::list_files(self.backend.as_ref(), &self.workspace, input).await?)
    }
}

pub(super) struct PatchBinding<B> {
    tool: ApplyPatchTool<FileLease<B>>,
    backend: Arc<B>,
    workspace: MaiWorkspaceAccess,
}

impl<B> PatchBinding<B> {
    pub(super) fn new(backend: Arc<B>, workspace: MaiWorkspaceAccess) -> Self {
        Self {
            tool: ApplyPatchTool::default(),
            backend,
            workspace,
        }
    }
}

pub(super) struct FileLease<B>(Arc<B>);
impl<B: PatchExecutor> PatchExecutor for FileLease<B> {
    async fn execute_patch(
        &self,
        cwd: String,
        patch: &str,
    ) -> Result<pl_patch::PatchReport, pl_patch::PatchFailure> {
        self.0.execute_patch(cwd, patch).await
    }
}

impl<B: WorkspaceFileReader + PatchExecutor> Tool for PatchBinding<B> {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;
    fn definition(&self) -> &ToolDefinition {
        self.tool.definition()
    }

    async fn execute(
        &self,
        input: OpaquePayload,
        context: CallContext,
    ) -> Result<ToolOutput, ToolError> {
        self.workspace.check(&context.cancellation)?;
        if input.format() != "text/plain" || input.version() != 1 {
            return Err(ToolError::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "apply_patch 要求原始 text/plain v1 patch",
            )));
        }
        // 校验 grammar/domain 发生在 SDK 中；进入物理写入后必须保留写锁直到报告部分变更。
        let raw = input.content().to_owned();
        let backend = self.backend.clone();
        let workspace = self.workspace.clone();
        let task = tokio::spawn(async move {
            let _write = workspace.write(&context.cancellation).await?;
            let cwd = backend.default_cwd().to_owned();
            let tool = ApplyPatchTool::<FileLease<B>>::default();
            match tool
                .execute(
                    raw,
                    PatchContext {
                        backend: FileLease(backend),
                        cwd,
                    },
                )
                .await
            {
                Ok(output) => read::output(output),
                Err(failure) => {
                    let output = read::output(&failure)?;
                    Err(ToolError::operation(failure, output))
                }
            }
        });
        task.await.map_err(ToolError::new)?
    }
}
