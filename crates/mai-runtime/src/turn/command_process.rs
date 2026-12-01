//! generation 持有每条 Docker 命令，直到 PL 确认业务进程树退出。

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mai_references::{AgentEnvironmentLease, TrackedTask};
use pl_remote_helper::{CaptureFiles, Executor, ProcessExit, StartKnowledge, Stdio};
use pl_tool::command::{
    CommandCancellation, CommandExit, CommandIo, CommandSpawnRequest, ManagedCommand,
};
use tokio::sync::oneshot;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{command::MaiCommandBackend, command_capture::CommandCaptures};
use crate::{Result, RuntimeError};

const DRAIN_GRACE: Duration = Duration::from_secs(6);

/// 关闭与登记共享一把锁，使连接关闭可以等待同一批命令收据。
#[derive(Debug)]
pub(super) struct CommandScope {
    pub(super) stop: CancellationToken,
    gate: Mutex<()>,
    owners: TaskTracker,
}

impl CommandScope {
    pub(super) fn new(stop: CancellationToken) -> Self {
        Self {
            stop,
            gate: Mutex::new(()),
            owners: TaskTracker::new(),
        }
    }

    fn track<F>(&self, lease: &AgentEnvironmentLease, future: F) -> Result<TrackedTask<F::Output>>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let _gate = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.stop.is_cancelled() {
            return Err(RuntimeError::TurnCancelled);
        }
        let token = self.owners.token();
        let stop = self.stop.clone();
        Ok(lease.spawn_tracked(async move {
            let _token = token;
            // 所有者若异常退出，由连接关闭收敛容器内仍可能存在的业务进程。
            let unsettled = stop.drop_guard();
            let result = future.await;
            unsettled.disarm();
            result
        })?)
    }

    pub(super) async fn drain(&self) {
        {
            let _gate = self
                .gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.stop.cancel();
            self.owners.close();
        }
        // 若业务等不到单条收据，由连接所有者关闭传输并等待 helper 的全量收敛收据。
        let _ = tokio::time::timeout(DRAIN_GRACE, self.owners.wait()).await;
    }

    pub(super) async fn wait_after_transport_close(&self) {
        self.owners.wait().await;
    }
}

pub(super) async fn spawn(
    backend: &MaiCommandBackend,
    request: CommandSpawnRequest,
    files: CaptureFiles,
) -> Result<ManagedCommand> {
    let (ready, receiving) = oneshot::channel();
    let (send_cancel, receive_cancel) = oneshot::channel();
    let limit = request.capture_limit_bytes;
    let target = request.output_target.clone();
    let mut owner = match backend.scope.track(
        &backend.lease,
        own_command(
            backend.executor.clone(),
            backend.scope.stop.clone(),
            Arc::clone(&backend.captures),
            request,
            ready,
            receive_cancel,
        ),
    ) {
        Ok(owner) => owner,
        Err(error) => {
            backend.captures.discard_unpublished(&target);
            return Err(error);
        }
    };
    let (pid, io) = receiving
        .await
        .map_err(|error| RuntimeError::Io(std::io::Error::other(error)))??;
    let command = ManagedCommand::new(pid, io, move |cancel| {
        let _ = send_cancel.send(cancel);
        async move { owner.wait().await.map_err(|error| error.to_string())? }
    });
    command
        .capture_to_host_files(files, limit)
        .map_err(|error| RuntimeError::InvalidInput(error.into()))
}

async fn own_command(
    executor: Executor,
    stop: CancellationToken,
    captures: Arc<CommandCaptures>,
    request: CommandSpawnRequest,
    mut ready: oneshot::Sender<Result<(Option<u32>, CommandIo)>>,
    receive_cancel: oneshot::Receiver<CommandCancellation>,
) -> std::result::Result<CommandExit, String> {
    let launch = async {
        request
            .start_control
            .check()
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
        let mut command = executor.command("/bin/sh");
        command
            .args(["-c", &request.command])
            .current_dir(&request.cwd)
            .env_remove("BASH_ENV")
            .env_remove("ENV")
            .stdin(if request.interactive {
                Stdio::Piped
            } else {
                Stdio::Null
            })
            .stdout(Stdio::Piped)
            .stderr(Stdio::Piped);
        request.start_control.mark_start_attempted();
        command.spawn().await.map_err(|error| {
            if error.knowledge == StartKnowledge::NotStarted {
                request.start_control.confirm_not_started();
            }
            RuntimeError::InvalidInput(error.to_string())
        })
    };
    let started = tokio::select! {
        biased;
        _ = stop.cancelled() => Err(RuntimeError::TurnCancelled),
        _ = ready.closed() => Err(RuntimeError::TurnCancelled),
        _ = request.start_control.stopped() => Err(RuntimeError::InvalidInput("等待容器命令启动超时或被取消".into())),
        result = launch => result,
    };
    let mut child = match started {
        Ok(child) => child,
        Err(error) => {
            if request.start_control.start_attempted() {
                // 丢弃启动回执时不能断定未执行。关闭本连接以收回所有已接收的请求。
                stop.cancel();
            }
            captures.discard_unpublished(&request.output_target);
            let message = error.to_string();
            let _ = ready.send(Err(error));
            return Err(message);
        }
    };
    let io = CommandIo {
        stdin: child.stdin.take().map(|pipe| Box::pin(pipe) as _),
        stdout: child.stdout.take().map(|pipe| Box::pin(pipe) as _),
        stderr: child.stderr.take().map(|pipe| Box::pin(pipe) as _),
    };
    let cancellation = if ready.send(Ok((child.id(), io))).is_ok() {
        tokio::select! {
            biased;
            received = receive_cancel => match received {
                Ok(cancel) => Some(cancel),
                Err(_) => {
                    captures.discard_unpublished(&request.output_target);
                    None
                }
            },
            _ = stop.cancelled() => None,
        }
    } else {
        captures.discard_unpublished(&request.output_target);
        None
    };
    let finished = match cancellation {
        Some(cancel) => tokio::select! {
            result = child.wait() => Some(result),
            _ = cancel.cancelled() => None,
            _ = stop.cancelled() => None,
        },
        None => None,
    };
    let outcome = match finished {
        Some(result) => result,
        None => {
            // 请求回执只说明取消已发出，必须继续等待 worker 的退出结果。
            let _ = child.start_kill().await;
            child.wait().await
        }
    };
    outcome
        .map(|status| match status {
            ProcessExit::Code(code) => CommandExit {
                exit_code: Some(code),
                signal: None,
            },
            ProcessExit::Signal(signal) => CommandExit {
                exit_code: None,
                signal: Some(signal),
            },
        })
        .map_err(|error| {
            stop.cancel();
            error.to_string()
        })
}
