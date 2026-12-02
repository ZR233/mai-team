//! 内部容器调用也使用同一个捕获与清理驱动，临时文件活到进程回收之后。

use tokio_util::sync::CancellationToken;

use crate::exec::ShellExecOptions;
use crate::{
    DockerClient, DockerError, ExecCaptureOptions, ExecOutput, MAX_EXEC_CAPTURE_BYTES, Result,
};

impl DockerClient {
    pub async fn exec_shell_env_with_cancel(
        &self,
        container_id: &str,
        command: &str,
        opts: &ShellExecOptions<'_>,
        cancellation_token: &CancellationToken,
    ) -> Result<ExecOutput> {
        let docker = self.clone();
        let container_id = container_id.to_owned();
        let command = command.to_owned();
        let cwd = opts.cwd.map(str::to_owned);
        let env = opts.env.to_owned();
        let timeout_secs = opts.timeout_secs;
        let cancellation = cancellation_token.child_token();
        let guard = cancellation.clone().drop_guard();
        let task = tokio::spawn(async move {
            let files = tempfile::tempdir()?;
            let stdout = files.path().join("stdout");
            let stderr = files.path().join("stderr");
            let output = docker
                .exec_shell_env_captured_with_cancel(
                    &container_id,
                    &command,
                    &ShellExecOptions {
                        cwd: cwd.as_deref(),
                        timeout_secs,
                        env: &env,
                    },
                    ExecCaptureOptions {
                        stdout_path: &stdout,
                        stderr_path: &stderr,
                        output_bytes_cap: MAX_EXEC_CAPTURE_BYTES as usize,
                    },
                    &cancellation,
                )
                .await?;
            if let Some(failure) = output.capture_failure {
                return Err(DockerError::CommandFailed(failure.message()));
            }
            // 内部 exec 原接口要求完整 UTF-8；损失性模型视图不能冒充内部传输结果。
            Ok(ExecOutput {
                status: output.output.status,
                stdout: String::from_utf8(tokio::fs::read(stdout).await?)?,
                stderr: String::from_utf8(tokio::fs::read(stderr).await?)?,
            })
        });
        let result = task
            .await
            .map_err(|error| DockerError::CommandFailed(error.to_string()))?;
        guard.disarm();
        result
    }
}
