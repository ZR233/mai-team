//! 按产品 Agent ID 协调 SDK 实例的装配与回收。

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use any_agent::{
    AgentHost,
    thread::{
        AgentSnapshot, CommittedEvents, HistoryExport, ThreadLifecycle, ThreadSubscription,
        current::RuntimeEpoch, input::InputDriverOptions,
    },
};
use mai_protocol::AgentId;
use std::num::NonZeroUsize;
use tokio::sync::{Notify, watch};

use crate::{Result, RuntimeError};

#[derive(Clone, Debug)]
pub(crate) struct ResidentAgent {
    pub(crate) handle: AgentHost,
    pub(crate) input_driver: InputDriverOptions,
    pub(crate) storage: Option<Arc<mai_sessions::SessionLease>>,
}

impl ResidentAgent {
    pub(crate) async fn close(&self) -> Result<()> {
        if let Some(storage) = &self.storage {
            storage.close().await?;
        }
        if self.handle.snapshot().lifecycle != ThreadLifecycle::Closed {
            self.handle.close().await?;
        }
        Ok(())
    }
}

/// 启动失败时保留需要重试关闭的实例。
pub(crate) struct AgentLaunchFailure {
    pub(crate) error: RuntimeError,
    pub(crate) cleanup: Option<Box<ResidentAgent>>,
}

impl From<RuntimeError> for AgentLaunchFailure {
    fn from(error: RuntimeError) -> Self {
        Self {
            error,
            cleanup: None,
        }
    }
}

/// 一代完整发布 owner 的生命周期中立只读端口。
///
/// 只在 setup/tools/projection 全部完成并发布后可取得。它只携带运行代、真实持久基线、
/// `observe()` 的原子视图、每订阅独立的提交 feed 与合并快照流；不携带 [`AgentHost`]、
/// resident、storage 或 Session 写租约，因此读端可以安全地把它带出 registry 的控制区。
/// 旧 owner 关闭后流自然结束，读端既不拥有它的关闭权，也不会延长它的生命。
pub(crate) struct PublishedObservation {
    pub(crate) epoch: RuntimeEpoch,
    pub(crate) history_base: u64,
    /// `AgentHost::observe()` 的原子视图；其游标与快照来自同一发布边界。
    pub(crate) snapshot: AgentSnapshot,
    /// 与 `snapshot` 同切点的每订阅独立提交 feed；游标不可与其他订阅共享。
    pub(crate) events: CommittedEvents,
    /// 同一代的合并实时快照流；每次调用都新建一个独立游标。
    pub(crate) subscription: ThreadSubscription,
}

/// 一页 SDK 原始历史 export 及其所属发布代。
///
/// 调用方必须核对 `epoch` 与自己的 feed 代一致，避免把新代的视图拼到旧代提交上。
pub(crate) struct ExportPage {
    pub(crate) epoch: RuntimeEpoch,
    pub(crate) exports: std::result::Result<Vec<Arc<HistoryExport>>, any_agent::ThreadError>,
}

struct Entry {
    agent: ResidentAgent,
    close: tokio::sync::Mutex<()>,
}

struct ResidentSlot {
    entry: Arc<Entry>,
    published: bool,
    /// 该发布代的真实持久基线；由已构造 resident 的既有 storage 复制，读端不再持 storage。
    history_base: u64,
}

#[derive(Default)]
struct State {
    closing: bool,
    starting: BTreeSet<AgentId>,
    entries: BTreeMap<AgentId, ResidentSlot>,
}

struct Registry {
    state: Mutex<State>,
    changed: Notify,
    /// 发布代变化：某 Agent 的完整发布上线或撤销。它只做通知，不是第二份 owner 注册表。
    /// 发布状态可能变化的电平信号；不携带身份，读者必须重读目标 Agent 的真实状态。
    publication: watch::Sender<()>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            changed: Notify::new(),
            publication: watch::channel(()).0,
        }
    }
}

impl Registry {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone, Default)]
pub(crate) struct AgentRegistry(Arc<Registry>);

struct Reservation {
    registry: Arc<Registry>,
    id: AgentId,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.registry.state().starting.remove(&self.id);
        self.registry.changed.notify_waiters();
    }
}

impl AgentRegistry {
    /// 同一身份只运行一次装配。等待的 HTTP 请求取消后，由装配任务继续发布或回收资源。
    pub(crate) async fn get_or_start(
        &self,
        id: AgentId,
        launch: impl Future<Output = std::result::Result<ResidentAgent, AgentLaunchFailure>>
        + Send
        + 'static,
    ) -> Result<ResidentAgent> {
        let reservation = loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self.0.state();
                if state.closing {
                    return Err(RuntimeError::InvalidInput("Agent 注册表已关闭".into()));
                }
                if let Some(slot) = state.entries.get(&id) {
                    if slot.published
                        && slot.entry.agent.handle.snapshot().lifecycle == ThreadLifecycle::Open
                    {
                        return Ok(slot.entry.agent.clone());
                    }
                    return Err(RuntimeError::AgentBusy(id));
                }
                if state.starting.insert(id) {
                    break Reservation {
                        registry: Arc::clone(&self.0),
                        id,
                    };
                }
            }
            changed.await;
        };

        tokio::spawn(async move {
            let result = launch.await;
            let mut state = reservation.registry.state();
            let (result, agent, published) = match result {
                Ok(agent) if !state.closing => (Ok(agent.clone()), Some(agent), true),
                Ok(agent) => (
                    Err(RuntimeError::InvalidInput("Agent 注册表正在关闭".into())),
                    Some(agent),
                    false,
                ),
                Err(failure) => (
                    Err(failure.error),
                    failure.cleanup.map(|entry| *entry),
                    false,
                ),
            };
            let history_base = agent.as_ref().map_or(0, |agent| {
                agent
                    .storage
                    .as_ref()
                    .map_or(0, |lease| lease.history_base())
            });
            if let Some(agent) = agent {
                state.entries.insert(
                    id,
                    ResidentSlot {
                        entry: Arc::new(Entry {
                            agent,
                            close: tokio::sync::Mutex::new(()),
                        }),
                        published,
                        history_base,
                    },
                );
            }
            drop(state);
            if published {
                let _ = reservation.registry.publication.send_replace(());
            }
            drop(reservation);
            result
        })
        .await
        .map_err(|error| RuntimeError::InvalidInput(format!("Agent 装配任务未完成：{error}")))?
    }

    /// 返回已发布的 SDK 句柄。历史查询可使用独立存储读取，避免激活会话。
    pub(crate) fn lookup(&self, id: AgentId) -> Option<ResidentAgent> {
        let state = self.0.state();
        if state.closing {
            return None;
        }
        state
            .entries
            .get(&id)
            .filter(|slot| {
                slot.published
                    && slot.entry.agent.handle.snapshot().lifecycle == ThreadLifecycle::Open
            })
            .map(|slot| slot.entry.agent.clone())
    }

    /// 只读取得当前完整发布代的观察端口；半装配、已撤销发布或非 Open 一律不暴露。
    ///
    /// 同步阶段只在 registry 的发布快照上取数：调用方拿到的是运行代、真实持久基线、
    /// `observe()` 的原子视图和一个独立快照流，返回后不再引用 `AgentHost`。
    pub(crate) fn observe_published(&self, id: AgentId) -> Option<PublishedObservation> {
        let state = self.0.state();
        if state.closing {
            return None;
        }
        let slot = state.entries.get(&id)?;
        if !slot.published || slot.entry.agent.handle.snapshot().lifecycle != ThreadLifecycle::Open
        {
            return None;
        }
        let (snapshot, events) = slot.entry.agent.handle.observe();
        Some(PublishedObservation {
            epoch: slot.entry.agent.handle.runtime_epoch(),
            history_base: slot.history_base,
            snapshot,
            events,
            subscription: slot.entry.agent.handle.subscribe(),
        })
    }

    /// 在完整发布 owner 上读取一页原始历史 export；返回后不保留 `AgentHost`。
    ///
    /// `None` 表示当前没有可观察的发布代（读端应转入冷来源）；`Some(Err)` 是 SDK 的真实
    /// 读取错误（例如保留窗口已释放），不能伪装成空页。
    pub(crate) fn read_export_page(
        &self,
        id: AgentId,
        after: u64,
        limit: NonZeroUsize,
    ) -> Option<ExportPage> {
        let state = self.0.state();
        if state.closing {
            return None;
        }
        let slot = state.entries.get(&id)?;
        if !slot.published || slot.entry.agent.handle.snapshot().lifecycle != ThreadLifecycle::Open
        {
            return None;
        }
        Some(ExportPage {
            epoch: slot.entry.agent.handle.runtime_epoch(),
            exports: slot.entry.agent.handle.history_export_page(after, limit),
        })
    }

    /// 登记发布状态可能变化；读者在建立基线之前订阅，之后重读目标 Agent 的真实发布状态。
    ///
    /// 这是电平触发的失效通知，不携带“哪个 Agent 变了”：两次唤醒之间的多次变化可以合并，
    /// 但任何一次变化都必须让读者重查自己的目标，不能按最后一次变化的身份过滤。
    pub(crate) fn subscribe_publication(&self) -> watch::Receiver<()> {
        self.0.publication.subscribe()
    }

    /// 关闭成功后释放身份。失败的实例保持隐藏，并允许后续关闭重试。
    pub(crate) async fn close(&self, id: AgentId) -> Result<()> {
        let entry = {
            let mut state = self.0.state();
            if state.starting.contains(&id) {
                return Err(RuntimeError::AgentBusy(id));
            }
            let Some(slot) = state.entries.get_mut(&id) else {
                return Ok(());
            };
            slot.published = false;
            Arc::clone(&slot.entry)
        };
        // 先通知观察者发布已撤销，再开始真正的关闭。
        let _ = self.0.publication.send_replace(());
        let _close = entry.close.lock().await;
        entry.agent.close().await?;
        let mut state = self.0.state();
        if state
            .entries
            .get(&id)
            .is_some_and(|live| Arc::ptr_eq(&live.entry, &entry))
        {
            state.entries.remove(&id);
        }
        Ok(())
    }

    pub(crate) async fn shutdown(&self) -> Vec<(AgentId, RuntimeError)> {
        self.0.state().closing = true;
        let ids = loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = self.0.state();
                if state.starting.is_empty() {
                    break state.entries.keys().copied().collect::<Vec<_>>();
                }
            }
            changed.await;
        };
        let mut failures = Vec::new();
        for id in ids {
            if let Err(error) = self.close(id).await {
                failures.push((id, error));
            }
        }
        failures
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use any_agent::Agent;

    #[tokio::test]
    async fn cancelled_waiter_does_not_release_the_shared_assembly() {
        let registry = AgentRegistry::default();
        let id = AgentId::new_v4();
        let (entered, wait_for_start) = tokio::sync::oneshot::channel();
        let (finish, allow_finish) = tokio::sync::oneshot::channel();
        let first_registry = registry.clone();
        let first = tokio::spawn(async move {
            first_registry
                .get_or_start(id, async move {
                    entered.send(()).unwrap();
                    allow_finish.await.unwrap();
                    let agent = Agent::start_without_model(id.to_string()).unwrap();
                    Ok(ResidentAgent {
                        handle: agent.host().clone(),
                        input_driver: InputDriverOptions {
                            max_model_steps: any_agent::ModelStepLimit::Unlimited,
                        },
                        storage: None,
                    })
                })
                .await
        });
        wait_for_start.await.unwrap();
        first.abort();
        let _ = first.await;
        finish.send(()).unwrap();
        let recovered = registry
            .get_or_start(id, async { panic!("并发恢复不能重新装配") })
            .await
            .unwrap();
        assert!(
            registry
                .lookup(id)
                .unwrap()
                .handle
                .same_instance(&recovered.handle)
        );
        assert!(registry.shutdown().await.is_empty());
    }
}
