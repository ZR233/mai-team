//! SDK 非阻塞 History 接收口、可靠输出额度与可重试的顺序写端。

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, Weak},
};

use any_agent::thread::{
    HistoryExport, ThreadEffectBatch, UsageSummary,
    cold::{
        ColdStoreError, DurableToolTask, MAX_OPERATION_OUTPUT_BYTES, StorageAdmissionBackpressure,
        StorageFaultKind, StorageIdleStatus, StoragePressure,
    },
    current::RuntimeEpoch,
    history_sink::HistorySink,
};
use tokio::sync::{Notify, RwLock, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    Result, SessionStoreError, archive, directory::PublishedWatermark, layout::Paths, usage,
};

const THREAD_BUDGET: u64 = 96 * 1024 * 1024;
const STORE_BUDGET: u64 = 384 * 1024 * 1024;
const QUEUE_LIMIT: usize = 128;

#[derive(Debug)]
pub(super) struct Budget {
    bytes: Mutex<u64>,
    updates: watch::Sender<()>,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            bytes: Mutex::new(0),
            updates: watch::channel(()).0,
        }
    }
}

#[derive(Debug, Default)]
struct Reservation {
    limit: u64,
    accepted: u64,
    transferred: u64,
    /// 已按实际接纳字节计入线程与进程预算的数量；释放时只归还这部分。
    charged: u64,
}

#[derive(Debug)]
struct Pending {
    export: Arc<HistoryExport>,
    bytes: u64,
}

#[derive(Debug, Default)]
struct Progress {
    queue: VecDeque<Pending>,
    outputs: HashMap<String, Reservation>,
    bytes: u64,
    durable: u64,
    generation: u64,
    recovered: Option<u64>,
    fault: Option<Arc<ColdStoreError>>,
}

#[derive(Debug)]
pub(super) struct HistoryWriter {
    pub paths: Paths,
    base: u64,
    pub epoch: RuntimeEpoch,
    budget: Arc<Budget>,
    progress: Mutex<Progress>,
    // 独占写端串行复用一个连接，读端在提交之间仍能附着同一 WAL。
    archive: tokio::sync::Mutex<Option<rusqlite::Connection>>,
    changed: Arc<Notify>,
    published: Arc<PublishedWatermark>,
    pub reads: Arc<RwLock<()>>,
    pub stopped: CancellationToken,
}

impl HistoryWriter {
    pub fn new(
        paths: Paths,
        base: u64,
        epoch: RuntimeEpoch,
        budget: Arc<Budget>,
        published: Arc<PublishedWatermark>,
    ) -> Arc<Self> {
        Arc::new(Self {
            paths,
            base,
            epoch,
            budget,
            progress: Mutex::default(),
            archive: tokio::sync::Mutex::default(),
            changed: Arc::new(Notify::new()),
            published,
            reads: Arc::default(),
            stopped: CancellationToken::new(),
        })
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().expect("History 写端进度")
    }

    pub fn durable_sequence(&self) -> u64 {
        self.progress().durable
    }

    pub fn subscribe_published(&self) -> watch::Receiver<u64> {
        self.published.subscribe()
    }

    pub fn follow(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let writer = Arc::downgrade(self);
        let changed = Arc::clone(&self.changed);
        let stopped = self.stopped.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = stopped.cancelled() => break,
                    () = changed.notified() => {},
                }
                let Some(writer) = writer.upgrade() else {
                    break;
                };
                let _ = writer.drain(Drain::Background).await;
            }
        })
    }

    pub async fn close_archive(&self) -> Result<()> {
        // 最后一个连接关闭可能触发检查点，必须在交还文件租约前完成。
        if let Some(db) = self.archive.lock().await.take() {
            tokio::task::spawn_blocking(move || drop(db)).await?;
        }
        Ok(())
    }

    pub async fn drain(&self, mode: Drain) -> Result<()> {
        let mut archive = self.archive.lock().await;
        loop {
            // I/O 期间原 export 仍在队首，只有 SQLite 提交成功才能移除。
            let export = {
                let progress = self.progress();
                if let (Drain::Background, Some(error)) = (mode, &progress.fault) {
                    return Err(SessionStoreError::Write(Arc::clone(error)));
                }
                progress
                    .queue
                    .front()
                    .map(|entry| Arc::clone(&entry.export))
            };
            let Some(export) = export else { return Ok(()) };
            let sequence = export.effect.sequence;
            let paths = self.paths.clone();
            let epoch = self.epoch;
            let base = self.base;
            let mut db = archive.take();
            let result = tokio::task::spawn_blocking(move || {
                archive::append(&mut db, &paths, epoch, base, &export)?;
                Ok(db)
            })
            .await
            .map_err(SessionStoreError::from)
            .and_then(std::convert::identity);
            let mut progress = self.progress();
            match result {
                Ok(db) => {
                    *archive = db;
                    let entry = progress.queue.pop_front().expect("单 writer 的待提交项");
                    progress.bytes -= entry.bytes;
                    *self.budget.bytes.lock().expect("共享输出额度") -= entry.bytes;
                    progress.durable = sequence;
                    // archive::append 已校验加法并提交 SQLite；不依赖 SDK 是否再发布快照。
                    // durable 水位归属 Session Slot：写入成功后才推进，读端共享同一通知。
                    self.published.advance(base + sequence);
                    if progress.fault.is_some() && progress.queue.is_empty() {
                        progress.fault = None;
                        progress.recovered = Some(progress.generation);
                    }
                }
                Err(error) => {
                    let error = Arc::new(cold_error(error));
                    if progress.fault.is_none() {
                        progress.generation = progress.generation.saturating_add(1);
                        progress.recovered = None;
                        tracing::warn!(agent_id = %self.paths.id, sequence, %error, "History 写入失败，保留原 export");
                    }
                    progress.fault = Some(Arc::clone(&error));
                    self.budget.updates.send_replace(());
                    return Err(SessionStoreError::Write(error));
                }
            }
            self.budget.updates.send_replace(());
        }
    }

    fn status(&self, progress: &Progress) -> StoragePressure {
        StoragePressure {
            thread_bytes: progress.bytes,
            store_bytes: *self.budget.bytes.lock().expect("共享输出额度"),
            durable_sequence: progress.durable,
            fault: progress
                .fault
                .as_ref()
                .map(|_| StorageFaultKind::WriteFailed),
            fault_generation: progress.generation,
            recovered_generation: progress.recovered,
            error: progress.fault.clone(),
        }
    }
}

impl Drop for HistoryWriter {
    fn drop(&mut self) {
        self.stopped.cancel();
        let bytes = self.progress.get_mut().expect("History 写端进度").bytes;
        *self.budget.bytes.lock().expect("共享输出额度") -= bytes;
        self.budget.updates.send_replace(());
    }
}

#[derive(Clone, Copy)]
pub(super) enum Drain {
    Background,
    Retry,
}

#[derive(Debug, Clone)]
pub(super) struct Sink {
    writer: Weak<HistoryWriter>,
    thread_id: String,
}

impl Sink {
    pub fn new(writer: &Arc<HistoryWriter>) -> Self {
        Self {
            writer: Arc::downgrade(writer),
            thread_id: writer.paths.id.to_string(),
        }
    }

    fn writer(&self, thread: &str) -> std::result::Result<Arc<HistoryWriter>, ColdStoreError> {
        if thread != self.thread_id {
            return Err(cold_error(SessionStoreError::Invalid(
                "History 租约对应了不同 Agent".into(),
            )));
        }
        self.writer
            .upgrade()
            .ok_or_else(|| cold_error(SessionStoreError::Inactive))
    }
}

impl HistorySink for Sink {
    fn fold_usage(&self, summary: &mut UsageSummary, effect: &ThreadEffectBatch) {
        usage::fold(summary, effect);
    }

    fn reserve_observed_item(
        &self,
        thread: &str,
        attempt: &str,
        item: &str,
    ) -> std::result::Result<(), ColdStoreError> {
        self.writer(thread)?;
        if attempt.is_empty() || item.is_empty() {
            return Err(cold_error(SessionStoreError::Invalid(
                "缺少 SDK 观测身份".into(),
            )));
        }
        // Mai 的持久边界不为短期预览另分配身份。SDK 原身份随提交事实归档。
        Ok(())
    }

    fn reserve_operation_output(
        &self,
        thread: &str,
        operation: &str,
        max: u64,
    ) -> std::result::Result<u64, ColdStoreError> {
        let writer = self.writer(thread)?;
        let mut progress = writer.progress();
        if let Some(existing) = progress.outputs.get(operation) {
            return Ok(existing.limit);
        }
        // 与 SDK 契约一致：这里只登记该操作允许的最大输出，尚未产生的字节不占用额度。
        // 实际字节由 charge_operation_output 在接纳前按增量扣减线程与进程预算，
        // 因此多次大分页读取的“上限”不会提前耗尽额度，内存边界仍由 budget 与队列硬卡。
        let limit = max.min(MAX_OPERATION_OUTPUT_BYTES);
        let store = *writer.budget.bytes.lock().expect("共享输出额度");
        if limit == 0 || progress.bytes >= THREAD_BUDGET || store >= STORE_BUDGET {
            return Err(cold_error(StorageAdmissionBackpressure(
                "可靠输出额度已满".into(),
            )));
        }
        progress.outputs.insert(
            operation.to_owned(),
            Reservation {
                limit,
                ..Reservation::default()
            },
        );
        Ok(limit)
    }

    fn charge_operation_output(
        &self,
        thread: &str,
        operation: &str,
        bytes: u64,
    ) -> std::result::Result<(), ColdStoreError> {
        let writer = self.writer(thread)?;
        let mut progress = writer.progress();
        let (limit, charged) = progress
            .outputs
            .get(operation)
            .map(|output| (output.limit, output.charged))
            .ok_or_else(|| cold_error(SessionStoreError::Inactive))?;
        if bytes > limit {
            return Err(cold_error(StorageAdmissionBackpressure(format!(
                "原操作 {operation} 的输出超过保留额度"
            ))));
        }
        let added = bytes.saturating_sub(charged);
        if added == 0 {
            if let Some(output) = progress.outputs.get_mut(operation) {
                output.accepted = output.accepted.max(bytes);
            }
            return Ok(());
        }
        let mut store = writer.budget.bytes.lock().expect("共享输出额度");
        if progress.bytes.saturating_add(added) > THREAD_BUDGET
            || store.saturating_add(added) > STORE_BUDGET
        {
            return Err(cold_error(StorageAdmissionBackpressure(
                "History 写端内存额度已满".into(),
            )));
        }
        progress.bytes += added;
        *store += added;
        if let Some(output) = progress.outputs.get_mut(operation) {
            output.charged = bytes;
            output.accepted = output.accepted.max(bytes);
        }
        Ok(())
    }

    fn release_operation_output(&self, thread: &str, operation: &str) {
        if let Ok(writer) = self.writer(thread) {
            let mut progress = writer.progress();
            if let Some(released) = progress.outputs.remove(operation) {
                // 只归还仍在占用中的部分：已转入 effect 的字节由写端入队与排空各自结算。
                let bytes = released.charged.saturating_sub(released.transferred);
                progress.bytes -= bytes;
                *writer.budget.bytes.lock().expect("共享输出额度") -= bytes;
                writer.budget.updates.send_replace(());
            }
        }
    }

    fn pressure(&self, thread: &str) -> StoragePressure {
        match self.writer(thread) {
            Ok(writer) => writer.status(&writer.progress()),
            Err(error) => StoragePressure {
                fault: Some(StorageFaultKind::WriterUnavailable),
                error: Some(Arc::new(error)),
                ..StoragePressure::default()
            },
        }
    }

    fn idle_status(&self, thread: &str) -> StorageIdleStatus {
        match self.writer(thread) {
            Ok(writer) => {
                let progress = writer.progress();
                StorageIdleStatus {
                    pressure: writer.status(&progress),
                    reclaimable_thread_bytes: (progress.queue.is_empty()
                        && progress.outputs.is_empty()
                        && progress.fault.is_none())
                    .then_some(0),
                }
            }
            Err(_) => StorageIdleStatus {
                pressure: self.pressure(thread),
                reclaimable_thread_bytes: None,
            },
        }
    }

    fn subscribe_pressure(&self, thread: &str) -> Option<watch::Receiver<()>> {
        self.writer(thread)
            .ok()
            .map(|writer| writer.budget.updates.subscribe())
    }

    fn admit(
        &self,
        thread: &str,
        export: Arc<HistoryExport>,
    ) -> std::result::Result<(), ColdStoreError> {
        let writer = self.writer(thread)?;
        let mut progress = writer.progress();
        let last = progress
            .queue
            .back()
            .map_or(progress.durable, |entry| entry.export.effect.sequence);
        if export.effect.thread_id != thread || last.checked_add(1) != Some(export.effect.sequence)
        {
            return Err(cold_error(SessionStoreError::Invalid(
                "History 写端收到不连续的 SDK 提交".into(),
            )));
        }
        if progress.queue.len() >= QUEUE_LIMIT {
            return Err(cold_error(StorageAdmissionBackpressure(
                "History 写端队列已满".into(),
            )));
        }
        // SDK 缓存编码测量，重试时不会再次序列化整批内容。队列还须计入快照持有的索引。
        let bytes = export
            .retained_bytes()
            .ok_or_else(|| cold_error(SessionStoreError::Invalid("无法测量历史提交大小".into())))?;
        let claim = export
            .output_claim
            .as_ref()
            .and_then(|id| progress.outputs.get(id));
        let transfer = claim.as_ref().map_or(0, |reservation| {
            bytes.min(reservation.accepted - reservation.transferred)
        });
        let added = bytes - transfer;
        let mut store = writer.budget.bytes.lock().expect("共享输出额度");
        // 已完成且暂时无队列可排空的事实必须能交付。随后的操作受额度限制。
        if !progress.queue.is_empty()
            && (progress.bytes.saturating_add(added) > THREAD_BUDGET
                || store.saturating_add(added) > STORE_BUDGET)
        {
            return Err(cold_error(StorageAdmissionBackpressure(
                "History 写端内存额度已满".into(),
            )));
        }
        if let Some(claim) = export
            .output_claim
            .as_ref()
            .and_then(|id| progress.outputs.get_mut(id))
        {
            claim.transferred += transfer;
        }
        progress.bytes += added;
        *store += added;
        progress.queue.push_back(Pending { export, bytes });
        writer.changed.notify_one();
        Ok(())
    }

    async fn read_saved_tool_task(
        &self,
        thread: &str,
        id: &str,
    ) -> std::result::Result<Option<DurableToolTask>, ColdStoreError> {
        let writer = self.writer(thread)?;
        let reading = Arc::clone(&writer.reads).read_owned().await;
        if writer.stopped.is_cancelled() {
            return Err(cold_error(SessionStoreError::Inactive));
        }
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _reading = reading;
            let _file = writer.paths.reader()?;
            archive::tool_task(&writer.paths, &id)
        })
        .await
        .map_err(cold_error)?
        .map_err(cold_error)
    }
}

pub(super) fn cold_error(error: impl std::error::Error + Send + Sync + 'static) -> ColdStoreError {
    ColdStoreError {
        source: Box::new(error),
    }
}
