//! 每个运行代只有一个归档写端。SDK 发送原始提交，写端在 SQLite 提交后回传水位。
//! 失败时保留队首，显式刷新重试同一条记录，不让后续记录越过它。

use std::sync::Arc;

use any_agent::thread::{
    HistoryExport,
    cold::{
        ColdStoreError, DurableToolTask, ProcessCaptureRepair, ProcessCaptureStream,
        StorageFaultKind,
    },
    current::RuntimeEpoch,
    history_sink::{HistoryColdReader, StorageFaultReport, StorageSignal, ThreadPersistenceLink},
    inbox::InboxRecord,
};
use futures::future::BoxFuture;
use tokio::{
    sync::{RwLock, mpsc, oneshot, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use crate::{Result, SessionStoreError, archive, directory::PublishedWatermark, layout::Paths};

#[derive(Debug)]
pub(super) struct HistoryWriter {
    pub link: ThreadPersistenceLink,
    published: Arc<PublishedWatermark>,
    flush: mpsc::UnboundedSender<Flush>,
    reader: Arc<Reader>,
    worker: Option<JoinHandle<Result<()>>>,
}

#[derive(Debug)]
enum Target {
    Published(u64),
    Admitted,
}

#[derive(Debug)]
struct Flush {
    target: Target,
    done: oneshot::Sender<Result<()>>,
}

struct ArchiveWorker {
    paths: Paths,
    base: u64,
    epoch: RuntimeEpoch,
    db: Option<rusqlite::Connection>,
    commits: mpsc::UnboundedReceiver<Arc<HistoryExport>>,
    signal: watch::Sender<StorageSignal>,
    published: Arc<PublishedWatermark>,
    failed: Option<Arc<HistoryExport>>,
}

impl HistoryWriter {
    pub fn start(
        paths: Paths,
        base: u64,
        epoch: RuntimeEpoch,
        published: Arc<PublishedWatermark>,
    ) -> Self {
        let (link, commits, signal) = ThreadPersistenceLink::channel();
        let (flush, requests) = mpsc::unbounded_channel();
        let reader = Arc::new(Reader {
            paths: paths.clone(),
            stopped: CancellationToken::new(),
            reads: Arc::default(),
            fence: flush.clone(),
        });
        signal.send_modify(|s| s.idle_reclaimable = true);
        let worker = ArchiveWorker {
            paths,
            base,
            epoch,
            db: None,
            commits,
            signal,
            published: Arc::clone(&published),
            failed: None,
        };
        Self {
            link: link.with_cold_reader(Arc::clone(&reader)),
            published,
            flush,
            worker: Some(tokio::spawn(worker.run(requests, reader.stopped.clone()))),
            reader,
        }
    }

    pub fn subscribe_published(&self) -> watch::Receiver<u64> {
        self.published.subscribe()
    }

    /// SDK 先发送再发布快照。固定目标水位，避免忙碌会话让一次刷新永远追赶新提交。
    pub async fn flush(&self, through: u64) -> Result<()> {
        let (done, receipt) = oneshot::channel();
        self.flush
            .send(Flush {
                target: Target::Published(through),
                done,
            })
            .map_err(|_| SessionStoreError::Inactive)?;
        receipt.await.map_err(|_| SessionStoreError::Inactive)?
    }

    pub async fn close(&mut self) -> Result<()> {
        self.reader.stopped.cancel();
        if let Some(worker) = self.worker.take() {
            worker.await??;
        }
        let _reads = self.reader.reads.write().await;
        Ok(())
    }
}

impl ArchiveWorker {
    async fn run(
        mut self,
        mut requests: mpsc::UnboundedReceiver<Flush>,
        stop: CancellationToken,
    ) -> Result<()> {
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                request = requests.recv() => {
                    let Some(request) = request else { break };
                    let result = match request.target {
                        Target::Published(through) => self.flush(through).await,
                        // 冷读不代替用户重试故障。只等待收到本次请求时已入队的原始提交。
                        Target::Admitted => self.drain_admitted().await,
                    };
                    let _ = request.done.send(result);
                }
                Some(export) = self.commits.recv(), if self.failed.is_none() => {
                    if let Err(error) = self.commit(export).await {
                        tracing::error!(agent_id = %self.paths.id, %error, "归档写入失败，保留原始提交等待重试");
                    }
                }
            }
        }
        if let Some(db) = self.db.take() {
            // 连接关闭可能触发 WAL 检查点，交还文件租约前必须等待它结束。
            tokio::task::spawn_blocking(move || drop(db)).await?;
        }
        Ok(())
    }

    async fn drain_admitted(&mut self) -> Result<()> {
        if let Some(fault) = &self.signal.borrow().fault {
            return Err(SessionStoreError::Write(Arc::clone(&fault.error)));
        }
        for _ in 0..self.commits.len() {
            let export = self
                .commits
                .try_recv()
                .map_err(|_| SessionStoreError::Inactive)?;
            self.commit(export).await?;
        }
        Ok(())
    }

    async fn flush(&mut self, through: u64) -> Result<()> {
        if let Some(export) = self.failed.take() {
            self.commit(export).await?;
        }
        while self.signal.borrow().durable_sequence < through {
            let export = self.commits.try_recv().map_err(|error| {
                SessionStoreError::Invalid(format!("历史通道未覆盖已发布的提交 {through}：{error}"))
            })?;
            self.commit(export).await?;
        }
        Ok(())
    }

    async fn commit(&mut self, export: Arc<HistoryExport>) -> Result<()> {
        let mut db = self.db.take();
        let paths = self.paths.clone();
        let epoch = self.epoch;
        let base = self.base;
        let pending = Arc::clone(&export);
        let result = tokio::task::spawn_blocking(move || {
            archive::append(&mut db, &paths, epoch, base, &pending)?;
            Ok(db)
        })
        .await
        .map_err(SessionStoreError::from)
        .and_then(std::convert::identity);
        match result {
            Ok(db) => {
                self.db = db;
                let sequence = export.effect.sequence;
                export.effect.acknowledge_durable_process_outputs();
                self.published.advance(base + sequence);
                self.signal.send_modify(|s| {
                    s.durable_sequence = sequence;
                    s.idle_reclaimable = self.commits.is_empty();
                    if let Some(fault) = s.fault.take() {
                        s.recovered_generation = Some(fault.generation);
                    }
                });
                Ok(())
            }
            Err(error) => {
                self.failed = Some(export);
                let error = Arc::new(cold_error(error));
                self.signal.send_modify(|s| {
                    s.idle_reclaimable = false;
                    let generation = s.fault.as_ref().map_or_else(
                        || s.recovered_generation.unwrap_or_default().saturating_add(1),
                        |fault| fault.generation,
                    );
                    s.fault = Some(StorageFaultReport {
                        kind: StorageFaultKind::WriteFailed,
                        generation,
                        error: Arc::clone(&error),
                    });
                });
                Err(SessionStoreError::Write(error))
            }
        }
    }
}

#[derive(Debug)]
struct Reader {
    paths: Paths,
    stopped: CancellationToken,
    reads: Arc<RwLock<()>>,
    fence: mpsc::UnboundedSender<Flush>,
}

impl Reader {
    fn read<'a, T: Send + 'static>(
        &'a self,
        thread: &'a str,
        lookup: impl FnOnce(&Paths) -> Result<Option<T>> + Send + 'static,
    ) -> BoxFuture<'a, std::result::Result<Option<T>, ColdStoreError>> {
        Box::pin(async move {
            let reading = Arc::clone(&self.reads).read_owned().await;
            if self.stopped.is_cancelled() || thread != self.paths.id.to_string() {
                return Err(cold_error(SessionStoreError::Inactive));
            }
            let (done, receipt) = oneshot::channel();
            self.fence
                .send(Flush {
                    target: Target::Admitted,
                    done,
                })
                .map_err(|_| cold_error(SessionStoreError::Inactive))?;
            receipt.await.map_err(cold_error)?.map_err(cold_error)?;
            let paths = self.paths.clone();
            tokio::task::spawn_blocking(move || {
                let _reading = reading;
                let _file = paths.reader()?;
                lookup(&paths)
            })
            .await
            .map_err(cold_error)?
            .map_err(cold_error)
        })
    }
}

impl HistoryColdReader for Reader {
    fn read_saved_tool_task<'a>(
        &'a self,
        thread: &'a str,
        id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<DurableToolTask>, ColdStoreError>> {
        let id = id.to_owned();
        self.read(thread, move |paths| archive::tool_task(paths, &id))
    }
    fn read_saved_inbox_message<'a>(
        &'a self,
        thread: &'a str,
        epoch: RuntimeEpoch,
        sequence: u64,
    ) -> BoxFuture<'a, std::result::Result<Option<InboxRecord>, ColdStoreError>> {
        self.read(thread, move |paths| {
            archive::originals::inbox(paths, epoch, sequence)
        })
    }
    fn read_saved_process_capture<'a>(
        &'a self,
        thread: &'a str,
        call: &'a str,
        stream: ProcessCaptureStream,
    ) -> BoxFuture<'a, std::result::Result<Option<ProcessCaptureRepair>, ColdStoreError>> {
        let call = call.to_owned();
        self.read(thread, move |paths| {
            archive::originals::capture(paths, &call, stream)
        })
    }
}

fn cold_error(error: impl std::error::Error + Send + Sync + 'static) -> ColdStoreError {
    ColdStoreError {
        source: Box::new(error),
    }
}
