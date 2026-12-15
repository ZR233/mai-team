//! 独占写端。只在 SDK owner 停止并确认两个持久边界后释放锁。

use std::{
    fs::File,
    sync::{Arc, Mutex as SyncMutex},
};

use any_agent::{
    AgentHost, AgentState, ThreadError,
    thread::{
        ThreadLifecycle, current::ProcessObservationPersistence, history_sink::HistorySinkHandle,
    },
};
use tokio::{runtime::Handle, sync::Mutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::{
    Result, SessionStoreError, archive,
    current::CurrentWriter,
    directory::{PublishedWatermark, Slot},
    layout::Paths,
    sink::{Budget, Drain, HistoryWriter, Sink, cold_error},
};

pub use crate::current::CurrentReceipt;

/// 从 Agent 装配到关闭独占写端。丢弃租约会移交关闭责任，失败仍可从目录重试。
#[derive(Debug)]
pub struct SessionLease {
    slot: Arc<Slot>,
    writer: Arc<Writer>,
    runtime: Handle,
}

impl SessionLease {
    pub(super) fn new(slot: Arc<Slot>, writer: Arc<Writer>) -> Self {
        Self {
            slot,
            writer,
            runtime: Handle::current(),
        }
    }

    /// 读取由 SDK 校验身份及 schema 的逻辑状态。调用方可用它创建暂停的 owner。
    pub async fn load_state(&self) -> Result<Option<AgentState>> {
        let slot = Arc::clone(&self.slot);
        let writer = Arc::clone(&self.writer);
        tokio::spawn(async move {
            let active = slot.writer.lock().await;
            if !active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &writer))
            {
                return Err(SessionStoreError::Inactive);
            }
            let paths = writer.paths.clone();
            tokio::task::spawn_blocking(move || {
                let state = CurrentWriter::load(&paths)?;
                if state.is_none() && writer.base > 0 {
                    return Err(SessionStoreError::Invalid(
                        "已有持久历史的 Agent 缺少 Current".into(),
                    ));
                }
                Ok(state)
            })
            .await?
        })
        .await?
    }

    /// 将同代 SDK 序号加到该值，得到与持久页相同的历史游标。
    pub fn history_base(&self) -> u64 {
        self.writer.base
    }

    /// 观察真实 SQLite 归档提交的宿主游标；与 SDK 快照和 Current 保存相互独立。
    pub async fn subscribe_history_published(&self) -> Result<tokio::sync::watch::Receiver<u64>> {
        let binding = self.writer.binding.lock().await;
        Ok(binding
            .as_ref()
            .ok_or(SessionStoreError::Inactive)?
            .history
            .subscribe_published())
    }

    /// SDK 构建后、运行准入前安装两个写端，返回前保存初始 Current。
    /// 同一 owner 的失败安装可重试。
    pub async fn attach(&self, host: &AgentHost) -> Result<()> {
        let writer = Arc::clone(&self.writer);
        let host = host.clone();
        tokio::spawn(async move { writer.attach(host).await }).await?
    }

    /// 请求独立的 Current 保存回执。SDK 工具计划的 save gate 调用同一写端。
    pub async fn save_current(&self) -> Result<CurrentReceipt> {
        let binding = self.writer.binding.lock().await;
        let binding = binding.as_ref().ok_or(SessionStoreError::Inactive)?;
        binding
            .current
            .save(binding.host.as_ref().clone(), None)
            .await
    }

    /// 重试原 History 队列，并等待已受理的记录提交。
    pub async fn flush_history(&self) -> Result<()> {
        let writer = Arc::clone(&self.writer);
        tokio::spawn(async move {
            let binding = writer.binding.lock().await;
            let binding = binding.as_ref().ok_or(SessionStoreError::Inactive)?;
            let through = binding.host.snapshot().commit_sequence;
            binding.history.drain(Drain::Retry).await?;
            while !binding.owner_closed && binding.history.durable_sequence() < through {
                let before = binding.history.durable_sequence();
                binding.host.retry_history_admission().await?;
                binding.history.drain(Drain::Retry).await?;
                if binding.history.durable_sequence() == before {
                    return Err(SessionStoreError::Invalid(format!(
                        "SDK 历史只确认到 {before}，尚未覆盖已发布水位 {through}"
                    )));
                }
            }
            Ok(())
        })
        .await?
    }

    /// 停止执行和工具，保存最后的逻辑状态并排空已受理的 History。
    pub async fn close(&self) -> Result<()> {
        let slot = Arc::clone(&self.slot);
        let writer = Arc::clone(&self.writer);
        tokio::spawn(async move { slot.close(Some(&writer)).await }).await?
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        let slot = Arc::clone(&self.slot);
        let writer = Arc::clone(&self.writer);
        self.runtime.spawn(async move {
            if let Err(error) = slot.close(Some(&writer)).await {
                tracing::error!(agent_id = %writer.paths.id, %error, "会话关闭失败，目录保留写入所有权");
            }
        });
    }
}

#[derive(Debug)]
pub(super) struct Writer {
    paths: Paths,
    base: u64,
    published: Arc<PublishedWatermark>,
    lock: SyncMutex<Option<File>>,
    budget: Arc<Budget>,
    binding: Mutex<Option<Binding>>,
}

#[derive(Debug)]
struct Binding {
    host: Arc<AgentHost>,
    current: Arc<CurrentWriter>,
    history: Arc<HistoryWriter>,
    observation_installed: bool,
    history_installed: bool,
    current_follow: Option<(CancellationToken, JoinHandle<()>)>,
    history_follow: Option<JoinHandle<()>>,
    closing: bool,
    owner_closed: bool,
}

impl Writer {
    pub async fn open(
        paths: Paths,
        budget: Arc<Budget>,
        published: Arc<PublishedWatermark>,
    ) -> Result<Self> {
        tokio::task::spawn_blocking(move || {
            let lock = paths.writer()?;
            let base = archive::initialize(&paths)?;
            published.advance(base);
            Ok(Self {
                paths,
                base,
                lock: SyncMutex::new(Some(lock)),
                budget,
                published,
                binding: Mutex::default(),
            })
        })
        .await?
    }

    async fn attach(&self, host: AgentHost) -> Result<()> {
        let mut binding = self.binding.lock().await;
        if self.lock.lock().expect("会话写锁").is_none() {
            return Err(SessionStoreError::Inactive);
        }
        let binding = match binding.as_mut() {
            Some(binding) if binding.closing => return Err(SessionStoreError::Inactive),
            Some(binding) if binding.host.same_instance(&host) => binding,
            Some(_) => return Err(SessionStoreError::Busy(self.paths.id)),
            None => {
                let state = host.export_state().await?;
                if state.id() != self.paths.id.to_string() {
                    return Err(SessionStoreError::Invalid(
                        "写端只能安装到对应的 Agent".into(),
                    ));
                }
                let history = HistoryWriter::new(
                    self.paths.clone(),
                    self.base,
                    host.runtime_epoch(),
                    Arc::clone(&self.budget),
                    Arc::clone(&self.published),
                );
                *binding = Some(Binding {
                    host: Arc::new(host.clone()),
                    current: Arc::new(CurrentWriter {
                        paths: self.paths.clone(),
                        receipt: Mutex::default(),
                        stopped: CancellationToken::new(),
                        stop_retries: CancellationToken::new(),
                    }),
                    history_follow: Some(history.follow()),
                    history,
                    observation_installed: false,
                    history_installed: false,
                    current_follow: None,
                    closing: false,
                    owner_closed: false,
                });
                binding.as_mut().expect("已注册写端")
            }
        };
        if !binding.observation_installed {
            // 弱引用避免 SDK owner 经回调保活自身。宿主关闭任务负责写端生命周期。
            let current = Arc::downgrade(&binding.current);
            let source_ref = Arc::downgrade(&binding.host);
            host.attach_process_observation_persistence(ProcessObservationPersistence::new(
                move |save| {
                    let current = current.upgrade();
                    let source = source_ref.upgrade();
                    async move {
                        let current = current
                            .ok_or_else(|| Arc::new(cold_error(SessionStoreError::Inactive)))?;
                        let host = source
                            .ok_or_else(|| Arc::new(cold_error(SessionStoreError::Inactive)))?;
                        current.save_observation(host.as_ref().clone(), save).await
                    }
                },
            ))
            .await?;
            binding.observation_installed = true;
        }
        if binding.current_follow.is_none() {
            binding.current.save(host.clone(), None).await?;
        }
        if !binding.history_installed {
            host.attach_history(HistorySinkHandle::new(Sink::new(&binding.history)))
                .await?;
            binding.history_installed = true;
        }
        if binding.current_follow.is_none() {
            let stop = CancellationToken::new();
            binding.current_follow = Some((stop.clone(), binding.current.follow(host, stop)));
        }
        Ok(())
    }

    pub async fn close(&self) -> Result<()> {
        let mut binding = self.binding.lock().await;
        if let Some(state) = binding.as_mut() {
            state.closing = true;
            state.current.stop_retries.cancel();
            if !state.owner_closed {
                match state.host.close().await {
                    Ok(()) => {}
                    Err(ThreadError::Closed)
                        if state.host.snapshot().lifecycle == ThreadLifecycle::Closed => {}
                    Err(ThreadError::Storage(_)) => {
                        state.history.drain(Drain::Retry).await?;
                        state.host.close().await?;
                    }
                    Err(error) => return Err(error.into()),
                }
                state.owner_closed = true;
                if let Some((stop, running)) = state.current_follow.take() {
                    stop.cancel();
                    running.await?;
                }
            }
            let (current, history) = tokio::join!(
                state.current.save(state.host.as_ref().clone(), None),
                state.history.drain(Drain::Retry)
            );
            current?;
            history?;
            state.current.stopped.cancel();
            // 等到受理的 Current 写入退出后才交还写端。
            let _saved = state.current.receipt.lock().await;
            state.history.stopped.cancel();
            if let Some(worker) = state.history_follow.take() {
                worker.await?;
            }
            let _reads = state.history.reads.write().await;
            state.history.close_archive().await?;
        }
        *binding = None;
        self.lock.lock().expect("会话写锁").take();
        Ok(())
    }
}
