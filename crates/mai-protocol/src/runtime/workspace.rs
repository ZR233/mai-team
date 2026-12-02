//! 冻结工作区的产品事实，亦用于读取现有的 SQLite `workspace_json`。

use serde::{Deserialize, Serialize};

/// Agent 冻结收据中的工作区隔离和写入策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentWorkspaceMode {
    /// 使用当前工作区，适用宿主已有的权限。
    Unrestricted,
    /// 以项目目录为写入边界，可通过路径列表进一步收紧。
    #[default]
    Directory,
    /// 在独立 Git worktree 中执行。
    Worktree,
    /// 使用被审 Agent 的冻结工作区。
    Review,
}

/// Worktree 模式下的 Git 资源收据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentWorktreeSnapshot {
    pub repository_root: String,
    pub path: String,
    pub branch: String,
    pub base_commit: String,
}

/// `review` 模式下冻结的被审 Agent 身份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentReviewTargetSnapshot {
    /// 已有记录中的不透明身份。
    pub agent_id: String,
}

/// Agent 创建时冻结的有效工作区边界。
///
/// SQLite 与 Agent API 共用此数据形状。旧收据允许省略可选字段，
/// 读取时沿用各字段的原有语义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentWorkspaceAssignmentSnapshot {
    pub mode: AgentWorkspaceMode,
    pub project_root: String,
    pub root: String,
    /// 在 `directory` 模式中，`None` 表示项目目录可写，空数组表示只读。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writable_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<AgentWorktreeSnapshot>,
    /// `review` 模式采用的工作区所属被审代理；其余模式为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_target: Option<AgentReviewTargetSnapshot>,
}
