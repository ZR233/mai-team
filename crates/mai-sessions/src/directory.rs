//! 服务停止准入和按 Agent 分开的写端、冷读与清理租约。

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use any_agent::{
    context::ResourceReference,
    model::InferenceBillingRecord,
    thread::{ToolDelivery, TurnRecord, cold::DurableToolTask},
};
use tokio::sync::watch;
use tokio::sync::{Mutex as AsyncMutex, OwnedRwLockReadGuard, RwLock};
use uuid::Uuid as AgentId;

use crate::{
    BillingEntry, BillingQuery, HistoryPage, HistoryQuery, Result, SessionReadLease,
    SessionStoreError, archive, billing,
    layout::{LAYOUT, Paths},
    lease::{SessionLease, Writer},
    read::ReadGuard,
    sink::Budget,
};

/// 新布局的会话目录。Agent 装配者应先获取独占租约，再创建 SDK owner。
#[derive(Debug)]
pub struct SessionStores {
    root: PathBuf,
    billing_writer: Arc<billing::LedgerWriter>,
    closing: AtomicBool,
    admission: Arc<RwLock<()>>,
    slots: Mutex<HashMap<AgentId, Arc<Slot>>>,
    budget: Arc<Budget>,
}

#[derive(Debug, Default)]
pub(super) struct Slot {
    pub access: Arc<RwLock<()>>,
    pub writer: AsyncMutex<Option<Arc<Writer>>>,
    /// 该会话 archive 的 monotonic durable 水位通知；writer 与 read lease 共用同一份。
    pub published: Arc<PublishedWatermark>,
}

/// 会话 archive 的 durable 水位通知。
///
/// 归属在 [`Slot`]，不是 writer 私有：writer 成功 append 后推进，read lease 在 writer 出现
/// 之前即可订阅同一水位。它只表示“数据可能前进”，真实基线永远取 archive 的同事务切点；
/// 初值从真实 archive 水位单调合并，不回退、不新建持久结构。
#[derive(Debug)]
pub(super) struct PublishedWatermark {
    sender: watch::Sender<u64>,
}

impl Default for PublishedWatermark {
    fn default() -> Self {
        Self {
            sender: watch::channel(0).0,
        }
    }
}

impl PublishedWatermark {
    /// 单调合并一个真实 archive 水位；更旧的值不会让通知回退。
    pub(super) fn advance(&self, watermark: u64) {
        self.sender.send_if_modified(|current| {
            if watermark > *current {
                *current = watermark;
                true
            } else {
                false
            }
        });
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<u64> {
        self.sender.subscribe()
    }
}

impl SessionStores {
    /// `root` 为宿主配置的会话根。打开、读取和保留期操作只访问 `any-agent-v1` 子布局。
    pub fn new(root: PathBuf) -> Self {
        Self {
            root: root.join(LAYOUT),
            billing_writer: Arc::default(),
            closing: AtomicBool::new(false),
            admission: Arc::default(),
            slots: Mutex::default(),
            budget: Arc::default(),
        }
    }

    /// 在启动或恢复 SDK owner 前独占 Agent 的写端。
    pub async fn open(&self, id: AgentId) -> Result<SessionLease> {
        let admitted = self.admit().await?;
        let slot = self.slot(id);
        let paths = self.paths(id);
        let budget = Arc::clone(&self.budget);
        let published = Arc::clone(&slot.published);
        tokio::spawn(async move {
            let _admitted = admitted;
            let _access = slot.access.read().await;
            let mut active = slot.writer.lock().await;
            if active.is_some() {
                return Err(SessionStoreError::Busy(id));
            }
            let writer = Arc::new(Writer::open(paths, budget, published).await?);
            *active = Some(Arc::clone(&writer));
            Ok(SessionLease::new(Arc::clone(&slot), writer))
        })
        .await?
    }

    /// 打开**已存在**会话的独占写端。没有会话目录时返回 `None`，不为只读控制面创建空会话。
    ///
    /// 存在性检查先于写端打开，因为写端会创建布局与 Agent 目录。真正的排他仍由写端锁决定，
    /// 并发装配期间返回 [`SessionStoreError::Busy`] 而不是排队。
    pub async fn open_existing(&self, id: AgentId) -> Result<Option<SessionLease>> {
        let paths = self.paths(id);
        let exists = tokio::task::spawn_blocking(move || paths.check_agent_dir()).await??;
        if !exists {
            return Ok(None);
        }
        self.open(id).await.map(Some)
    }

    /// 准入一次短期冷读。没有历史的 Agent 可返回空页，也无需启动执行 owner。
    pub async fn read(&self, id: AgentId) -> Result<SessionReadLease> {
        let service = self.admit().await?;
        let slot = self.slot(id);
        let agent = Arc::clone(&slot.access).read_owned().await;
        let paths = self.paths(id);
        tokio::task::spawn_blocking(move || {
            let file = paths.reader()?;
            // 读端在 writer 出现前也能拿到真实水位：存在会话时用同一次冷读播种，
            // 不存在时不产生任何目录、数据库或锁文件之外的状态。
            if file.is_some() {
                slot.published.advance(archive::durable_through(&paths)?);
            }
            Ok(SessionReadLease {
                paths,
                slot,
                guard: Arc::new(ReadGuard {
                    _service: service,
                    _agent: agent,
                    _file: file,
                }),
            })
        })
        .await?
    }

    pub async fn history(&self, id: AgentId, query: HistoryQuery) -> Result<HistoryPage> {
        self.read(id).await?.history(query).await
    }

    pub async fn tool_task(
        &self,
        id: AgentId,
        task_or_call: &str,
    ) -> Result<Option<DurableToolTask>> {
        self.read(id).await?.tool_task(task_or_call).await
    }

    pub async fn tool_delivery(&self, id: AgentId, call_id: &str) -> Result<Option<ToolDelivery>> {
        self.read(id).await?.tool_delivery(call_id).await
    }

    pub async fn tool_resource(
        &self,
        id: AgentId,
        task_or_call: &str,
        resource_id: &str,
    ) -> Result<Option<ResourceReference>> {
        self.read(id)
            .await?
            .tool_resource(task_or_call, resource_id)
            .await
    }

    pub async fn latest_completed_turn(&self, id: AgentId) -> Result<Option<TurnRecord>> {
        self.read(id).await?.latest_completed_turn().await
    }

    pub async fn completed_turn(&self, id: AgentId, turn_id: &str) -> Result<Option<TurnRecord>> {
        self.read(id).await?.completed_turn(turn_id).await
    }

    /// 查询全局或指定 Agent 的持久结算。保留期回收会话不会回收账本。
    pub async fn billing_page(&self, query: BillingQuery) -> Result<Vec<BillingEntry>> {
        let admitted = self.admit().await?;
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let _admitted = admitted;
            billing::page(&root, query)
        })
        .await?
    }

    /// 按 SDK 轮次精确分页账本；续跑轮没有受理输入时使用。
    pub async fn billing_before_turn(
        &self,
        query: crate::BillingBeforeTurn,
    ) -> Result<Vec<BillingEntry>> {
        let admitted = self.admit().await?;
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let _admitted = admitted;
            billing::before_turn(&root, query)
        })
        .await?
    }

    /// 按原始账本游标倒序读取一个 Agent 的已保存结算。
    pub async fn billing_before(&self, query: crate::BillingBefore) -> Result<Vec<BillingEntry>> {
        let admitted = self.admit().await?;
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let _admitted = admitted;
            billing::before(&root, query)
        })
        .await?
    }

    pub async fn billing(&self, id: AgentId) -> Result<Vec<InferenceBillingRecord>> {
        let mut query = BillingQuery {
            agent_id: Some(id),
            limit: 1000,
            ..BillingQuery::default()
        };
        let mut records = Vec::new();
        loop {
            let page = self.billing_page(query).await?;
            if let Some(last) = page.last() {
                query.after = last.cursor;
            }
            let done = page.len() < query.limit;
            records.extend(page.into_iter().map(|entry| entry.record));
            if done {
                return Ok(records);
            }
        }
    }

    /// 重试已停止准入的写端关闭。仍在运行的 owner 也通过此入口先停止再排空。
    pub async fn close(&self, id: AgentId) -> Result<()> {
        let slot = self.slots.lock().expect("会话目录").get(&id).cloned();
        if let Some(slot) = slot {
            tokio::spawn(async move { slot.close(None).await }).await??;
        }
        Ok(())
    }

    /// 等待受理的读租约，按宿主确认的生命周期释放会话数据。
    pub async fn delete(&self, id: AgentId, scope: crate::SessionRemoval) -> Result<bool> {
        let admitted = self.admit().await?;
        let slot = self.slot(id);
        let paths = self.paths(id);
        tokio::spawn(async move {
            let _admitted = admitted;
            let _access = slot.access.write().await;
            let active = slot.writer.lock().await;
            if active.is_some() {
                return Err(SessionStoreError::Busy(id));
            }
            tokio::task::spawn_blocking(move || paths.delete(scope)).await?
        })
        .await?
    }

    /// 封闭服务准入，等待在途读、删和已装配写端。失败写端保留供再次关闭。
    pub async fn shutdown(&self) -> Vec<(AgentId, Arc<SessionStoreError>)> {
        self.closing.store(true, Ordering::Release);
        let _drained = self.admission.write().await;
        let slots = self
            .slots
            .lock()
            .expect("会话目录")
            .iter()
            .map(|(id, slot)| (*id, Arc::clone(slot)))
            .collect::<Vec<_>>();
        // 所有关闭都由独立任务持有，使调用方取消不截断任何已开始的关闭。
        let waiting = slots.into_iter().map(|(id, slot)| async move {
            let result = tokio::spawn(async move { slot.close(None).await }).await;
            result
                .map_err(SessionStoreError::from)
                .and_then(std::convert::identity)
                .err()
                .map(|error| (id, Arc::new(error)))
        });
        let errors: Vec<_> = futures::future::join_all(waiting)
            .await
            .into_iter()
            .flatten()
            .collect();
        if errors.is_empty() {
            let writer = Arc::clone(&self.billing_writer);
            tokio::task::spawn_blocking(move || writer.close())
                .await
                .expect("关闭计费写连接");
        }
        errors
    }

    fn paths(&self, id: AgentId) -> Paths {
        Paths {
            id,
            layout: self.root.clone(),
            billing_writer: Arc::clone(&self.billing_writer),
        }
    }

    async fn admit(&self) -> Result<OwnedRwLockReadGuard<()>> {
        if self.closing.load(Ordering::Acquire) {
            return Err(SessionStoreError::Stopped);
        }
        let guard = Arc::clone(&self.admission).read_owned().await;
        if self.closing.load(Ordering::Acquire) {
            return Err(SessionStoreError::Stopped);
        }
        Ok(guard)
    }

    fn slot(&self, id: AgentId) -> Arc<Slot> {
        let mut slots = self.slots.lock().expect("会话目录");
        slots.retain(|_, slot| {
            Arc::strong_count(slot) > 1
                || Arc::strong_count(&slot.access) > 1
                || slot
                    .writer
                    .try_lock()
                    .map_or(true, |writer| writer.is_some())
        });
        slots.entry(id).or_default().clone()
    }
}

impl Slot {
    pub async fn close(&self, expected: Option<&Arc<Writer>>) -> Result<()> {
        let mut active = self.writer.lock().await;
        if let Some(writer) = active.as_ref()
            && expected.is_none_or(|expected| Arc::ptr_eq(expected, writer))
        {
            writer.close().await?;
            *active = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_ledger_writer_lives_until_directory_shutdown() {
        let root = tempfile::tempdir().unwrap();
        let stores = SessionStores::new(root.path().to_owned());
        std::fs::create_dir_all(&stores.root).unwrap();
        let wal = stores
            .paths(AgentId::new_v4())
            .ledger()
            .with_extension("sqlite3-wal");
        for _ in 0..2 {
            let paths = stores.paths(AgentId::new_v4());
            billing::record(&paths, Some(("turn", "input")), &[]).unwrap();
            assert!(wal.is_file(), "跨会话的账本连接应由目录持有");
        }
        assert!(stores.shutdown().await.is_empty());
        assert!(!wal.exists());
    }
}
