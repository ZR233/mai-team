//! Docker 持有进程、捕获与 stdin；SDK 只接收不可变观察结果。

pub(crate) mod driver;
mod input;
mod internal;
mod observation;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pl_tool_command::process::{
    CommandOutputSnapshot, InputRequest, InputTarget, ProcessExecutor, ProcessInput, ProcessRequest,
};
use tokio::process::ChildStdin;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{DockerClient, DockerError, Result};

/// 一次调用的捕获目标；宿主路径与模型可读的容器路径必须分别给出。
#[derive(Debug, Clone)]
pub struct ProcessCapturePaths {
    pub stdout: PathBuf,
    pub stderr: PathBuf,
    pub model_stdout: PathBuf,
    pub model_stderr: PathBuf,
}

/// 每个 Thread 独占的进程所有者；回执命名空间不能跨 Thread 共享。
#[derive(Debug, Clone)]
pub struct DockerProcessOwner {
    inner: Arc<Owner>,
}

#[derive(Debug)]
struct Owner {
    identity: uuid::Uuid,
    docker: DockerClient,
    container_id: String,
    entries: Mutex<HashMap<String, Arc<ProcessEntry>>>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        if let Ok(entries) = self.entries.get_mut() {
            for entry in entries.values() {
                entry.cancellation.cancel();
            }
        }
    }
}

#[derive(Debug)]
struct ProcessEntry {
    owner_identity: uuid::Uuid,
    process_id: String,
    paths: ProcessCapturePaths,
    started: AtomicBool,
    cancellation: CancellationToken,
    finished: CancellationToken,
    stdin_ready: CancellationToken,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    result: watch::Sender<Option<std::result::Result<CommandOutputSnapshot, String>>>,
}

/// 已授权的单次 exec capability；同一个实例只能启动一次。
#[derive(Debug)]
pub struct DockerProcessInvocation {
    owner: DockerProcessOwner,
    entry: Arc<ProcessEntry>,
}

/// 私有进程目标。调用者无法从 PID、文件名或任意字符串构造它。
#[derive(Debug)]
pub struct DockerInputTarget(Arc<ProcessEntry>);

impl DockerProcessOwner {
    pub fn new(docker: DockerClient, container_id: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(Owner {
                identity: uuid::Uuid::new_v4(),
                docker,
                container_id: container_id.into(),
                entries: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// 宿主完成授权后，把自己的回执绑定到唯一进程；重复回执始终拒绝，不能重跑。
    pub fn invocation(
        &self,
        receipt: String,
        paths: ProcessCapturePaths,
    ) -> Result<DockerProcessInvocation> {
        if receipt.is_empty() || paths.stdout == paths.stderr {
            return Err(process_error("回执不能为空，两个捕获目标必须不同"));
        }
        let mut entries = self.inner.entries.lock().map_err(process_error)?;
        if entries.contains_key(&receipt) {
            return Err(process_error("命令回执已绑定，不能重复执行"));
        }
        let (result, _) = watch::channel(None);
        let entry = Arc::new(ProcessEntry {
            owner_identity: self.inner.identity,
            process_id: uuid::Uuid::new_v4().to_string(),
            paths,
            started: AtomicBool::new(false),
            cancellation: CancellationToken::new(),
            finished: CancellationToken::new(),
            stdin_ready: CancellationToken::new(),
            stdin: tokio::sync::Mutex::new(None),
            result,
        });
        entries.insert(receipt, entry.clone());
        Ok(DockerProcessInvocation {
            owner: self.clone(),
            entry,
        })
    }
}

impl ProcessExecutor for DockerProcessInvocation {
    type Error = DockerError;

    async fn run(&self, request: ProcessRequest) -> Result<CommandOutputSnapshot> {
        // 入参检查也属于单次调用；失败后的回执不能用于启动第二条命令。
        if self.entry.started.swap(true, Ordering::AcqRel) {
            return Err(process_error("同一个 exec capability 不能执行两次"));
        }
        let rejection = if request
            .domain
            .as_deref()
            .is_some_and(|domain| domain != "workspace")
        {
            Some(process_error("此容器只提供 workspace 执行域"))
        } else if request.cancellation.is_cancelled() {
            Some(DockerError::Cancelled)
        } else {
            None
        };
        if let Some(error) = rejection {
            self.entry.result.send_replace(Some(Err(error.to_string())));
            self.entry.finished.cancel();
            return Err(error);
        }
        let guard = self.entry.cancellation.clone().drop_guard();
        let docker = self.owner.inner.docker.clone();
        let container_id = self.owner.inner.container_id.clone();
        let entry = self.entry.clone();
        let mut result = entry.result.subscribe();
        // 不把真实进程所有权放在调用者 future 内；调用者被丢弃时取消，后台任务继续回收。
        let driver_entry = entry.clone();
        let task = tokio::spawn(async move {
            driver::execute(&docker, &container_id, &driver_entry, request).await
        });
        tokio::spawn(async move {
            let completed = match task.await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(error) => Err(format!("命令所有者异常结束，不能确认进程已回收：{error}")),
            };
            entry.stdin.lock().await.take();
            entry.result.send_replace(Some(completed));
            entry.finished.cancel();
        });
        loop {
            if let Some(completed) = result.borrow().clone() {
                guard.disarm();
                return completed.map_err(process_error);
            }
            result.changed().await.map_err(process_error)?;
        }
    }
}

impl ProcessInput for DockerProcessOwner {
    type Target = DockerInputTarget;
    type Error = DockerError;

    fn resolve(&self, receipt: &str, terminal_eof: bool) -> Result<InputTarget<Self::Target>> {
        let entries = self.inner.entries.lock().map_err(process_error)?;
        let entry = entries
            .get(receipt)
            .ok_or_else(|| process_error("未知命令回执"))?;
        if let Some(result) = entry.result.borrow().as_ref() {
            return if terminal_eof {
                Ok(InputTarget::Terminal {
                    status: match result {
                        Ok(snapshot) => format!("{:?}", snapshot.state),
                        Err(message) => message.clone(),
                    },
                })
            } else {
                Err(process_error("目标命令已经结束，不能发送输入"))
            };
        }
        if !entry.started.load(Ordering::Acquire) {
            return Err(process_error("目标命令尚未启动"));
        }
        Ok(InputTarget::Live(DockerInputTarget(entry.clone())))
    }

    async fn write(&self, request: InputRequest<Self::Target>) -> Result<CommandOutputSnapshot> {
        if request.target.0.owner_identity != self.inner.identity {
            return Err(process_error("stdin 目标不属于当前 Thread 的进程所有者"));
        }
        input::write(request).await
    }
}

fn process_error(error: impl std::fmt::Display) -> DockerError {
    DockerError::CommandFailed(error.to_string())
}
