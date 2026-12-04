//! 保持原始补丁格式，由 SDK 解析；修改路径由容器工作区租约核验。
use super::MaiWorkspaceAccess;
use any_agent::{
    Tool, ToolDefinition,
    context::OpaquePayload,
    tool::{
        ToolOutput,
        opaque::{CallContext, ToolError},
    },
};
use pl_agent_tool::InputFormat;
use pl_tool_filesystem::apply_patch::{ApplyPatchTool, PatchContext, PatchExecutor};
use std::sync::Arc;

pub(super) struct PatchBinding<B> {
    definition: ToolDefinition,
    backend: Arc<B>,
    workspace: MaiWorkspaceAccess,
}

impl<B: PatchExecutor + 'static> PatchBinding<B> {
    pub(super) fn new(backend: Arc<B>, workspace: MaiWorkspaceAccess) -> Self {
        let tool = ApplyPatchTool::<FileLease<B>>::default();
        let definition = tool.definition();
        let InputFormat::Grammar {
            syntax,
            definition: grammar,
        } = definition.input()
        else {
            unreachable!("SDK apply_patch 必须声明原始 patch grammar");
        };
        let definition = ToolDefinition::grammar(
            definition.name(),
            format!("{} Wait for in-flight commands (close interactive stdin first) before patching. If workspace_busy, retry after they settle.", definition.description()),
            syntax.clone(),
            grammar.clone(),
        ).expect("复用 SDK 已验证的补丁语法");
        Self {
            definition,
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

impl<B: PatchExecutor + 'static> Tool for PatchBinding<B> {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;
    fn definition(&self) -> &ToolDefinition {
        &self.definition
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
            let _write = workspace.try_write(&context.cancellation)?;
            let cwd = workspace.root().to_string_lossy().into_owned();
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
                Ok(result) => output(result),
                Err(failure) => {
                    let output = output(&failure)?;
                    Err(ToolError::operation(failure, output))
                }
            }
        });
        task.await.map_err(ToolError::new)?
    }
}

fn output(value: impl serde::Serialize) -> Result<ToolOutput, ToolError> {
    let data = serde_json::to_value(value).map_err(ToolError::new)?;
    let text = pl_output::bounded_text(&data.to_string(), 64 * 1024, 0).text;
    Ok(ToolOutput::from_data(
        data,
        vec![any_agent::context::ContextContent::Text { text: text.into() }],
    ))
}
