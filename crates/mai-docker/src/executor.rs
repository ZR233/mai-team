//! 在指定容器内通过前台 stdio 连接 PL helper。容器仍由调用方管理。

use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use pl_remote_helper::Executor;
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::args::{HOST_NETWORK, validate_image};
use crate::client::stderr_or_stdout;
use crate::naming::MANAGED_LABEL;
use crate::{DockerClient, DockerError, Result};

const HELPER: &str = "/usr/local/bin/pl-remote-helper";
const START_TIMEOUT: Duration = Duration::from_secs(20);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// 一条容器 stdio 连接及其 Docker CLI 退出收据。
///
/// `close` 等待 helper 和 CLI。调用方仍需按自身的容器生命周期回收业务进程。
#[derive(Debug)]
pub struct DockerExecutor {
    executor: Executor,
    stopping: DropGuard,
    owner: JoinHandle<Result<()>>,
}

impl DockerClient {
    /// 连接由调用方选定的运行中容器，使用随镜像交付的匹配版 helper。
    pub async fn open_executor(
        &self,
        container_id: &str,
        cwd: &str,
        revoke: CancellationToken,
    ) -> Result<DockerExecutor> {
        if revoke.is_cancelled() {
            return Err(DockerError::Cancelled);
        }
        let child = self.spawn_exec(container_id, HELPER, &["--stdio".into()], Some(cwd), &[])?;
        DockerExecutor::connect(child, revoke).await
    }

    /// 在一次性 Git sidecar 内将 helper 作为 PID 1 启动。
    ///
    /// 调用方生成唯一名字，登记任务，并在每条退出路径删除该名字所标识的容器。
    pub async fn open_git_executor(
        &self,
        name: &str,
        image: &str,
        workspace_volume: &str,
        cwd: &str,
        revoke: CancellationToken,
    ) -> Result<DockerExecutor> {
        if revoke.is_cancelled() {
            return Err(DockerError::Cancelled);
        }
        let image = validate_image(image)?;
        let mount = format!("{workspace_volume}:/workspace");
        let created = Command::new(&self.binary)
            .args(["create", "-i", "--network", HOST_NETWORK, "--name", name])
            .args(["--label", MANAGED_LABEL, "-v", &mount, "-w", cwd])
            .args(["--entrypoint", HELPER, image, "--stdio"])
            .kill_on_drop(true)
            .output()
            .await?;
        if !created.status.success() {
            return Err(DockerError::CommandFailed(stderr_or_stdout(&created)));
        }
        if revoke.is_cancelled() {
            return Err(DockerError::Cancelled);
        }
        let child = Command::new(&self.binary)
            .args(["start", "-ai", name])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        DockerExecutor::connect(child, revoke).await
    }
}

impl DockerExecutor {
    async fn connect(child: Child, revoke: CancellationToken) -> Result<Self> {
        let (ready, executor) = oneshot::channel();
        let stop = CancellationToken::new();
        let stopping = stop.clone().drop_guard();
        let mut owner = tokio::spawn(own_connection(child, ready, stop, revoke));
        match executor.await {
            Ok(executor) => Ok(DockerExecutor {
                executor,
                stopping,
                owner,
            }),
            Err(_) => {
                let result = (&mut owner).await.map_err(owner_error)?;
                result?;
                Err(DockerError::CommandFailed(
                    "Docker Executor 未完成握手".into(),
                ))
            }
        }
    }

    /// 返回本连接的 PL 执行器。所有副本都在本连接关闭时失效。
    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    /// 关闭连接并观察 Docker CLI 退出；保留原容器。
    pub async fn close(mut self) -> Result<()> {
        drop(self.stopping);
        (&mut self.owner).await.map_err(owner_error)?
    }
}

async fn own_connection(
    mut child: Child,
    mut ready: oneshot::Sender<Executor>,
    stop: CancellationToken,
    revoke: CancellationToken,
) -> Result<()> {
    let stdin = child
        .stdin
        .take()
        .expect("docker exec 的 stdin 已配置为管道");
    let stdout = child
        .stdout
        .take()
        .expect("docker exec 的 stdout 已配置为管道");
    let mut stderr = child
        .stderr
        .take()
        .expect("docker exec 的 stderr 已配置为管道");
    // helper 诊断与协议分流。消耗 stderr 避免管道背压，也避免记录容器登录环境的内容。
    let drain =
        tokio::spawn(async move { tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await });
    let startup = tokio::select! {
        biased;
        _ = ready.closed() => Err(DockerError::Cancelled),
        _ = stop.cancelled() => Err(DockerError::Cancelled),
        _ = revoke.cancelled() => Err(DockerError::Cancelled),
        connected = timeout(START_TIMEOUT, Executor::remote(tokio::io::join(stdout, stdin))) => {
            connected
                .map_err(|_| DockerError::CommandFailed("Docker Executor 握手超时".into()))
                .and_then(|result| result.map_err(DockerError::from))
        }
    };
    let result = match startup {
        Ok(executor) => {
            if ready.send(executor.clone()).is_ok() {
                tokio::select! {
                    _ = stop.cancelled() => {}
                    _ = executor.closed() => {}
                    _ = revoke.cancelled() => {}
                }
            }
            let closed = executor.close().await;
            let exit = wait_for_cli(&mut child).await.and_then(|status| {
                if status.success() {
                    Ok(())
                } else {
                    Err(DockerError::ExecutorCleanup(format!(
                        "helper 退出状态 {status}"
                    )))
                }
            });
            closed
                .map_err(|error| DockerError::ExecutorCleanup(error.to_string()))
                .and(exit)
        }
        Err(error) => match wait_for_cli(&mut child).await {
            Err(cleanup @ DockerError::ExecutorCleanup(_)) => Err(cleanup),
            Ok(status) if !status.success() => Err(DockerError::CommandFailed(format!(
                "Docker Executor 握手失败（helper 退出状态 {status}）：{error}"
            ))),
            _ => Err(error),
        },
    };
    drain.abort();
    let _ = drain.await;
    result
}

async fn wait_for_cli(child: &mut Child) -> Result<ExitStatus> {
    match timeout(EXIT_TIMEOUT, child.wait()).await {
        Ok(status) => status.map_err(|error| DockerError::ExecutorCleanup(error.to_string())),
        Err(_) => {
            let detail = child.kill().await.err().map_or_else(
                || "CLI 未在限时内随 helper 退出，已终止 CLI".into(),
                |error| format!("等待 CLI 超时，强制终止 CLI 失败：{error}"),
            );
            Err(DockerError::ExecutorCleanup(detail))
        }
    }
}

fn owner_error(error: tokio::task::JoinError) -> DockerError {
    DockerError::ExecutorCleanup(format!("连接任务失败：{error}"))
}
