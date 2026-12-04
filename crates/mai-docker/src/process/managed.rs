//! 托管 Docker 子进程与两条原始捕获流。

use std::{
    io,
    process::{ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use pl_tool::command::{
    CommandExit, CommandIo, CommandReader, CommandSpawnRequest, CommandWaitError,
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};
use tokio_util::{io::StreamReader, sync::CancellationToken};

use crate::{
    DockerClient, DockerError, Result,
    capture::{ContainerTerminationOutcome, terminate_exec_with},
    exec::managed_exec_pid_file,
};

/// 已启动的物理命令。宿主必须在同一租约内等待 `finish`，并将管道交给唯一进程管理器。
pub struct DockerCommand {
    child: Child,
    docker: DockerClient,
    container: String,
    gate: String,
    host_pid: Option<u32>,
    io: CommandIo,
    drained: [CancellationToken; 2],
}

impl DockerClient {
    /// 启动一个已授权的容器命令。任何 PID 字符串均不用于构造物理终止路径。
    pub async fn spawn_managed(
        &self,
        container: String,
        request: CommandSpawnRequest,
    ) -> Result<DockerCommand> {
        let check = || {
            request
                .start_control
                .check()
                .map_err(|e| DockerError::CommandFailed(e.to_string()))
        };
        check()?;
        let mut startup = super::capture_start::CaptureStartup::new();
        let (stdout_file, stderr_file) = startup.open(&request.output_target).await?;
        let gate = format!(
            "{}.gate",
            managed_exec_pid_file(&uuid::Uuid::new_v4().to_string())?
        );
        let mut command = Command::new(&self.binary);
        command.arg("exec");
        if request.interactive {
            command.arg("-i");
        }
        command
            .args(["-w", &request.cwd, &container, "/bin/sh"])
            .args([
                "-c",
                super::handshake::LAUNCH,
                "mai-managed-exec",
                &gate,
                "/bin/sh",
                "-c",
                &request.command,
            ])
            .stdin(if request.interactive {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);

        check()?;
        request.start_control.mark_start_attempted();
        let mut child = match super::spawn(&mut command) {
            Ok(child) => child,
            Err(error) => {
                request.start_control.confirm_not_started();
                return Err(error.into());
            }
        };
        startup.spawned();
        let host_pid = child.id();
        let drained = [CancellationToken::new(), CancellationToken::new()];
        let budget = Arc::new(AtomicU64::new(request.capture_limit_bytes));
        let stdin = child.stdin.take().map(|stdin| Box::pin(stdin) as _);
        let stdout = Some(capture(
            child.stdout.take().expect("stdout 管道"),
            stdout_file,
            budget.clone(),
            &drained[0],
        ));
        let stderr = Some(capture(
            child.stderr.take().expect("stderr 管道"),
            stderr_file,
            budget,
            &drained[1],
        ));
        Ok(DockerCommand {
            child,
            docker: self.clone(),
            container,
            gate,
            host_pid,
            io: CommandIo {
                stdin,
                stdout,
                stderr,
            },
            drained,
        })
    }
}

impl DockerCommand {
    pub fn take_io(&mut self) -> (Option<u32>, CommandIo) {
        (
            self.host_pid,
            CommandIo {
                stdin: self.io.stdin.take(),
                stdout: self.io.stdout.take(),
                stderr: self.io.stderr.take(),
            },
        )
    }

    /// 取消是清理请求；只有容器和 Docker 客户端已停止且两个捕获流结束才确认完成。
    pub async fn finish(
        mut self,
        cancellation: CancellationToken,
    ) -> std::result::Result<CommandExit, CommandWaitError> {
        let settled = async {
            let status = self.child.wait().await?;
            tokio::join!(self.drained[0].cancelled(), self.drained[1].cancelled());
            Ok::<ExitStatus, io::Error>(status)
        };
        let status = tokio::select! {
            biased;
            () = cancellation.cancelled() => None,
            result = settled => Some(result),
        };
        let status = match status {
            Some(Ok(status)) => status,
            failed => {
                let termination = terminate_exec_with(
                    &self.docker.binary,
                    &self.container,
                    &super::handshake::stop(&self.gate),
                    self.host_pid,
                    &mut self.child,
                )
                .await;
                if !termination.outcome.docker_exec_exited
                    || termination.outcome.container_termination
                        == ContainerTerminationOutcome::Failed
                {
                    return Err(CommandWaitError::Backend("未确认 Docker 命令清理".into()));
                }
                if tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    tokio::join!(self.drained[0].cancelled(), self.drained[1].cancelled());
                })
                .await
                .is_err()
                {
                    return Err(CommandWaitError::Backend(
                        "未确认 Docker 命令捕获流结束".into(),
                    ));
                }
                if let Some(Err(error)) = failed {
                    return Err(CommandWaitError::Backend(error.to_string()));
                }
                termination
                    .status
                    .ok_or_else(|| CommandWaitError::Backend("未确认 Docker 命令退出".into()))?
            }
        };
        let mut reap = Command::new(&self.docker.binary);
        reap.args([
            "exec",
            &self.container,
            "/bin/sh",
            "-c",
            &super::handshake::reap(&self.gate),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), reap.status()).await;
        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal = None;
        Ok(CommandExit {
            signal,
            exit_code: status.code(),
        })
    }
}

fn capture(
    reader: impl AsyncRead + Unpin + Send + 'static,
    file: File,
    budget: Arc<AtomicU64>,
    drained: &CancellationToken,
) -> CommandReader {
    let stream = futures::stream::try_unfold(
        (reader, file, budget, drained.clone().drop_guard()),
        |(mut reader, mut file, budget, drain)| async move {
            let mut chunk = vec![0; 8192];
            let size = reader.read(&mut chunk).await?;
            if size == 0 {
                file.sync_all().await?;
                return Ok(None);
            }
            budget
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |bytes| {
                    bytes.checked_sub(size as u64)
                })
                .map_err(|_| io::Error::other("命令原始输出超过捕获预算"))?;
            chunk.truncate(size);
            file.write_all(&chunk).await?;
            file.flush().await?;
            Ok::<_, io::Error>(Some((
                tokio_util::bytes::Bytes::from(chunk),
                (reader, file, budget, drain),
            )))
        },
    );
    Box::pin(StreamReader::new(Box::pin(stream)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use pl_tool::command::{CommandIo, CommandOutputTarget, CommandStartControl};
    use pretty_assertions::assert_eq;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn unstarted_cli_leaves_no_raw_capture_directory() {
        let dir = tempfile::tempdir().unwrap();
        let capture = dir.path().join("command");
        let client = DockerClient::new_with_binary(
            "fixture",
            dir.path().join("missing-cli").to_string_lossy(),
        );
        let control =
            CommandStartControl::new(None, CancellationToken::new(), CancellationToken::new());
        let outcome = client
            .spawn_managed(
                "fixture".into(),
                CommandSpawnRequest {
                    start_control: control.clone(),
                    process_id: "fixture".into(),
                    command: "true".into(),
                    interactive: false,
                    cwd: "/workspace".into(),
                    output_target: CommandOutputTarget::new(
                        capture.join("stdout"),
                        "",
                        capture.join("stderr"),
                        "",
                    ),
                    capture_limit_bytes: 64,
                },
            )
            .await;
        assert!(outcome.is_err());
        assert!(!control.start_attempted());
        assert!(!capture.exists());
    }

    #[tokio::test]
    async fn managed_docker_pipes_close_and_capture_both_streams() {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("docker");
        let stdout_path = temp.path().join("stdout");
        let stderr_path = temp.path().join("stderr");
        std::fs::write(&binary, "#!/bin/sh\n[ \"$1:$2:$3:$4\" = 'exec:-i:-w:/workspace' ] || exit 8\ncat\nprintf 'stderr' >&2\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = DockerClient::new_with_binary("fixture", binary.to_string_lossy())
            .spawn_managed(
                "fixture-id".into(),
                CommandSpawnRequest {
                    start_control: CommandStartControl::new(
                        None,
                        CancellationToken::new(),
                        CancellationToken::new(),
                    ),
                    process_id: "opaque".into(),
                    command: "ignored by fixture".into(),
                    interactive: true,
                    cwd: "/workspace".into(),
                    output_target: CommandOutputTarget::new(&stdout_path, "", &stderr_path, ""),
                    capture_limit_bytes: 4096,
                },
            )
            .await
            .unwrap();
        let (
            _,
            CommandIo {
                stdin,
                stdout,
                stderr,
            },
        ) = command.take_io();
        let mut input = stdin.unwrap();
        let mut stdout = stdout.unwrap();
        let mut stderr = stderr.unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let (_, out_count, err_count, exit) =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(
                    async move {
                        input.write_all(b"input bytes").await.unwrap();
                        input.shutdown().await.unwrap();
                    },
                    stdout.read_to_end(&mut out),
                    stderr.read_to_end(&mut err),
                    command.finish(CancellationToken::new())
                )
            })
            .await
            .unwrap();
        assert_eq!(
            (
                out_count.unwrap(),
                err_count.unwrap(),
                exit.unwrap().exit_code,
                out,
                err,
                std::fs::read(stdout_path).unwrap(),
                std::fs::read(stderr_path).unwrap()
            ),
            (
                11,
                6,
                Some(0),
                b"input bytes".to_vec(),
                b"stderr".to_vec(),
                b"input bytes".to_vec(),
                b"stderr".to_vec()
            )
        );
    }
}
