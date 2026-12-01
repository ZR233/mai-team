//! 产品 Thread 原生事件订阅、快照与历史入口。
//!
//! 订阅直接承接原生有界广播的 epoch、事件序号与同批 view；不比较快照、不自增产品事件身份。
//! 产品快照只投影允许展示的事实，已完成 Turn 的内容由 PL History 独立提供。

use std::{fmt, sync::Arc};

use mai_protocol::{
    AgentId, AgentResourceState, AgentSummary, ThreadContextDisposition, ThreadNotification,
    ThreadNotificationEnvelope, ThreadSnapshot, ThreadSubscriptionUpdate, ThreadTurnHistory,
    ThreadTurnPage,
};
use pl_core::thread::{
    CoreEvent, LoopEventSubscription, ThreadLifecycle, ThreadSnapshot as CoreThreadSnapshot,
};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use crate::runtime_agent_api::project_thread_snapshot;
use crate::state::AgentRecord;
use crate::thread_projection::{project_live_turn, read_associated_turn_items, read_turn_page};
use crate::{AgentRuntime, Result, RuntimeError};

/// 权限校验后的原生 Thread 事件订阅；删除撤销优先于首帧与已排队广播。
pub struct MaiThreadEventSubscription {
    inner: LoopEventSubscription,
    agent: Arc<AgentRecord>,
    thread_id: String,
    lifecycle: CancellationToken,
    initial: bool,
    closed: bool,
}

impl fmt::Debug for MaiThreadEventSubscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MaiThreadEventSubscription")
            .field("thread_id", &self.thread_id)
            .field("epoch", &self.inner.runtime_epoch)
            .field("last_event_seq", &self.inner.last_event_seq)
            .finish_non_exhaustive()
    }
}

impl MaiThreadEventSubscription {
    /// 首帧使用订阅原子切面，之后每个原生 batch 恰好产生一个产品通知。
    pub async fn recv(&mut self) -> Option<ThreadSubscriptionUpdate> {
        if self.closed || self.lifecycle.is_cancelled() {
            return None;
        }
        if self.initial {
            self.initial = false;
            let snapshot = match self.project(&self.inner.view).await {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    self.closed = true;
                    tracing::warn!(thread_id = %self.thread_id, %error, "Thread 首帧投影失败，关闭订阅");
                    return None;
                }
            };
            if self.lifecycle.is_cancelled() {
                return None;
            }
            let live_turn = project_live_turn(&self.inner.view, &snapshot).map(Box::new);
            return Some(ThreadSubscriptionUpdate::Snapshot {
                snapshot: Box::new(snapshot),
                live_turn,
                epoch: self.inner.runtime_epoch.to_string(),
                last_event_seq: self.inner.last_event_seq,
            });
        }
        let received = tokio::select! {
            biased;
            _ = self.lifecycle.cancelled() => return None,
            batch = self.inner.receiver.recv() => batch,
        };
        let batch = match received {
            Ok(batch) => batch,
            Err(RecvError::Closed) => return None,
            Err(RecvError::Lagged(dropped)) => {
                self.closed = true;
                return Some(self.notification(
                    self.inner.last_event_seq,
                    ThreadNotification::Lagged { dropped },
                ));
            }
        };
        if batch.thread_id.as_ref() != self.thread_id
            || batch.runtime_epoch != self.inner.runtime_epoch
            || self.inner.last_event_seq.checked_add(1) != Some(batch.event_seq)
        {
            self.closed = true;
            return Some(self.notification(
                self.inner.last_event_seq,
                ThreadNotification::Lagged { dropped: 0 },
            ));
        }
        let snapshot = match self.project(&batch.view).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(thread_id = %self.thread_id, %error, "Thread 事件投影失败，关闭订阅");
                self.closed = true;
                return None;
            }
        };
        if self.lifecycle.is_cancelled() {
            return None;
        }
        // 只使用 typed 事件判定历史变化，不把上下文或原始事件透传给浏览器。
        let history_changed = batch.events.iter().any(|event| match event {
            CoreEvent::Durable(_) => true,
            CoreEvent::Live(_) => false,
        });
        let live_turn = project_live_turn(&batch.view, &snapshot).map(Box::new);
        let update = self.notification(
            batch.event_seq,
            ThreadNotification::SnapshotUpdated {
                live_turn,
                snapshot: Box::new(snapshot),
                history_changed,
            },
        );
        self.inner.last_event_seq = batch.event_seq;
        Some(update)
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    async fn project(&self, state: &CoreThreadSnapshot) -> Result<ThreadSnapshot> {
        let summary = self.agent.summary.read().await.clone();
        ensure_readable_product_thread(&summary)?;
        ensure_live_canonical_thread(&self.thread_id, state)?;
        let active_mcp_servers = self.agent.active_mcp_servers.read().await;
        project_thread_snapshot(&summary, state, &active_mcp_servers)
    }

    fn notification(
        &self,
        event_seq: u64,
        notification: ThreadNotification,
    ) -> ThreadSubscriptionUpdate {
        ThreadSubscriptionUpdate::Notification {
            notification: Box::new(ThreadNotificationEnvelope {
                thread_id: self.thread_id.clone(),
                epoch: self.inner.runtime_epoch.to_string(),
                base_event_seq: self.inner.last_event_seq,
                event_seq,
                notification,
            }),
        }
    }
}

impl AgentRuntime {
    /// 校验产品 Thread 所有权后建立隔离的 canonical subscription。
    pub async fn subscribe_thread(
        self: &Arc<Self>,
        thread_id: String,
    ) -> Result<MaiThreadEventSubscription> {
        let product_agent_id = parse_thread_agent_id(&thread_id)?;
        let agent = self.agent(product_agent_id).await?;
        let summary = agent.summary.read().await.clone();
        ensure_readable_product_thread(&summary)?;
        let lifecycle = self
            .state
            .thread_subscriptions
            .guard(product_agent_id)
            .await
            .ok_or_else(|| RuntimeError::ThreadNotFound(thread_id.clone()))?;
        let resident = self.ensure_thread(product_agent_id).await?;
        ensure_live_canonical_thread(&thread_id, &resident.handle.snapshot())?;
        let inner = resident.handle.subscribe_events();
        Ok(MaiThreadEventSubscription {
            inner,
            agent,
            thread_id,
            lifecycle,
            initial: true,
            closed: false,
        })
    }

    /// 读取一个产品 Thread 的 authoritative snapshot。
    pub async fn thread_snapshot(self: &Arc<Self>, thread_id: String) -> Result<ThreadSnapshot> {
        let product_agent_id = parse_thread_agent_id(&thread_id)?;
        let agent = self.agent(product_agent_id).await?;
        let summary = agent.summary.read().await.clone();
        ensure_readable_product_thread(&summary)?;
        let resident = self.ensure_thread(product_agent_id).await?;
        let state = resident.handle.snapshot();
        ensure_live_canonical_thread(&thread_id, &state)?;
        let active_mcp_servers = agent.active_mcp_servers.read().await;
        project_thread_snapshot(&summary, &state, &active_mcp_servers)
    }

    /// 已提交正文取自 PL History，当前预览取自同一原生 view。
    pub async fn active_thread_turn_history(
        self: &Arc<Self>,
        agent_id: AgentId,
    ) -> Result<Option<ThreadTurnHistory>> {
        let agent = self.agent(agent_id).await?;
        let summary = agent.summary.read().await.clone();
        ensure_readable_product_thread(&summary)?;
        let Some(resident) = self.resident_thread(agent_id) else {
            return Ok(None);
        };
        let view = resident.handle.subscribe_events().view;
        ensure_live_canonical_thread(&agent_id.to_string(), &view)?;
        let active_mcp_servers = agent.active_mcp_servers.read().await;
        let snapshot = project_thread_snapshot(&summary, &view, &active_mcp_servers)?;
        drop(active_mcp_servers);
        let Some(turn) = snapshot.active_turn.clone() else {
            return Ok(None);
        };
        resident
            .session
            .flush_history()
            .await
            .map_err(RuntimeError::SessionStore)?;
        let reader = resident.session.history();
        let cut = reader.capture().await?;
        let mut items = read_associated_turn_items(&reader, &turn, &cut)
            .await
            .map_err(|error| {
                RuntimeError::History(pl_studio_runtime::history::HistoryError::Integrity(
                    error.to_string(),
                ))
            })?;
        if let Some(live) = project_live_turn(&view, &snapshot) {
            for item in live.items {
                if let Some(incoming) = item.tool() {
                    items.retain(|stored| {
                        stored.tool().is_none_or(|tool| {
                            tool.invocation().tool_call_id() != incoming.invocation().tool_call_id()
                        })
                    });
                }
                items.push(item);
            }
        }
        for (index, item) in items.iter_mut().enumerate() {
            item.ordinal = index as u64 + 1;
        }
        Ok(Some(ThreadTurnHistory {
            turn,
            items,
            context_disposition: ThreadContextDisposition::Active,
        }))
    }

    /// Review Run 只展示归属本次 input 的活动 Turn；冷 reviewer 无需为读取 Run 启动容器。
    pub(crate) async fn active_review_turn_history(
        self: &Arc<Self>,
        agent_id: AgentId,
        input_id: &str,
    ) -> Result<Option<ThreadTurnHistory>> {
        if let Some(resident) = self.resident_thread(agent_id) {
            if let Some(active) = self.active_thread_turn_history(agent_id).await?
                && active.turn.input_id.as_deref() == Some(input_id)
            {
                return Ok(Some(active));
            }
            resident
                .session
                .flush_history()
                .await
                .map_err(RuntimeError::SessionStore)?;
        }
        let reader = self.session_history.reader(agent_id).await?;
        Ok(
            crate::projects::review::history::snapshot(&reader, agent_id, input_id)
                .await?
                .history,
        )
    }

    /// 冷历史仅依赖 PL History reader；驻留 Thread 先等待原生历史 writer。
    pub async fn thread_turns(
        &self,
        thread_id: String,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<ThreadTurnPage> {
        let agent_id = parse_thread_agent_id(&thread_id)?;
        let agent = self.agent(agent_id).await?;
        {
            let summary = agent.summary.read().await;
            ensure_readable_product_thread(&summary)?;
        }
        if let Some(resident) = self.resident_thread(agent_id) {
            resident
                .session
                .flush_history()
                .await
                .map_err(RuntimeError::SessionStore)?;
        }
        let reader = self.session_history.reader(agent_id).await?;
        read_turn_page(&reader, &thread_id, cursor, limit)
            .await
            .map_err(|error| {
                RuntimeError::History(pl_studio_runtime::history::HistoryError::Integrity(
                    error.to_string(),
                ))
            })
    }
}

pub(crate) fn ensure_readable_product_thread(summary: &AgentSummary) -> Result<()> {
    match summary.resource.state {
        AgentResourceState::Provisioning
        | AgentResourceState::Ready
        | AgentResourceState::Failed => Ok(()),
        AgentResourceState::Deleting | AgentResourceState::Deleted => {
            Err(RuntimeError::ThreadNotFound(summary.id.to_string()))
        }
    }
}

/// canonical Thread 是否仍处于可观察的 open 生命周期。
pub(crate) fn ensure_live_canonical_thread(
    thread_id: &str,
    snapshot: &CoreThreadSnapshot,
) -> Result<()> {
    match snapshot.lifecycle {
        ThreadLifecycle::Open => Ok(()),
        ThreadLifecycle::Closing | ThreadLifecycle::Closed => {
            Err(RuntimeError::ThreadNotFound(thread_id.to_owned()))
        }
    }
}

fn parse_thread_agent_id(thread_id: &str) -> Result<AgentId> {
    AgentId::parse_str(thread_id).map_err(|error| {
        RuntimeError::InvalidInput(format!("invalid product Thread id `{thread_id}`: {error}"))
    })
}

#[cfg(test)]
mod tests;
