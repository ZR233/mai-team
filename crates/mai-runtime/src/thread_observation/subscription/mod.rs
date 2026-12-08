//! 被动会话订阅：只观察真实来源，不创建或延长执行 owner。
//!
//! 打开订阅时先登记 registry 发布变化与 archive durable 水位，再建立来源基线；两个通知源
//! 只唤醒重查，不是独立真相源。live 使用完整发布代的 `observe()` 原子视图与每订阅独立的
//! 提交/快照 feed；cold 使用 archive 切面、Current 暂停投影或无事实实体。来源或 epoch 变化
//! 时发完整 Snapshot 重建基线并退役旧代 feed；durable 游标只前进，不能用尚未落盘的 SDK
//! revision 冒充。
//!
//! 来源选择与跟随在 [`source`]，帧投影与序号在 [`frames`]。

mod frames;
mod source;

use std::{collections::VecDeque, fmt};

use std::sync::Arc;

use source::Reselect;

use any_agent::thread::{
    AgentCommittedEvent, CommittedEvents, EventReadError, ThreadSnapshot as CoreThreadSnapshot,
    ThreadSubscription as CoreThreadSubscription,
};
use mai_protocol::{AgentId, ThreadSubscriptionUpdate};
use mai_sessions::DurableSubscription;
use tokio::sync::watch;

use crate::runtime_thread_events::{ensure_readable_product_thread, parse_thread_agent_id};
use crate::state::AgentRecord;
use crate::thread_projection::ThreadUpdateValidator;
use crate::{AgentRuntime, Result, RuntimeError};

/// 一次订阅当前跟随的真实来源。
enum Source {
    Live(LiveSource),
    Cold,
}

/// 一代完整发布 owner 的每订阅独立 feed。
struct LiveSource {
    epoch: String,
    history_base: u64,
    /// 与基线同切点的有序提交 feed；游标只属于本订阅。
    events: CommittedEvents,
    /// 同一代的合并实时快照流；只用于非提交视图变化与关闭检测。
    subscription: CoreThreadSubscription,
    /// 已投影的 SDK 提交绝对游标。
    cursor: u64,
}

/// 一次订阅等待到的事件。
enum Wake {
    Cancelled,
    Durable(bool),
    Publication(std::result::Result<bool, watch::error::RecvError>),
    Committed(std::result::Result<Option<AgentCommittedEvent>, EventReadError>),
    View(Option<Arc<CoreThreadSnapshot>>),
}

/// 产品权限校验后的被动 Thread 订阅。
///
/// 首帧与来源/epoch 切换帧都是完整 [`mai_protocol::ThreadSnapshot`]；其后通知只投影同一来源
/// 内相邻两帧的差异。服务端不持有 `AgentHost`、resident 或 Session 写租约，也不长期占用
/// 读锁：live 只带中立 feed，cold 每次按需短读 archive。
pub struct MaiThreadEventSubscription {
    runtime: Arc<AgentRuntime>,
    agent_id: AgentId,
    agent: Arc<AgentRecord>,
    thread_id: String,
    lifecycle: tokio_util::sync::CancellationToken,
    validator: ThreadUpdateValidator,
    publication: watch::Receiver<Option<AgentId>>,
    durable: DurableSubscription,
    durable_open: bool,
    publication_open: bool,
    source: Option<Source>,
    /// `after` 回放后需要顺序补齐的 archive 上界。
    backfill: Option<u64>,
    pending: VecDeque<ThreadSubscriptionUpdate>,
    previous: Option<mai_protocol::ThreadSnapshot>,
    /// 已收到但尚未追平提交的合并视图；追平后用它补齐非提交变化。
    latest_view: Option<Arc<CoreThreadSnapshot>>,
    /// 本次连接的通知帧水位。
    revision: u64,
    /// 已投递到客户端的 durable 游标；只前进。
    delivered: u64,
    /// 已通过 HistoryAdvanced 宣布过的 durable 游标。
    announced: u64,
    /// 当前来源的 epoch；通知封套使用。
    epoch: Option<String>,
    /// 已经结束 feed 的 live 代；同一代不再重附，等待真实发布通知换代。
    ended_generation: Option<String>,
    /// 本次连接已投递过的逻辑终态；有界，只抑制同一终态的重复帧。
    terminal_marks: VecDeque<String>,
}

impl fmt::Debug for MaiThreadEventSubscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MaiThreadEventSubscription")
            .field("thread_id", &self.thread_id)
            .field("pending_updates", &self.pending.len())
            .field("delivered", &self.delivered)
            .field("live", &matches!(&self.source, Some(Source::Live(_))))
            .finish_non_exhaustive()
    }
}

impl AgentRuntime {
    /// 校验产品 Thread 所有权后建立被动订阅。
    pub async fn subscribe_thread(
        self: &Arc<Self>,
        thread_id: String,
    ) -> Result<MaiThreadEventSubscription> {
        self.open_thread_subscription(thread_id, None).await
    }

    /// 使用客户端已知的持久历史游标发送旧切点的首帧，并按顺序衔接后续提交。
    ///
    /// `after` 是 durable 游标，不会被悄悄改到最新水位；首帧之后先重放历史提交，再按真实
    /// 来源接入 live feed 或继续跟随 archive。
    pub async fn subscribe_thread_after(
        self: &Arc<Self>,
        thread_id: String,
        after: u64,
    ) -> Result<MaiThreadEventSubscription> {
        self.open_thread_subscription(thread_id, Some(after)).await
    }

    async fn open_thread_subscription(
        self: &Arc<Self>,
        thread_id: String,
        after: Option<u64>,
    ) -> Result<MaiThreadEventSubscription> {
        let agent_id = parse_thread_agent_id(&thread_id)?;
        let agent = self.agent(agent_id).await?;
        if !agent.is_registered() {
            return Err(RuntimeError::ThreadNotFound(thread_id));
        }
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        let lifecycle = self
            .state
            .thread_subscriptions
            .guard(agent_id)
            .await
            .ok_or_else(|| RuntimeError::ThreadNotFound(thread_id.clone()))?;
        // 1. 先登记两个通知源：durable 水位与 registry 发布变化。
        let durable = {
            let reader = self.session_history.read(agent_id).await?;
            let subscription = reader.subscribe_durable().await?;
            reader.release();
            subscription
        };
        let publication = self.agent_registry.subscribe_publication();
        let mut subscription = MaiThreadEventSubscription {
            runtime: Arc::clone(self),
            agent_id,
            agent,
            thread_id,
            lifecycle,
            validator: ThreadUpdateValidator::default(),
            publication,
            durable,
            durable_open: true,
            publication_open: true,
            source: None,
            backfill: None,
            pending: VecDeque::new(),
            previous: None,
            latest_view: None,
            revision: 0,
            delivered: 0,
            announced: 0,
            epoch: None,
            ended_generation: None,
            terminal_marks: VecDeque::new(),
        };
        match after {
            Some(after) => subscription.start_after(after).await?,
            None => subscription.start_fresh().await?,
        }
        Ok(subscription)
    }
}

impl MaiThreadEventSubscription {
    /// 接收同一 Thread 的完整基线快照、typed 通知或持久水位推进。
    pub async fn recv(&mut self) -> Option<ThreadSubscriptionUpdate> {
        loop {
            if let Some(update) = self.pending.pop_front() {
                return Some(update);
            }
            if self.lifecycle.is_cancelled() {
                return None;
            }
            // 历史回填按页推进：先发旧切点，再按顺序补提交，不先发最新快照。
            if let Some(target) = self.backfill {
                match self.backfill_page(target).await {
                    Ok(complete) => {
                        if complete {
                            self.backfill = None;
                        }
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(thread_id = %self.thread_id, %error, "会话历史回填失败");
                        return None;
                    }
                }
            }
            if self.source.is_none() {
                if let Err(error) = self.resume_source().await {
                    tracing::warn!(thread_id = %self.thread_id, %error, "会话订阅无法建立来源");
                    return None;
                }
                continue;
            }
            let wake = self.wait_wake().await;
            let result = match wake {
                Wake::Cancelled => return None,
                Wake::Durable(advanced) => {
                    if advanced {
                        self.on_durable().await
                    } else {
                        self.durable_open = false;
                        Ok(())
                    }
                }
                Wake::Publication(result) => match result {
                    Ok(true) => self.reselect(Reselect::Publication).await,
                    Ok(false) => Ok(()),
                    Err(_) => {
                        self.publication_open = false;
                        Ok(())
                    }
                },
                Wake::Committed(result) => match result {
                    Ok(Some(event)) => self.on_live_commit(event).await,
                    // owner 的提交 feed 已结束：这一代不再重附，转入持久来源等待真实通知。
                    Ok(None) => self.reselect(Reselect::Ended).await,
                    // 显式 gap/future：同一代重建原子基线，由真实持久历史补齐。
                    Err(_) => self.reselect(Reselect::Lag).await,
                },
                Wake::View(Some(view)) => self.on_live_view(view).await,
                Wake::View(None) => self.reselect(Reselect::Ended).await,
            };
            if let Err(error) = result {
                tracing::warn!(thread_id = %self.thread_id, %error, "会话订阅无法继续");
                return None;
            }
        }
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    /// 同时已交付客户端、且已经真实写入 archive 的水位；可用于断线重连。
    pub fn delivered_durable_cursor(&self) -> Option<u64> {
        (self.delivered > 0).then_some(self.delivered)
    }

    /// 等待取消、durable 水位、发布代变化或当前代的 feed。
    async fn wait_wake(&mut self) -> Wake {
        let live = match self.source.as_mut() {
            Some(Source::Live(live)) => Some(live),
            Some(Source::Cold) | None => None,
        };
        match live {
            Some(live) => tokio::select! {
                biased;
                () = self.lifecycle.cancelled() => Wake::Cancelled,
                advanced = durable_wait(&mut self.durable, self.durable_open) => {
                    Wake::Durable(advanced)
                }
                result = publication_wait(
                    &mut self.publication,
                    self.agent_id,
                    self.publication_open,
                ) => Wake::Publication(result),
                event = live.events.next() => Wake::Committed(event),
                view = live.subscription.next_shared() => Wake::View(view),
            },
            None => tokio::select! {
                biased;
                () = self.lifecycle.cancelled() => Wake::Cancelled,
                advanced = durable_wait(&mut self.durable, self.durable_open) => {
                    Wake::Durable(advanced)
                }
                result = publication_wait(
                    &mut self.publication,
                    self.agent_id,
                    self.publication_open,
                ) => Wake::Publication(result),
            },
        }
    }
}

/// 等待 durable 水位前进；通道关闭后挂起，避免忙循环。
async fn durable_wait(durable: &mut DurableSubscription, open: bool) -> bool {
    if !open {
        return std::future::pending::<bool>().await;
    }
    durable.changed().await
}

/// 等待发布代变化，并报告它是否属于该 Agent；通道关闭后挂起。
async fn publication_wait(
    publication: &mut watch::Receiver<Option<AgentId>>,
    agent_id: AgentId,
    open: bool,
) -> std::result::Result<bool, watch::error::RecvError> {
    if !open {
        return std::future::pending::<std::result::Result<bool, watch::error::RecvError>>().await;
    }
    publication.changed().await?;
    Ok(publication
        .borrow_and_update()
        .as_ref()
        .is_some_and(|changed| *changed == agent_id))
}
