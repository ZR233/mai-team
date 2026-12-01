//! 按产品 Agent 协调冷历史读取和保留期删除。PL 管理数据库连接和 writer。

use std::{
    collections::HashMap,
    ops::Deref,
    sync::{Arc, Mutex, Weak},
};

use mai_protocol::AgentId;
use pl_studio_runtime::history::HistoryReader;
use tokio::{
    runtime::Handle,
    sync::{OwnedRwLockReadGuard, RwLock},
};
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

use crate::{Result, RuntimeError};

#[derive(Default)]
pub(super) struct HistoryAccess {
    gates: Mutex<HashMap<AgentId, Weak<RwLock<()>>>>,
    pending: TaskTracker,
}

impl HistoryAccess {
    pub(super) fn admit(&self, id: AgentId) -> Result<(Arc<RwLock<()>>, TaskTrackerToken)> {
        let mut gates = self
            .gates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.pending.is_closed() {
            return Err(RuntimeError::ThreadNotFound(id.to_string()));
        }
        let gate = gates.get(&id).and_then(Weak::upgrade).unwrap_or_else(|| {
            gates.retain(|_, gate| gate.strong_count() > 0);
            let gate = Arc::new(RwLock::new(()));
            gates.insert(id, Arc::downgrade(&gate));
            gate
        });
        Ok((gate, self.pending.token()))
    }

    pub(super) async fn close(&self) {
        {
            let _gates = self
                .gates
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.pending.close();
        }
        self.pending.wait().await;
    }
}

/// 保持冷读取的准入，直到 PL 已经停止这次读取派生的数据库操作。
pub(crate) struct HistoryReadLease {
    reader: HistoryReader,
    runtime: Handle,
    guard: Option<(OwnedRwLockReadGuard<()>, TaskTrackerToken)>,
}

impl HistoryReadLease {
    pub(super) fn new(
        reader: HistoryReader,
        guard: OwnedRwLockReadGuard<()>,
        pending: TaskTrackerToken,
    ) -> Self {
        Self {
            reader,
            runtime: Handle::current(),
            guard: Some((guard, pending)),
        }
    }
}

impl Deref for HistoryReadLease {
    type Target = HistoryReader;

    fn deref(&self) -> &Self::Target {
        &self.reader
    }
}

impl Drop for HistoryReadLease {
    fn drop(&mut self) {
        if let Some(guard) = self.guard.take() {
            self.reader.request_close();
            let reader = self.reader.clone();
            // 请求 future 被取消时，数据库查询仍可能收尾。释放任务持有原准入直到 PL 关闭完成。
            self.runtime.spawn(async move {
                reader.close().await;
                drop(guard);
            });
        }
    }
}
