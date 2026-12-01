//! Mai 拥有的 Thread 元数据与公开快照；PL 的宿主业务引用不会进入产品 API。

use crate::{RuntimeCostAmount, ThreadModeId};
use pl_studio_runtime::{
    CacheUsageSummary, InteractionRequest, McpHealthSnapshot, ThreadActivity,
    ThreadModelRouteSnapshot, ThreadRuntimeLiveUsage, ThreadStatus, ThreadStorageState,
    ThreadWorkspaceMode, TodoListSnapshot, Turn,
};
use serde::{Deserialize, Serialize};

pub const THREAD_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub mode: ThreadModeId,
    /// 会话工作区模式；缺失的旧编码按默认 `local` 解码。
    #[serde(default)]
    pub workspace_mode: ThreadWorkspaceMode,
    /// 会话对外唯一 canonical 工作区地址；缺失的旧编码按空串解码。
    #[serde(default)]
    pub workspace_path: String,
    pub root_thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    pub role: String,
    pub agent_path: String,
    pub status: ThreadStatus,
    pub created_at: i64,
    pub updated_at: i64,
    /// 服务端最近一次成功受理用户消息的时间（Unix 秒）。
    ///
    /// 仅由用户输入的成功受理推进：已接受的排队输入计入，拒绝的输入、代理通知、
    /// 系统注入、工具结果及恢复重放均不计入。缺失表示尚无已受理的用户消息（例如
    /// 旧目录迁移后的未回填会话），列表排序按 `created_at` 回落；`updated_at` 保持
    /// 普通更新语义，不能替代该字段排序。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_message_at: Option<i64>,
    #[serde(default)]
    pub archived: bool,
}

impl Thread {
    pub fn placeholder(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            project_id: String::new(),
            title: String::new(),
            mode: ThreadModeId::auto(),
            workspace_mode: ThreadWorkspaceMode::Local,
            workspace_path: String::new(),
            root_thread_id: id.clone(),
            parent_thread_id: None,
            role: String::new(),
            agent_path: String::new(),
            status: ThreadStatus::Idle,
            created_at: 0,
            updated_at: 0,
            last_user_message_at: None,
            archived: false,
            id,
        }
    }

    /// 会话目录排序键：最近用户消息时间，缺失时回落到创建时间。
    ///
    /// 目录冷分页、搜索与 GUI 会话列表共用同一降序键；同秒由调用方以 ID 破平。
    pub fn directory_sort_time(&self) -> i64 {
        self.last_user_message_at.unwrap_or(self.created_at)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSnapshot {
    pub schema_version: u32,
    pub revision: u64,
    pub thread: Thread,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn: Option<Turn>,
    #[serde(default)]
    pub interactions: Vec<InteractionRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<ThreadRuntimeSnapshot>,
    /// 当前执行活动的权威小摘要；`None` 表示当前没有活动。
    ///
    /// 它是独立于 ChatView 历史窗口的 typed 投影：窗口只决定展示哪些历史条目，活动只描述当前
    /// 在做什么。完整正文不在快照里，按活动身份按需读取。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<ThreadActivity>,
    /// Thread 的存储状态；`None` 表示该投影没有可报告的存储事实（不是“健康”）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<ThreadStorageState>,
}

impl ThreadSnapshot {
    pub fn empty(thread_id: impl Into<String>) -> Self {
        Self {
            schema_version: THREAD_SCHEMA_VERSION,
            revision: 0,
            thread: Thread::placeholder(thread_id),
            active_turn: None,
            interactions: Vec::new(),
            runtime: None,
            activity: None,
            storage: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRuntimeSnapshot {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_route: Option<ThreadModelRouteSnapshot>,
    pub usage: ThreadRuntimeUsage,
    /// 运行中的用量观察；累计用量保留在 usage。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_usage: Option<ThreadRuntimeLiveUsage>,
    #[serde(default)]
    pub turn_completion_tokens: u64,
    #[serde(default)]
    pub turn_decode_millis: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo: Option<TodoListSnapshot>,
    #[serde(default)]
    pub active_skills: Vec<String>,
    #[serde(default)]
    pub active_mcp_servers: Vec<String>,
    #[serde(default)]
    pub active_lsp_servers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_health: Option<McpHealthSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<pl_studio_runtime::workflow_tool::WorkflowRuntimeSnapshot>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRuntimeUsage {
    #[serde(default)]
    pub has_incomplete_usage: bool,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    pub latest_context_tokens: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_prompt_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub inference_count: u64,
    pub total_tokens: u64,
    #[serde(default)]
    pub cache_usage: CacheUsageSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub estimated_costs: Vec<RuntimeCostAmount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub estimated_cache_savings: Vec<RuntimeCostAmount>,
    #[serde(default)]
    pub has_unpriced_usage: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_changed_reason: Option<pl_studio_runtime::PromptPrefixChangedReason>,
    pub updated_at: i64,
}
