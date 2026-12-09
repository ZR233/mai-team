//! 完整发布 owner 的实时观察。
//!
//! 基线来自 registry 的中立端口：`AgentHost::observe()` 的原子视图、该代真实
//! `history_base` 与运行代，读端不持有 `AgentHost`、resident 或写租约。

use std::sync::Arc;

use mai_protocol::{AgentSummary, ThreadObservation};

use crate::agent_registry::PublishedObservation;
use crate::runtime_agent_api::project_thread_snapshot;
use crate::runtime_thread_events::translate_snapshot;
use crate::state::AgentRecord;
use crate::{AgentRuntime, Result};

/// 用当前发布代的原子视图投影首帧。
///
/// live 的 `durableThrough` 取 archive 的真实水位，而不是 `history_base + commit_sequence`：
/// 后者只是 SDK 已提交的视图，写入失败或尚未落盘时并不等于 durable。
pub(super) async fn read_view(
    runtime: &AgentRuntime,
    agent: &Arc<AgentRecord>,
    summary: AgentSummary,
    published: PublishedObservation,
) -> Result<super::ThreadReadView> {
    let agent_id = summary.id;
    let durable_through = runtime
        .session_history
        .read(agent_id)
        .await?
        .durable_through()
        .await?;
    let observation = ThreadObservation::Live {
        epoch: published.epoch.to_string(),
        durable_through,
    };
    let state = published.snapshot.view.as_ref();
    let summary = super::apply_summary_facts(runtime, agent_id, summary, state).await?;
    let active_mcp_servers = agent.active_mcp_servers.read().await;
    let snapshot =
        project_thread_snapshot(&summary, state, &observation, Some(&active_mcp_servers))?;
    let snapshot = translate_snapshot(snapshot, published.history_base)?;
    Ok(super::read_view(summary, snapshot))
}
