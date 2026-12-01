//! 会话独占 writer 的装配、排空和退役；不同 Agent 的 I/O 不持有同一把目录锁。

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use mai_protocol::AgentId;
use pl_core::persistence::{SessionStoreError, SqliteSessionOptions, SqliteSessionStore};
use tokio::sync::{Mutex as AsyncMutex, Notify};

use super::lease::{LeaseOwner, SessionLease};

#[derive(Debug)]
pub(super) struct SessionDirectory {
    root: PathBuf,
    entries: Mutex<HashMap<AgentId, Arc<SessionSlot>>>,
    closing: AtomicBool,
}

#[derive(Debug, Default)]
pub(super) struct SessionSlot {
    state: AsyncMutex<SlotState>,
    pub(super) changed: Notify,
}

#[derive(Debug, Default)]
enum SlotState {
    #[default]
    Empty,
    Open {
        store: SqliteSessionStore,
        users: Weak<LeaseOwner>,
    },
    Removed,
}

impl SessionDirectory {
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            entries: Mutex::new(HashMap::new()),
            closing: AtomicBool::new(false),
        }
    }

    fn slot(&self, id: AgentId) -> Arc<SessionSlot> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(id)
            .or_default()
            .clone()
    }

    fn remove(&self, id: AgentId, slot: &Arc<SessionSlot>) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries
            .get(&id)
            .is_some_and(|entry| Arc::ptr_eq(entry, slot))
        {
            entries.remove(&id);
        }
        slot.changed.notify_waiters();
    }

    pub(super) async fn acquire(
        self: &Arc<Self>,
        id: AgentId,
    ) -> Result<SessionLease, SessionStoreError> {
        loop {
            if self.closing.load(Ordering::Acquire) {
                return Err(SessionStoreError::Stopped);
            }
            let slot = self.slot(id);
            let mut state = slot.state.lock().await;
            if self.closing.load(Ordering::Acquire) {
                if matches!(&*state, SlotState::Empty) {
                    *state = SlotState::Removed;
                    self.remove(id, &slot);
                }
                return Err(SessionStoreError::Stopped);
            }
            match &*state {
                SlotState::Removed => continue,
                SlotState::Open { users, .. } => {
                    if let Some(owner) = users.upgrade() {
                        return Ok(SessionLease(owner));
                    }
                    // 前一次关闭失败的 owner 必须先完成原关闭责任，不能复用停止中的 writer。
                    Self::stop(&mut state).await?;
                }
                SlotState::Empty => {}
            }
            let store = match SqliteSessionStore::open(self.options(id)).await {
                Ok(store) => store,
                Err(error) => {
                    *state = SlotState::Removed;
                    self.remove(id, &slot);
                    return Err(error);
                }
            };
            let owner = Arc::new(LeaseOwner {
                store: store.clone(),
                directory: Arc::clone(self),
                slot: Arc::clone(&slot),
                id,
                runtime: tokio::runtime::Handle::current(),
            });
            *state = SlotState::Open {
                store,
                users: Arc::downgrade(&owner),
            };
            return Ok(SessionLease(owner));
        }
    }

    fn options(&self, id: AgentId) -> SqliteSessionOptions {
        SqliteSessionOptions {
            path: self.root.join(id.to_string()).join("history.sqlite"),
        }
    }

    async fn stop(state: &mut SlotState) -> Result<(), SessionStoreError> {
        match state {
            SlotState::Open { store, .. } => {
                // 先重试同一 writer 留下的原写入；未确认 durable 的事实仍由原 owner 保有。
                store.retry();
                store
                    .shutdown()
                    .await
                    .map_err(SessionStoreError::MaintenanceShutdown)?;
            }
            SlotState::Empty | SlotState::Removed => {}
        }
        *state = SlotState::Empty;
        Ok(())
    }

    pub(super) async fn release_slot(
        &self,
        id: AgentId,
        slot: &Arc<SessionSlot>,
    ) -> Result<(), SessionStoreError> {
        let mut state = slot.state.lock().await;
        if let SlotState::Open { users, .. } = &*state
            && users.strong_count() != 0
        {
            return Ok(());
        }
        Self::stop(&mut state).await?;
        *state = SlotState::Removed;
        self.remove(id, slot);
        Ok(())
    }

    pub(super) async fn close_idle(&self, id: AgentId) -> Result<(), SessionStoreError> {
        let slot = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .cloned();
        if let Some(slot) = slot {
            self.release_slot(id, &slot).await?;
        }
        Ok(())
    }

    pub(super) async fn delete(&self, id: AgentId) -> Result<bool, SessionStoreError> {
        loop {
            if self.closing.load(Ordering::Acquire) {
                return Err(SessionStoreError::Stopped);
            }
            let slot = self.slot(id);
            let changed = slot.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let mut state = slot.state.lock().await;
            if self.closing.load(Ordering::Acquire) {
                return Err(SessionStoreError::Stopped);
            }
            match &*state {
                SlotState::Removed => continue,
                SlotState::Open { users, .. } if users.strong_count() != 0 => {
                    drop(state);
                    changed.await;
                    continue;
                }
                SlotState::Open { .. } | SlotState::Empty => {}
            }
            Self::stop(&mut state).await?;
            let result =
                SqliteSessionStore::delete_session(self.options(id), &id.to_string()).await;
            *state = SlotState::Removed;
            self.remove(id, &slot);
            return result;
        }
    }

    pub(super) async fn shutdown(&self) -> Vec<(AgentId, Arc<SessionStoreError>)> {
        self.closing.store(true, Ordering::Release);
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(id, slot)| (*id, Arc::clone(slot)))
            .collect::<Vec<_>>();
        let mut failures = Vec::new();
        for (id, slot) in entries {
            let mut state = slot.state.lock().await;
            match Self::stop(&mut state).await {
                Ok(()) => {
                    *state = SlotState::Removed;
                    self.remove(id, &slot);
                }
                Err(error) => failures.push((id, Arc::new(error))),
            }
        }
        failures
    }
}
