//! Mai 输出产物与容器可读路径；捕获只由 Docker 驱动写入一份。

use mai_docker::ProcessCapturePaths;
use mai_references::AgentEnvironmentLease;
use pl_tool_command::process::{CommandCaptureStream, CommandOutputSnapshot};
use uuid::Uuid;

use super::container::{MaiToolOutputCapture, MaiToolOutputStreamSizes};
use crate::{AgentRuntime, Result, RuntimeError};

pub(super) struct CommandCapture {
    pub(super) paths: ProcessCapturePaths,
    capture: MaiToolOutputCapture,
}

pub(super) async fn prepare(
    runtime: &AgentRuntime,
    lease: &AgentEnvironmentLease,
    receipt: &str,
    command: &str,
    workspace_root: &std::path::Path,
) -> Result<CommandCapture> {
    let stdout_id = Uuid::new_v4().to_string();
    let stderr_id = Uuid::new_v4().to_string();
    let capture = MaiToolOutputCapture::prepare(
        &runtime.artifact_files_root,
        &lease.agent_id().to_string(),
        receipt,
        &stdout_id,
        &stderr_id,
        command,
    )
    .await?;
    let root = workspace_root
        .join(".mai-tool-output")
        .join(Uuid::new_v4().to_string());
    Ok(CommandCapture {
        paths: ProcessCapturePaths {
            stdout: capture.stdout_path().to_owned(),
            stderr: capture.stderr_path().to_owned(),
            model_stdout: root.join("stdout.log"),
            model_stderr: root.join("stderr.log"),
        },
        capture,
    })
}

impl CommandCapture {
    pub(super) async fn finish(
        self,
        runtime: &AgentRuntime,
        lease: &AgentEnvironmentLease,
        mut snapshot: CommandOutputSnapshot,
    ) -> Result<CommandOutputSnapshot> {
        let stdout_bytes = snapshot
            .confirmed_bytes(CommandCaptureStream::Stdout)
            .ok_or_else(|| invalid("stdout 捕获长度未知"))?;
        let stderr_bytes = snapshot
            .confirmed_bytes(CommandCaptureStream::Stderr)
            .ok_or_else(|| invalid("stderr 捕获长度未知"))?;
        // 先记录实际保留产物；租约撤销后仍归档旧 generation 的文件，绝不切换到新容器。
        snapshot.output_artifacts = self
            .capture
            .collect_artifacts(
                lease.agent_id(),
                MaiToolOutputStreamSizes {
                    stdout_bytes,
                    stderr_bytes,
                },
            )
            .await?
            .into_iter()
            .map(serde_json::to_value)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(invalid)?;
        // artifact 目录不为零字节流建立产物记录，但 SDK 归档仍需有真实的空捕获文件。
        for (path, length) in [
            (&self.paths.stdout, stdout_bytes),
            (&self.paths.stderr, stderr_bytes),
        ] {
            if length == 0 {
                tokio::fs::write(path, []).await?;
            }
        }
        if !lease.is_revoked() {
            // 绝对路径固定在本 Thread 的工作区内，不受 exec 的 cwd 改变影响。
            for (source, target) in [
                (&self.paths.stdout, &self.paths.model_stdout),
                (&self.paths.stderr, &self.paths.model_stderr),
            ] {
                runtime
                    .deps
                    .docker
                    .copy_to_container(
                        lease.container_id(),
                        source,
                        target
                            .to_str()
                            .ok_or_else(|| invalid("输出路径必须是 UTF-8"))?,
                    )
                    .await?;
            }
        }
        Ok(snapshot)
    }
}

fn invalid(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::InvalidInput(error.to_string())
}

impl super::workspace_registrations::CommandCaptureArchive
    for crate::thread_resources::MaiResourceStore
{
    async fn retain(
        &self,
        source: &std::path::Path,
        confirmed_bytes: u64,
    ) -> std::result::Result<
        any_agent::context::ResourceReference,
        any_agent::tool::opaque::ToolError,
    > {
        use any_agent::tool::opaque::ToolError;
        let length = tokio::fs::metadata(source)
            .await
            .map_err(|error| {
                ToolError::new(any_agent::thread::cold::OutputStorageFault::new(
                    any_agent::thread::cold::StorageFaultKind::BlobFailed,
                    std::sync::Arc::new(any_agent::thread::cold::ColdStoreError {
                        source: Box::new(error),
                    }),
                ))
            })?
            .len();
        if length != confirmed_bytes {
            return Err(ToolError::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "捕获文件长度与确认前缀不一致，拒绝归档未确认字节",
            )));
        }
        self.retain_command_capture(source)
            .await
            .map_err(|error| error.tool_error())
    }
}
