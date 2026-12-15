//! 共享命令和凭据能力的工作区 Git 工具。
//!
//! 宿主负责选择工作区、解析账号、授权、
//! 启动进程并管理产品历史。

use std::{collections::BTreeMap, path::PathBuf};

mod credential;
mod error;
mod execution;
mod policy;

pub use credential::*;
pub use error::*;
pub use execution::*;
pub use policy::GitPolicy;

/// 宿主在绑定工具前选定的仓库信息。
#[derive(Debug, Clone, PartialEq)]
pub struct GitWorkspaceConfig {
    pub worktree: PathBuf,
    pub git_binary: PathBuf,
    pub policy: GitPolicy,
    pub native_credentials: bool,
    pub default_push_branch: Option<String>,
    pub remote_url: Option<String>,
    pub workspace_info: BTreeMap<String, serde_json::Value>,
}

impl GitWorkspaceConfig {
    pub fn local(worktree: impl Into<PathBuf>) -> Self {
        Self {
            worktree: worktree.into(),
            git_binary: PathBuf::from("git"),
            policy: GitPolicy::default(),
            native_credentials: false,
            default_push_branch: None,
            remote_url: None,
            workspace_info: BTreeMap::new(),
        }
    }

    pub fn with_native_credentials(mut self) -> Self {
        self.native_credentials = true;
        self
    }
}

/// Git 的结构化结果，不含宿主上下文和历史元数据。
#[derive(Debug, Clone, PartialEq)]
pub struct GitOutput {
    data: serde_json::Value,
}

impl GitOutput {
    pub fn new(data: serde_json::Value) -> Self {
        Self { data }
    }

    pub fn command(status: i32, stdout: String, stderr: String) -> Self {
        Self::new(serde_json::json!({
            "status": status,
            "stdout": stdout,
            "stderr": stderr,
        }))
    }

    pub fn data(&self) -> &serde_json::Value {
        &self.data
    }

    pub fn stdout(&self) -> &str {
        self.data["stdout"].as_str().unwrap_or_default()
    }
}

fn command_output_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "status": {"type": "integer"},
            "stdout": {"type": "string"},
            "stderr": {"type": "string"},
        },
        "required": ["status", "stdout", "stderr"],
        "additionalProperties": false,
    })
}

pub mod branch;
pub mod commit;
pub mod diff;
pub mod fetch;
pub mod push;
pub mod status;
pub mod sync_default_branch;
pub mod workspace_info;
