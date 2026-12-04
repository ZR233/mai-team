//! 每次 CallContext 绑定独立 exec 身份，stdin capability 则共享 Thread 的真实进程所有者。

use any_agent::{Tool, ToolDefinition};
use any_agent::{
    context::{ContextContent, OpaquePayload, ResourceReference},
    thread::{
        ThreadError,
        cold::{ColdStoreError, OutputStorageFault, StorageFaultKind},
    },
    tool::{
        ToolOutput,
        opaque::{CallContext, ToolError},
    },
};
use futures::future::Either;
use pl_tool_command::{
    exec::{ExecContext, ExecError, ExecOutcome, ExecTool},
    process::{CommandCaptureStream, ProcessExecutor, ProcessInput},
    write_stdin::{InputOutcome, StdinContext, StdinError, StdinResult, WriteStdinTool},
};
use std::{future::Future, path::Path, sync::Arc};

use super::MaiWorkspaceAccess;
#[path = "workspace_output_retry.rs"]
mod retry;

/// 单个 Thread 的进程工厂；每个回执只能创建一次 exec，stdin 必须指向同一个所有者。
pub(crate) trait CommandCapabilities:
    Clone + std::fmt::Debug + Send + Sync + 'static
{
    type Executor: ProcessExecutor;
    type Input: ProcessInput;
    fn invocation(&self, receipt: String) -> Self::Executor;
    fn input(&self) -> Self::Input;
}

/// 保留原命令的确认前缀；失败必须保留源文件，并保留 typed 存储故障。
pub(crate) trait CommandCaptureArchive: std::fmt::Debug + Send + Sync + 'static {
    fn retain(
        &self,
        source: &Path,
        confirmed_bytes: u64,
    ) -> impl Future<Output = Result<ResourceReference, ToolError>> + Send;
}

pub(super) struct ExecBinding<B, A> {
    definition: ToolDefinition,
    backend: B,
    archive: Arc<A>,
    workspace: MaiWorkspaceAccess,
}

impl<B, A> ExecBinding<B, A> {
    pub(super) fn new(backend: B, archive: Arc<A>, workspace: MaiWorkspaceAccess) -> Self {
        let definition = pl_tool_command::exec::exec_definition_for_domains(["workspace"]);
        let mut schema = definition
            .output_schema()
            .expect("SDK exec 声明结果 schema")
            .clone();
        // Mai 的产物收据是 SDK 程序结果的显式扩展，不能违反其 additionalProperties 约束。
        schema["oneOf"][0]["properties"]["outputArtifacts"] = serde_json::json!({
            "type":"array", "items":{"type":"object"}
        });
        Self {
            definition: definition
                .with_output_schema(schema)
                .expect("Mai 产物扩展是有效 JSON schema"),
            backend,
            archive,
            workspace,
        }
    }
}

impl<B: CommandCapabilities, A: CommandCaptureArchive> Tool for ExecBinding<B, A> {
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
        let raw = json_text(&input)?.to_owned();
        self.workspace.check(&context.cancellation)?;
        let receipt = receipt(&context);
        let archive = self.archive.clone();
        let backend = self.backend.clone();
        let workspace = self.workspace.clone();
        let definition = self.definition.clone();
        let cancellation = context.cancellation.child_token();
        let guard = cancellation.clone().drop_guard();
        // 取消调用者只触发停止；独立任务继续持有工作区写锁直到回收和归档完成。
        let task = tokio::spawn(async move {
            // 无效输入不得改变工作区游标或创建进程。
            pl_tool_command::exec::parse_and_validate_exec_input(&raw).map_err(input_error)?;
            let _lock = if workspace.is_readonly() {
                // 审查工作区由容器只读挂载，保留用于查询和诊断的命令入口。
                Either::Left(workspace.read(&cancellation).await?)
            } else {
                Either::Right(workspace.write(&cancellation).await?)
            };
            let result = ExecTool::new(definition)
                .execute(
                    raw,
                    ExecContext {
                        process: backend.invocation(receipt.clone()),
                        cancellation,
                    },
                )
                .await
                .map_err(|error| match error {
                    ExecError::InvalidInput(error) => input_error(error),
                    ExecError::Process(error) => ToolError::new(error),
                })?;
            let mut resources = Vec::new();
            let mut archive_error = None;
            for (stream, source) in [
                (CommandCaptureStream::Stdout, &result.snapshot.capture_file),
                (
                    CommandCaptureStream::Stderr,
                    &result.snapshot.stderr_capture_file,
                ),
            ] {
                let Some(bytes) = result.snapshot.confirmed_bytes(stream) else {
                    continue;
                };
                match archive.retain(source, bytes).await {
                    Ok(reference) => resources.push((stream, reference)),
                    Err(error) => {
                        let error = retry::attach(error, archive.clone(), &context, source, bytes);
                        if archive_error.is_none() {
                            archive_error = Some(error);
                        }
                    }
                }
            }
            let projection = result
                .result_with_execution(&resources, Some(&receipt), None, workspace.root().to_str())
                .map_err(ToolError::new)?;
            let mut data = projection.data().expect("SDK exec 总是提供程序值").clone();
            data["outputArtifacts"] = serde_json::json!(result.snapshot.output_artifacts);
            let mut details = projection
                .details()
                .expect("SDK exec 总是提供捕获事实")
                .clone();
            details["command"]["outputArtifacts"] =
                serde_json::json!(result.snapshot.output_artifacts);
            let mut content = projection
                .content()
                .iter()
                .map(|text| ContextContent::Text {
                    text: text.as_str().into(),
                })
                .collect::<Vec<_>>();
            if !result.snapshot.output_artifacts.is_empty() {
                content.push(ContextContent::Text {
                    text: serde_json::json!({"outputArtifacts": result.snapshot.output_artifacts})
                        .to_string()
                        .into(),
                });
            }
            content.extend(
                resources
                    .iter()
                    .map(|(_, reference)| ContextContent::Resource {
                        reference: reference.clone(),
                    }),
            );
            let output = ToolOutput::from_data(data, content).with_details(details);
            if let Some(error) = archive_error {
                return Err(error.with_output(output));
            }
            match result.outcome() {
                ExecOutcome::Succeeded => Ok(output),
                ExecOutcome::Cancelled => {
                    Err(ToolError::new(ThreadError::Cancelled).with_output(output))
                }
                ExecOutcome::OutputLimit(limit) => Err(ToolError::operation(
                    CommandFailure::OutputLimit {
                        limit_bytes: limit.limit_bytes,
                        charged_bytes: limit.charged_bytes,
                        refused_bytes: limit.refused_bytes,
                    },
                    output,
                )),
                ExecOutcome::CaptureFailed => Err(ToolError::new(OutputStorageFault::new(
                    StorageFaultKind::WriteFailed,
                    Arc::new(ColdStoreError {
                        source: Box::new(CommandFailure::Capture(result.snapshot.message.clone())),
                    }),
                ))
                .with_output(output)),
                ExecOutcome::Failed => Err(ToolError::operation(
                    CommandFailure::Failed {
                        exit_code: result.snapshot.exit_code,
                        signal: result.snapshot.signal,
                        detail: result.snapshot.message.clone(),
                    },
                    output,
                )),
            }
        });
        let result = task.await.map_err(ToolError::new)?;
        guard.disarm();
        result
    }
}

pub(super) struct StdinBinding<B> {
    definition: ToolDefinition,
    backend: B,
    workspace: MaiWorkspaceAccess,
}

impl<B> StdinBinding<B> {
    pub(super) fn new(backend: B, workspace: MaiWorkspaceAccess) -> Self {
        let definition = pl_tool_command::write_stdin::write_stdin_definition();
        let mut schema = definition
            .output_schema()
            .expect("stdin SDK 结果 schema")
            .clone();
        schema["oneOf"][0]["properties"]["outputArtifacts"] =
            serde_json::json!({"type": "array", "items": {"type": "object"}});
        Self {
            definition: definition
                .with_output_schema(schema)
                .expect("stdin 产物扩展是有效 JSON schema"),
            backend,
            workspace,
        }
    }
}

impl<B: CommandCapabilities> Tool for StdinBinding<B> {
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
        let raw = json_text(&input)?.to_owned();
        let result = WriteStdinTool::new(self.definition.clone())
            .execute(
                raw,
                StdinContext {
                    processes: self.backend.input(),
                    cancellation: context.cancellation.clone(),
                },
            )
            .await
            .map_err(|error| match error {
                StdinError::InvalidInput(error) => input_error(error),
                StdinError::Process(error) => ToolError::new(error),
                StdinError::Cancelled => ToolError::new(ThreadError::Cancelled),
            })?;
        let sdk_output = result.result(Some(&receipt(&context)));
        let output = match &result {
            StdinResult::Observed { snapshot, .. } if !snapshot.output_artifacts.is_empty() => {
                let mut data = sdk_output.data().expect("SDK stdin 观察包含结果").clone();
                data["outputArtifacts"] = serde_json::json!(snapshot.output_artifacts);
                ToolOutput::json(data)
            }
            StdinResult::Terminal { .. } | StdinResult::Observed { .. } => ToolOutput::new(
                sdk_output.map_content(|text| ContextContent::Text { text: text.into() }),
            ),
        };
        match result {
            StdinResult::Terminal { .. } => Ok(output),
            StdinResult::Observed { outcome, .. } => match outcome {
                InputOutcome::Complete => Ok(output),
                InputOutcome::Cancelled => {
                    Err(ToolError::new(ThreadError::Cancelled).with_output(output))
                }
                InputOutcome::Incomplete => {
                    Err(ToolError::new(CommandFailure::InputIncomplete).with_output(output))
                }
            },
        }
    }
}

pub(super) fn requests_background(input: &OpaquePayload) -> bool {
    pl_tool_command::exec::parse_and_validate_exec_input(input.content())
        .is_ok_and(|input| input.as_input().background)
}

fn receipt(context: &CallContext) -> String {
    context
        .tasks
        .as_ref()
        .map(|tasks| tasks.current_task_id().to_owned())
        .unwrap_or_else(|| context.call_id.clone())
}

fn json_text(input: &OpaquePayload) -> Result<&str, ToolError> {
    if input.format() != "application/json" || input.version() != 1 {
        return Err(ToolError::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "命令工具要求 application/json v1",
        )));
    }
    Ok(input.content())
}

fn input_error(error: pl_tool_command::process::input::ExecInputError) -> ToolError {
    match error.diagnostic_data() {
        Ok(data) => ToolError::new(error).with_output(ToolOutput::json(data)),
        Err(error) => ToolError::new(error),
    }
}

#[derive(Debug, thiserror::Error)]
enum CommandFailure {
    #[error(
        "命令输出达到 {limit_bytes} 字节上限，已计费 {charged_bytes:?}，拒绝 {refused_bytes:?}"
    )]
    OutputLimit {
        limit_bytes: u64,
        charged_bytes: Option<u64>,
        refused_bytes: Option<u64>,
    },
    #[error("命令退出：exitCode={exit_code:?}, signal={signal:?}: {detail}")]
    Failed {
        exit_code: Option<i32>,
        signal: Option<i32>,
        detail: String,
    },
    #[error("命令捕获未能可靠保存：{0}")]
    Capture(String),
    #[error("stdin 未完整受理；后续操作须核对已接纳字节数")]
    InputIncomplete,
}
