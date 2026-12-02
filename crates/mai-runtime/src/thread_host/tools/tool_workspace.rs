//! 产品 Agent 的容器工作区工具绑定。
//!
//! 一个 Agent 独占一套工作区工具执行器。
//! 命令后端把进程映射到本 Agent 的容器，文件后端把容器内 POSIX 路径绑定到冻结后的
//! workspace 边界，命令输出则归档进内容寻址的 [`MaiResourceStore`]。
//!
//! 本模块把产品事实绑定到 SDK 工具。进程表、stdin、路径策略、输出截断与 artifact
//! 语义分别由 `turn::command`、`turn::workspace_file` 与 `thread_resources` 提供。

use std::path::PathBuf;
use std::sync::Arc;

use any_agent::tool::opaque::Registration;
use mai_docker::DockerProcessOwner;
use mai_protocol::{AgentRole, AgentSummary, AgentWorkspaceAssignmentSnapshot, AgentWorkspaceMode};
use mai_references::AgentEnvironmentLease;

use crate::state::AgentRecord;
use crate::thread_resources::{MaiResourceStore, thread_resources_root};
use crate::turn::command::MaiCommandBackend;
use crate::turn::container::MaiContainerBackend;
use crate::turn::workspace_file::MaiWorkspaceFileBackend;
use crate::turn::workspace_registrations::{
    MaiWorkspaceAccess, command_registrations, workspace_file_registrations,
};
use crate::{AgentRuntime, Result, RuntimeError};

/// 没有绑定项目仓库的 Agent 容器内工作区根；这是容器 workspace volume 的挂载点。
pub(crate) const AGENT_CONTAINER_WORKSPACE_ROOT: &str = "/workspace";

/// 一个 Thread 独占的容器工作区工具集合。
pub(crate) struct MaiThreadWorkspaceTools {
    workspace: MaiWorkspaceAccess,
    commands: Arc<MaiCommandBackend>,
    archive: Arc<MaiResourceStore>,
    files: Arc<MaiWorkspaceFileBackend>,
}

impl MaiThreadWorkspaceTools {
    /// 按产品 Agent 事实构造该 Thread 唯一的工作区工具实例。
    ///
    /// 调用方必须先确保 Agent 容器已经驻留：命令与文件后端都在容器内解析路径，容器不存在
    /// 时装配会以显式错误失败，而不是发布一个指向不存在的物理后端的 Thread。
    ///
    /// 命令和文件使用传入的环境租约。模型和工具设置刷新继续使用同一代次的命令回执。
    pub(crate) async fn new(
        runtime: Arc<AgentRuntime>,
        agent: &AgentRecord,
        summary: &AgentSummary,
        lease: Arc<AgentEnvironmentLease>,
    ) -> Result<Self> {
        let workspace = agent_workspace(summary);
        let container = Arc::new(MaiContainerBackend::new(
            Arc::clone(&runtime),
            Arc::clone(&lease),
        ));
        let read_only_roots = if summary.review_run_id.is_some() {
            let context = agent.review_context.read().await;
            let context = context.as_ref().ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "reviewer file tools require the frozen project repository view".to_owned(),
                )
            })?;
            vec![PathBuf::from(&context.repository_view.container_path)]
        } else {
            Vec::new()
        };
        let files = Arc::new(MaiWorkspaceFileBackend::new(
            container,
            &workspace,
            read_only_roots,
        ));
        let processes = {
            let mut slot = agent.command_processes.lock().await;
            let generation = lease.generation();
            let existing = slot
                .as_ref()
                .filter(|(current, _)| *current == generation)
                .and_then(|(_, processes)| processes.upgrade());
            existing.unwrap_or_else(|| {
                let processes = Arc::new(DockerProcessOwner::new(
                    runtime.deps.docker.clone(),
                    lease.container_id(),
                ));
                *slot = Some((generation, Arc::downgrade(&processes)));
                processes
            })
        };
        let commands = Arc::new(MaiCommandBackend::new(
            Arc::clone(&runtime),
            lease,
            &workspace,
            processes,
        ));
        let archive = Arc::new(MaiResourceStore::new(thread_resources_root(
            &runtime.artifact_files_root,
        )));
        Ok(Self {
            workspace,
            commands,
            archive,
            files,
        })
    }

    /// Git 变更适配可共享许可身份，并在受理写操作时使目录游标失效。
    pub(crate) fn access(&self) -> MaiWorkspaceAccess {
        self.workspace.clone()
    }
}

impl std::fmt::Debug for MaiThreadWorkspaceTools {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MaiThreadWorkspaceTools")
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

impl MaiThreadWorkspaceTools {
    pub(super) fn command_registrations(&self) -> Result<Vec<Registration>> {
        command_registrations(
            Arc::clone(&self.commands),
            Arc::clone(&self.archive),
            self.workspace.clone(),
        )
        .map_err(|error| RuntimeError::InvalidInput(format!("命令工具注册失败：{error}")))
    }

    pub(super) fn workspace_file_registrations(&self) -> Result<Vec<Registration>> {
        workspace_file_registrations(Arc::clone(&self.files), self.workspace.clone())
            .map_err(|error| RuntimeError::InvalidInput(format!("文件工具注册失败：{error}")))
    }
}

/// 依产品 Agent 事实解析容器工作区边界。
///
/// 新 PL Thread 不再接收会话级 workspace receipt，因此边界只来自产品事实：项目 Agent 以
/// 容器内 `/workspace/repo` 为根，其余 Agent 以容器 workspace 挂载点 `/workspace` 为根。
/// 根 Agent 的受控范围固定在项目根内；由产品创建的 child 按角色获得 Profile 语义：
/// `executor` 是受写目录约束的 `directory` 工作区，其余角色是 `unrestricted` 工作区。
/// Project Review Thread 无论角色如何都固定为只读受限工作区，审查期间不得改动仓库。
pub(crate) fn agent_workspace(summary: &AgentSummary) -> MaiWorkspaceAccess {
    let root: PathBuf = if summary.project_id.is_some() {
        crate::projects::workspace::AGENT_WORKSPACE_REPO_PATH.into()
    } else {
        AGENT_CONTAINER_WORKSPACE_ROOT.into()
    };
    if summary.review_run_id.is_some() {
        return MaiWorkspaceAccess::readonly(root);
    }
    // 协作 child 在创建时冻结了自己的工作区收据；只要有收据，它就是这个 Thread 的唯一权威，
    // 不再按角色重新猜测边界。
    if let Some(assignment) = &summary.workspace {
        return workspace_from_assignment(assignment);
    }
    if summary.parent_id.is_none() {
        return MaiWorkspaceAccess::confined(root);
    }
    match summary.role.unwrap_or_default() {
        // `None` 表示整个项目可写；executor 的具体 writablePaths 由父 Agent 在创建 child 时给出，
        // 产品当前没有持久化该 receipt，因此这里只能表达“项目内可写”。
        AgentRole::Executor => MaiWorkspaceAccess::container(root),
        AgentRole::Planner | AgentRole::Explorer | AgentRole::Reviewer => {
            MaiWorkspaceAccess::container(root)
        }
    }
}

/// 把创建时冻结的工作区收据投影成 Mai 的容器许可配置。
///
/// `Directory` 保留项目相对写策略，`Unrestricted` 不额外限制目录，`Worktree` 表达物理隔离的
/// worktree；mai 的协作 spawn 只冻结前两种，`Worktree` 只会在恢复一份外部写入的产品事实时出现。
fn workspace_from_assignment(assignment: &AgentWorkspaceAssignmentSnapshot) -> MaiWorkspaceAccess {
    let root = PathBuf::from(&assignment.root);
    let project_root = PathBuf::from(&assignment.project_root);
    match assignment.mode {
        AgentWorkspaceMode::Directory => match &assignment.writable_paths {
            Some(paths) => MaiWorkspaceAccess::directory(
                project_root,
                paths.iter().map(PathBuf::from).collect(),
            ),
            None => MaiWorkspaceAccess::container(project_root),
        },
        AgentWorkspaceMode::Unrestricted => MaiWorkspaceAccess::container(root),
        AgentWorkspaceMode::Worktree => MaiWorkspaceAccess::confined(root),
        AgentWorkspaceMode::Review => MaiWorkspaceAccess::readonly(root),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn directory_assignment_keeps_writable_paths() {
        let assignment = AgentWorkspaceAssignmentSnapshot {
            mode: AgentWorkspaceMode::Directory,
            project_root: "/workspace/repo".to_string(),
            root: "/workspace/repo".to_string(),
            writable_paths: Some(vec!["/workspace/repo/src".to_string()]),
            worktree: None,
            review_target: None,
        };

        let workspace = workspace_from_assignment(&assignment);

        assert_eq!(workspace.root(), std::path::Path::new("/workspace/repo"));
        assert_eq!(
            workspace.scope(),
            crate::turn::workspace_registrations::WorkspaceReadScope::Container
        );
        assert_eq!(
            workspace.writable_roots(),
            [PathBuf::from("/workspace/repo/src")].as_slice()
        );
    }

    #[test]
    fn unrestricted_assignment_is_host_permitted_without_write_limits() {
        let assignment = AgentWorkspaceAssignmentSnapshot {
            mode: AgentWorkspaceMode::Unrestricted,
            project_root: "/workspace/repo".to_string(),
            root: "/workspace/repo".to_string(),
            writable_paths: None,
            worktree: None,
            review_target: None,
        };

        let workspace = workspace_from_assignment(&assignment);

        assert_eq!(
            workspace.scope(),
            crate::turn::workspace_registrations::WorkspaceReadScope::Container
        );
        assert_eq!(workspace.writable_roots(), [PathBuf::from("/")].as_slice());
    }
}
