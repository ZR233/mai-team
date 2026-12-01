//! Git 通过 PL Executor 在一次性 sidecar 内执行。租约记录本次容器的创建、运行和精确删除。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use mai_docker::{DockerClient, DockerError};
use mai_protocol::{AgentId, ReferenceErrorCode};
use mai_references::{AgentEnvironmentLease, ReferenceError};
use pl_tool::execution::{
    ExecutionBackend, ExecutionOutput, ExecutionRequest, ExecutorExecutionBackend,
};
use pl_tool::git::GIT_TOKEN_ENV;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::turn::container::ensure_lease_active;
use crate::{Result, RuntimeError};

const CLEANUP_TIMEOUT: Duration = Duration::from_secs(15);

/// 共享 generation 工作区卷，Git 凭据和进程只由本次 sidecar 持有。
#[derive(Clone)]
pub(crate) struct MaiGitExecutionBackend {
    docker: DockerClient,
    sidecar_image: String,
    workspace_volume: String,
    repo_path: String,
    agent_id: AgentId,
    lease: Arc<AgentEnvironmentLease>,
}

impl MaiGitExecutionBackend {
    pub(crate) fn new(
        docker: DockerClient,
        sidecar_image: impl Into<String>,
        workspace_volume: impl Into<String>,
        repo_path: impl Into<String>,
        agent_id: AgentId,
        lease: Arc<AgentEnvironmentLease>,
    ) -> Self {
        Self {
            docker,
            sidecar_image: sidecar_image.into(),
            workspace_volume: workspace_volume.into(),
            repo_path: repo_path.into(),
            agent_id,
            lease,
        }
    }

    async fn run_sidecar(
        &self,
        name: &str,
        request: ExecutionRequest,
        stop: CancellationToken,
    ) -> Result<ExecutionOutput> {
        let connection = self
            .docker
            .open_git_executor(
                name,
                &self.sidecar_image,
                &self.workspace_volume,
                &self.repo_path,
                stop.clone(),
            )
            .await?;
        let executor = connection.executor().clone();
        let output = tokio::select! {
            biased;
            _ = stop.cancelled() => Err(RuntimeError::TurnCancelled),
            outcome = async {
                let path = executor.path(&self.repo_path).map_err(DockerError::from)?;
                let canonical = executor.fs().canonicalize(&path).await.map_err(DockerError::from)?;
                if canonical != path {
                    return Err(RuntimeError::InvalidInput("Git 仓库的物理路径已变化".into()));
                }
                ExecutorExecutionBackend::new(executor).run_classified(request).await.map_err(|error| {
                    RuntimeError::Io(std::io::Error::other(format!("Git 执行失败：{error}")))
                })
            } => outcome,
        };
        let closed = connection.close().await.map_err(RuntimeError::from);
        output.and_then(|output| closed.map(|()| output))
    }
}

impl fmt::Debug for MaiGitExecutionBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MaiGitExecutionBackend")
            .field("agent_id", &self.agent_id)
            .field("generation", &self.lease.generation())
            .finish_non_exhaustive()
    }
}

impl ExecutionBackend for MaiGitExecutionBackend {
    type Error = RuntimeError;

    async fn run(&self, request: ExecutionRequest) -> Result<ExecutionOutput> {
        ensure_lease_active(&self.lease)?;
        let request = git_request(&self.repo_path, request)?;
        let stop = self.lease.cancellation().child_token();
        let _caller = stop.clone().drop_guard();
        let name = format!("mai-tool-git-{}-{}", self.agent_id, uuid::Uuid::new_v4());
        let backend = self.clone();
        let mut task = self.lease.spawn_tracked(async move {
            let mut receipt = SidecarCleanupReceipt {
                lease: &backend.lease,
                deleted: false,
            };
            let outcome = backend.run_sidecar(&name, request, stop).await;
            // 等待创建过程完成后才能删除，确保启动期间收到撤销也不会漏掉稍后创建的容器。
            let cleanup = timeout(CLEANUP_TIMEOUT, backend.docker.delete_container(&name)).await;
            let error = match cleanup {
                Ok(Ok(())) => {
                    receipt.deleted = true;
                    return outcome;
                }
                Ok(Err(error)) => error.to_string(),
                Err(_) => "删除超时".to_owned(),
            };
            let error =
                record_cleanup_failure(&backend.lease, format!("Git sidecar `{name}`：{error}"));
            receipt.deleted = true;
            Err(error)
        })?;
        let result = task.wait().await.map_err(|error| {
            record_cleanup_failure(&self.lease, format!("Git sidecar 任务未收敛：{error}"))
        })?;
        ensure_lease_active(&self.lease)?;
        result
    }
}

struct SidecarCleanupReceipt<'a> {
    lease: &'a AgentEnvironmentLease,
    deleted: bool,
}

impl Drop for SidecarCleanupReceipt<'_> {
    fn drop(&mut self) {
        if !self.deleted {
            record_cleanup_failure(self.lease, "Git sidecar 所有者提前结束，删除未确认".into());
        }
    }
}

fn record_cleanup_failure(lease: &AgentEnvironmentLease, message: String) -> RuntimeError {
    let code = ReferenceErrorCode::EnvironmentApplyFailed;
    lease
        .lifecycle()
        .record_cleanup_failure(ReferenceError::new(code, &message));
    ReferenceError::new(code, message).into()
}

fn git_request(repo: &str, mut request: ExecutionRequest) -> Result<ExecutionRequest> {
    if request.cwd != std::path::Path::new(repo) {
        return Err(RuntimeError::InvalidInput(
            "Git 工作目录必须匹配冻结的工作区".into(),
        ));
    }
    let mut args = vec![
        "-c".to_owned(),
        "core.hooksPath=/dev/null".to_owned(),
        "-c".to_owned(),
        format!("safe.directory={repo}"),
        "-c".to_owned(),
        "credential.helper=".to_owned(),
    ];
    args.append(&mut request.args);
    request.env = request
        .env
        .remove(GIT_TOKEN_ENV)
        .map(|token| BTreeMap::from([(GIT_TOKEN_ENV.to_owned(), token)]))
        .unwrap_or_default();
    if request.env.is_empty() {
        request.args = args;
    } else {
        // 宿主 askpass 路径在容器中不可用。私有脚本只由本次 sidecar 持有，并随容器删除。
        let program = request
            .program
            .to_str()
            .ok_or_else(|| RuntimeError::InvalidInput("Git 程序路径必须是 UTF-8".into()))?;
        let script = format!(
            "set -e\n\
             umask 077\n\
             askpass=$(mktemp /tmp/mai-git-askpass.XXXXXXXX)\n\
             trap 'rm -f \"$askpass\"' EXIT\n\
             cat > \"$askpass\" <<'MAI_GIT_ASKPASS'\n{}MAI_GIT_ASKPASS\n\
             chmod 700 \"$askpass\"\n\
             export GIT_ASKPASS=\"$askpass\" GIT_TERMINAL_PROMPT=0\n\
             \"$@\"",
            pl_tool::git::git_askpass_script(),
        );
        let mut shell_args = vec!["-c".into(), script, "mai-git".into(), program.to_owned()];
        shell_args.extend(args);
        request.program = "/bin/sh".into();
        request.args = shell_args;
    }
    Ok(request)
}
