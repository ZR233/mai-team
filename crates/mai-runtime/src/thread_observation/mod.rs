//! 会话只读观察：单一来源模型与纯读链的协调入口。
//!
//! 读取不是执行。本模块只使用已完整发布的同代 owner 的中立观察端口，或 archive / Current
//! 中真实存在的持久事实；它不创建执行 owner、不取得 Session 写端、不装配工具或容器，也不
//! 把异常降级成空快照。来源分类与冷态投影见 [`cold`]，实时投影见 [`live`]。

mod cold;
mod live;
mod subscription;

pub use subscription::MaiThreadEventSubscription;

use any_agent::thread::ThreadSnapshot as CoreThreadSnapshot;
use mai_protocol::{
    AgentDetail, AgentId, AgentSummary, ThreadActiveTurnObservation, ThreadObservation,
    ThreadSnapshot,
};

use crate::{AgentRuntime, Result};

/// 一次只读观察的完整结果。
pub(crate) struct ThreadReadView {
    /// 与快照同源的产品摘要：usage、last_turn 与 runtime 均取自同一观察切面。
    pub(crate) summary: AgentSummary,
    pub(crate) snapshot: ThreadSnapshot,
}

impl ThreadReadView {
    /// 投影成 Agent 详情；`thread` 元数据、观察来源与摘要来自同一视图。
    pub(crate) fn into_detail(self) -> AgentDetail {
        AgentDetail {
            thread: self.snapshot.thread.clone(),
            observation: self.snapshot.observation.clone(),
            summary: self.summary,
        }
    }
}

impl AgentRuntime {
    /// 建立一个来源明确的只读视图；四条纯读链共用这一入口。
    ///
    /// 只有 registry 中完整发布且仍 Open 的同代 owner 能提供 live 事实；否则按 archive
    /// 同事务切面、Current 纯暂停投影、无事实依次分类。这里不做 try/fallback 链：每个分支
    /// 都对应一个真实来源，缺失与损坏分别返回。
    pub(crate) async fn observe_thread_read(&self, agent_id: AgentId) -> Result<ThreadReadView> {
        let agent = self.agent(agent_id).await?;
        // 资源移交完成前的实体还不是可读产品 Thread：这与旧的四入口一致，且不涉及执行装配。
        if !agent.is_registered() {
            return Err(crate::RuntimeError::ThreadNotFound(agent_id.to_string()));
        }
        let summary = agent.summary.read().await.clone();
        crate::runtime_thread_events::ensure_readable_product_thread(&summary)?;
        match self.agent_registry.observe_published(agent_id) {
            Some(published) => live::read_view(self, &agent, summary, published).await,
            None => cold::read_view(self, &agent, summary).await,
        }
    }

    /// 读取当前活跃轮；只有 live 来源才提供完整载荷。
    ///
    /// 非 live 来源一律不提供 `history`：当前不可观察不等于实时确认无活动轮，调用方也不能
    /// 据此推断执行已结束。
    pub(crate) async fn active_turn_read(
        &self,
        agent_id: AgentId,
    ) -> Result<ThreadActiveTurnObservation> {
        let view = self.observe_thread_read(agent_id).await?;
        let history = if let ThreadObservation::Live { .. } = &view.snapshot.observation {
            match view.snapshot.active_turn.clone() {
                Some(turn) => Some(self.read_active_turn_history(agent_id, turn).await?),
                None => None,
            }
        } else {
            None
        };
        Ok(ThreadActiveTurnObservation {
            observation: view.snapshot.observation.clone(),
            history,
        })
    }
}

/// 用同一持久切面补齐产品摘要：SDK 累计用量与最近一条终态轮次。
///
/// 两者都不重算：usage 来自切面的 `UsageSummary`，last_turn 来自 archive 的终态轮次。
pub(super) async fn apply_summary_facts(
    runtime: &AgentRuntime,
    agent_id: AgentId,
    mut summary: AgentSummary,
    state: &CoreThreadSnapshot,
) -> Result<AgentSummary> {
    summary.usage = crate::thread_projection::project_usage_snapshot(
        &state.usage_summary,
        summary.updated_at.timestamp(),
    );
    summary.last_turn = runtime
        .completed_thread_turn(agent_id, None)
        .await?
        .map(|history| history.turn);
    Ok(summary)
}

/// 把观察结果装进视图，并让摘要携带同一快照。
pub(super) fn read_view(mut summary: AgentSummary, snapshot: ThreadSnapshot) -> ThreadReadView {
    summary.runtime = Some(snapshot.clone());
    ThreadReadView { summary, snapshot }
}
