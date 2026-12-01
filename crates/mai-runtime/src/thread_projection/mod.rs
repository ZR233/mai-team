//! Mai 的只读 Thread 投影：元数据属于产品，实时事实来自原生 view，完成内容来自 PL History。
//! 不重放 effect、不读取 SQLite 表、不转发模型上下文。

mod history;
mod history_content;
mod history_input;
mod history_tool;
mod live;
mod snapshot;
mod tool_traces;
mod turns;

pub(crate) use history::{read_turn, read_turn_page};
pub(crate) use history_input::read_associated_turn_items;
pub(crate) use live::project_live_turn;
pub(crate) use snapshot::{ThreadProjectionMetadata, project_snapshot, status};
pub(crate) use tool_traces::{CanonicalToolTrace, read_tool_trace, read_tool_traces};

/// 投影无法由 core typed 事实确定地完成时的显式错误。
///
/// 每一个变体都对应“core 里存在一个投影不认识的 typed 事实”，而不是解析文本失败：mai 宁可让
/// 调用方看到缺口，也不伪造一个看起来健康的产品快照。
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProjectionError {
    /// user-input interaction 的 payload 不是 PL 内建 `pl.tool.user-input` v1 编码。
    #[error("unsupported Thread interaction payload `{format}` version {version}")]
    UnsupportedInteraction { format: String, version: u32 },
    /// 已发布的 typed Thread 事实或展示描述不能解码。
    #[error("Thread 事实不能解码")]
    Json(#[from] serde_json::Error),
    /// Thread 仍持有一个 mai 无法投影的未决 Permission（mai 没有工具审批 payload 契约）。
    #[error(
        "Thread {thread_id} still holds an unresolved permission `{permission_id}` that mai cannot project"
    )]
    UnsupportedPermission {
        thread_id: String,
        permission_id: String,
    },
    /// 常驻的 interaction 记录不是 `Pending`，说明 core 与投影对“还在等待回答”的假设不一致。
    #[error("resident Thread interaction `{0}` is not pending")]
    InteractionNotPending(String),
    /// interaction 记录的请求身份与它的 map key 不一致。
    #[error("Thread interaction `{0}` request identity does not match its key")]
    InteractionIdentity(String),
    /// PL Skill 扩展使用受支持的格式，但内容无法由其所有者解码。
    #[error("Thread Skill activation cannot be decoded: {0}")]
    Skill(String),
    /// PL History 读取或正文完整性错误。
    #[error(transparent)]
    History(#[from] pl_studio_runtime::history::HistoryError),
    /// canonical 历史事实缺失或跨越所有权。
    #[error("{0}")]
    HistoryFact(String),
    /// 历史可见正文必须是 UTF-8。
    #[error("历史正文不是 UTF-8")]
    HistoryText(#[from] std::string::FromUtf8Error),
}
