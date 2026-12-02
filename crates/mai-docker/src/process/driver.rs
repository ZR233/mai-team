//! 所有捕获命令共用的真实进程驱动；停止后仍须等待退出与流排空。

use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use pl_tool_command::process::{CommandOutputSnapshot, CommandTerminationReason, ProcessRequest};
use tokio::process::Command;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{ProcessEntry, observation, process_error};
use crate::capture::{
    CaptureSession, ContainerTerminationOutcome, ExecCaptureFailure, ExecCaptureStream,
    MAX_EXEC_CAPTURE_BYTES, StreamCapture, await_capture_task, capture_stream,
    captured_exec_shell_args, terminate_captured_exec,
};
use crate::exec::managed_exec_pid_file;
use crate::{DockerClient, Result};

pub(crate) enum ShellMode {
    Login,
    Plain,
}

pub(crate) enum CaptureStorage {
    LocalOnly,
    Published,
}

pub(crate) struct CaptureRequest<'a> {
    pub process_id: &'a str,
    pub command: &'a str,
    pub cwd: Option<&'a str>,
    pub env: &'a [(String, String)],
    pub timeout: Option<Duration>,
    pub cancellation: &'a CancellationToken,
    pub owner_cancellation: &'a CancellationToken,
    pub stdout: &'a std::path::Path,
    pub stderr: &'a std::path::Path,
    pub model_limit: usize,
    pub capture_limit: u64,
    pub shell: ShellMode,
    pub storage: CaptureStorage,
}

pub(crate) struct Completion {
    pub status: ExitStatus,
    pub stdout: StreamCapture,
    pub stderr: StreamCapture,
    pub failure: Option<ExecCaptureFailure>,
    pub reason: Option<CommandTerminationReason>,
}

pub(super) async fn execute(
    docker: &DockerClient,
    container_id: &str,
    entry: &ProcessEntry,
    request: ProcessRequest,
) -> Result<CommandOutputSnapshot> {
    let cwd = request
        .cwd
        .as_deref()
        .map(|path| {
            path.to_str()
                .ok_or_else(|| process_error("命令 cwd 必须是 UTF-8"))
        })
        .transpose()?;
    if !request.interactive {
        entry.stdin_ready.cancel();
    }
    let completion = capture_command(
        docker,
        container_id,
        CaptureRequest {
            process_id: &entry.process_id,
            command: &request.command,
            cwd,
            env: &[],
            timeout: Some(request.timeout),
            cancellation: &request.cancellation,
            owner_cancellation: &entry.cancellation,
            stdout: &entry.paths.stdout,
            stderr: &entry.paths.stderr,
            model_limit: request.max_output_bytes.min(32 * 1024),
            capture_limit: MAX_EXEC_CAPTURE_BYTES,
            shell: ShellMode::Plain,
            storage: CaptureStorage::Published,
        },
        request
            .interactive
            .then_some((&entry.stdin, &entry.stdin_ready)),
    )
    .await?;
    entry.stdin_ready.cancel();
    Ok(observation::completed(
        entry,
        completion,
        request.max_output_bytes,
    ))
}

/// 该函数只在拥有独立清理任务的调用者中运行；不能直接放进可能被丢弃的工具 future。
pub(crate) async fn capture_command(
    docker: &DockerClient,
    container_id: &str,
    request: CaptureRequest<'_>,
    stdin: Option<(
        &tokio::sync::Mutex<Option<tokio::process::ChildStdin>>,
        &CancellationToken,
    )>,
) -> Result<Completion> {
    let admitted = Instant::now();
    let deadline_at = request
        .timeout
        .map(|duration| {
            admitted
                .checked_add(duration)
                .ok_or_else(|| process_error("命令截止时间超出平台范围"))
        })
        .transpose()?;
    let deadline = async {
        match deadline_at {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(deadline);
    let pid_file = managed_exec_pid_file(request.process_id)?;
    let mut command = Command::new(&docker.binary);
    command.arg("exec");
    if stdin.is_some() {
        command.arg("-i");
    }
    if let Some(cwd) = request.cwd {
        command.args(["-w", cwd]);
    }
    for (key, value) in request.env {
        command.arg("-e").arg(key).env(key, value);
    }
    let args = match request.shell {
        ShellMode::Login => captured_exec_shell_args(&pid_file, request.command),
        ShellMode::Plain => crate::exec::managed_exec_shell_args(&pid_file, request.command),
    };
    command
        .args([container_id, "/bin/sh"])
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    let host_pid = child.id();
    if let Some((stdin, ready)) = stdin {
        *stdin.lock().await = child.stdin.take();
        ready.cancel();
    }
    let session = match request.storage {
        CaptureStorage::LocalOnly => CaptureSession::new(request.capture_limit),
        CaptureStorage::Published => CaptureSession::with_publication(request.capture_limit),
    };
    // 标准管道由上面的构造保证存在，不在 spawn 后引入可能漏清理的返回分支。
    let stdout = capture_stream(
        child.stdout.take().expect("stdout 已配置为管道"),
        request.stdout.to_owned(),
        request.model_limit,
        ExecCaptureStream::Stdout,
        session.clone(),
    );
    let stderr = capture_stream(
        child.stderr.take().expect("stderr 已配置为管道"),
        request.stderr.to_owned(),
        request.model_limit,
        ExecCaptureStream::Stderr,
        session.clone(),
    );
    let stopped = session.capture_stopped();
    let (status, mut reason) = tokio::select! {
        status = child.wait() => (Some(status), None),
        _ = request.cancellation.cancelled() => (None, Some(CommandTerminationReason::Cancelled)),
        _ = request.owner_cancellation.cancelled() => (None, Some(CommandTerminationReason::Cancelled)),
        _ = &mut deadline => (None, Some(CommandTerminationReason::TimedOut)),
        _ = stopped.cancelled() => (None, Some(CommandTerminationReason::OutputFailed)),
    };
    let mut wait_error = None;
    let mut status = match status {
        Some(Ok(status)) => Some(status),
        Some(Err(error)) => {
            wait_error = Some(error);
            reason = Some(CommandTerminationReason::OutputFailed);
            None
        }
        None => None,
    };
    let drain = async { tokio::join!(await_capture_task(stdout), await_capture_task(stderr)) };
    tokio::pin!(drain);
    let mut captures = None;
    if reason.is_none() {
        // 根进程退出不能解除截止时间：继承管道的后代仍属于这次 operation。
        tokio::select! {
            result = &mut drain => captures = Some(result),
            _ = request.cancellation.cancelled() => reason = Some(CommandTerminationReason::Cancelled),
            _ = request.owner_cancellation.cancelled() => reason = Some(CommandTerminationReason::Cancelled),
            _ = &mut deadline => reason = Some(CommandTerminationReason::TimedOut),
            _ = stopped.cancelled() => reason = Some(CommandTerminationReason::OutputFailed),
        }
    }
    if reason.is_some() {
        let termination = terminate_captured_exec(
            &docker.binary,
            container_id,
            &pid_file,
            host_pid,
            &mut child,
        )
        .await;
        status = status.or(termination.status);
        if !termination.outcome.docker_exec_exited
            || termination.outcome.container_termination == ContainerTerminationOutcome::Failed
        {
            // 清理失败绝不投影成 Cancelled/Final；保留原捕获文件供宿主诊断。
            return Err(process_error(format!(
                "容器命令没有确认停止，不能报告安全完成（{}）",
                match reason {
                    Some(reason) => reason.message_fragment(),
                    None => "unknown",
                },
            )));
        }
    }
    let (stdout, stderr) = match captures {
        Some(captures) => captures,
        None => (&mut drain).await,
    };
    if let Some(error) = wait_error {
        return Err(process_error(format!("等待原命令退出失败：{error}")));
    }
    Ok(Completion {
        status: status.ok_or_else(|| process_error("未观察到原命令退出"))?,
        stdout: stdout?,
        stderr: stderr?,
        failure: session.fault(),
        reason,
    })
}
