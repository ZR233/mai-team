//! 把会话使用权带入 ColdStore 和历史读取；最后一个租约负责排空 writer。

use std::{ops::Deref, sync::Arc};

use mai_protocol::AgentId;
use pl_core::{
    persistence::{SessionStoreError, SqliteSessionStore},
    thread::{
        ThreadEffectBatch, UsageSummary,
        cold::{ColdStore, ColdStoreError, DurableToolTask, StoragePressure, ThreadWrite},
    },
};

use super::directory::{SessionDirectory, SessionSlot};

#[derive(Debug)]
pub(super) struct LeaseOwner {
    pub(super) store: SqliteSessionStore,
    pub(super) directory: Arc<SessionDirectory>,
    pub(super) slot: Arc<SessionSlot>,
    pub(super) id: AgentId,
    pub(super) runtime: tokio::runtime::Handle,
}

impl Drop for LeaseOwner {
    fn drop(&mut self) {
        let directory = Arc::clone(&self.directory);
        let slot = Arc::clone(&self.slot);
        let id = self.id;
        slot.changed.notify_waiters();
        self.runtime.spawn(async move {
            if let Err(error) = directory.release_slot(id, &slot).await {
                // 目录保留失败的 owner；下次读取、关闭或全局 shutdown 会重试同一责任。
                tracing::error!(agent_id = %id, %error, "session writer release failed");
            }
        });
    }
}

/// 同一会话的共享使用权；只要 Thread 或读取者仍持有它，就不能关闭独占 writer。
#[derive(Debug, Clone)]
pub struct SessionLease(pub(super) Arc<LeaseOwner>);

impl Deref for SessionLease {
    type Target = SqliteSessionStore;

    fn deref(&self) -> &Self::Target {
        &self.0.store
    }
}

impl SessionLease {
    /// 明确结束一次读取，并等待最后一个使用者的 writer 完成排空；取消由 Drop 接续释放。
    pub async fn release(self) -> Result<(), SessionStoreError> {
        let directory = Arc::clone(&self.0.directory);
        let slot = Arc::clone(&self.0.slot);
        let id = self.0.id;
        drop(self);
        directory.release_slot(id, &slot).await
    }
}

impl ColdStore for SessionLease {
    fn fold_usage(&self, summary: &mut UsageSummary, effect: &ThreadEffectBatch) {
        self.0.store.fold_usage(summary, effect);
    }

    fn reserve_observed_item(&self, thread_id: &str, item_id: &str) -> Result<(), ColdStoreError> {
        self.0.store.reserve_observed_item(thread_id, item_id)
    }

    fn reserve_operation_output(
        &self,
        thread_id: &str,
        operation_id: &str,
        max_bytes: u64,
    ) -> Result<u64, ColdStoreError> {
        self.0
            .store
            .reserve_operation_output(thread_id, operation_id, max_bytes)
    }

    fn charge_operation_output(
        &self,
        thread_id: &str,
        operation_id: &str,
        accepted_bytes: u64,
    ) -> Result<(), ColdStoreError> {
        self.0
            .store
            .charge_operation_output(thread_id, operation_id, accepted_bytes)
    }

    fn release_operation_output(&self, thread_id: &str, operation_id: &str) {
        self.0
            .store
            .release_operation_output(thread_id, operation_id);
    }

    fn pressure(&self, thread_id: &str) -> StoragePressure {
        self.0.store.pressure(thread_id)
    }

    fn subscribe_pressure(&self, thread_id: &str) -> Option<tokio::sync::watch::Receiver<()>> {
        self.0.store.subscribe_pressure(thread_id)
    }

    fn admit(&self, thread_id: &str, write: ThreadWrite) -> Result<(), ColdStoreError> {
        self.0.store.admit(thread_id, write)
    }

    async fn flush(&self, thread_id: &str, sequence: u64) -> Result<(), ColdStoreError> {
        ColdStore::flush(&self.0.store, thread_id, sequence).await
    }

    async fn read_tool_task(
        &self,
        thread_id: &str,
        task_id: &str,
    ) -> Result<Option<DurableToolTask>, ColdStoreError> {
        self.0.store.read_tool_task(thread_id, task_id).await
    }
}
