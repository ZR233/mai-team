//! 按产品 Agent ID 协调 SDK 实例的装配与回收。

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use any_agent::{
    AgentHost,
    thread::{ThreadLifecycle, input::InputDriverOptions},
};
use mai_protocol::AgentId;
use tokio::sync::Notify;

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

struct Entry {
    agent: ResidentAgent,
    close: tokio::sync::Mutex<()>,
}

struct ResidentSlot {
    entry: Arc<Entry>,
    published: bool,
}

#[derive(Default)]
struct State {
    closing: bool,
    starting: BTreeSet<AgentId>,
    entries: BTreeMap<AgentId, ResidentSlot>,
}

#[derive(Default)]
struct Registry {
    state: Mutex<State>,
    changed: Notify,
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
            if let Some(agent) = agent {
                state.entries.insert(
                    id,
                    ResidentSlot {
                        entry: Arc::new(Entry {
                            agent,
                            close: tokio::sync::Mutex::new(()),
                        }),
                        published,
                    },
                );
            }
            drop(state);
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
