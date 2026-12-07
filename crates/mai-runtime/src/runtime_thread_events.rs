//! 产品 Thread 快照、订阅帧与 Turn 历史的运行时门面。

use std::{fmt, num::NonZeroUsize, sync::Arc};

use any_agent::thread::{
    ThreadLifecycle, ThreadSnapshot as CoreThreadSnapshot,
    ThreadSubscription as CoreThreadSubscription, TurnState,
};
use mai_protocol::{
    AgentId, AgentResourceState, AgentSummary, ThreadContextDisposition, ThreadNotification,
    ThreadNotificationEnvelope, ThreadSnapshot, ThreadSubscriptionUpdate, ThreadTurnHistory,
    ThreadTurnPage, Turn,
};
use mai_sessions::{HistoryEffect, HistoryEvent, HistoryQuery, SessionLease};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::runtime_agent_api::project_thread_snapshot;
use crate::session_history::{EffectWindow, effects_before, flush_resident_history};
use crate::state::AgentRecord;
use crate::thread_projection::{
    ThreadUpdateValidator, invalid_thread_update, project_notifications,
};
use crate::thread_projection::{
    project_active_turn_items_from_effects, project_turn, project_turn_history_from_effects,
    turn_terminal_sequence,
};
use crate::{AgentRuntime, Result, RuntimeError};

/// Turn history 单页上限，与 pl-core Thread effect 查询的页大小上限一致。
const EFFECT_PAGE_LIMIT: usize = 256;

/// 产品权限校验后直接持有的 canonical Thread 订阅。
///
/// 首帧是 `project_thread_snapshot` 生成的权威 [`ThreadSnapshot`]；其后每一帧都是把新的 canonical
/// 快照与上一帧比较后得到的 typed [`ThreadNotification`]。核心订阅是 coalescing 的 watch，
/// 因此重复或回退的 commit_sequence 会被丢弃，不会伪造增量。
pub struct MaiThreadEventSubscription {
    inner: CoreThreadSubscription,
    runtime: Arc<AgentRuntime>,
    agent_id: AgentId,
    agent: Arc<AgentRecord>,
    host: any_agent::AgentHost,
    storage: Option<Arc<SessionLease>>,
    history_cursor: u64,
    archive: ArchiveProgress,
    initial: Option<ThreadSnapshot>,
    target: Option<CoreThreadSnapshot>,
    thread_id: String,
    lifecycle: CancellationToken,
    validator: ThreadUpdateValidator,
    state: SubscriptionState,
}

impl fmt::Debug for MaiThreadEventSubscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MaiThreadEventSubscription")
            .field("thread_id", &self.thread_id)
            .field("pending_updates", &self.state.pending.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct SubscriptionState {
    previous: Option<ThreadSnapshot>,
    pending: std::collections::VecDeque<(ThreadSubscriptionUpdate, u64)>,
    /// 已完整投递的历史提交。一个提交生成的通知全部发出后才推进。
    delivered: u64,
    /// 已投递通知的水位；首帧后等于权威快照的 revision。
    revision: u64,
    /// 广播生命周期标识；一次订阅内固定。
    epoch: u64,
}

/// 当前读连接最后宣布的归档水位。归档发布进度与通知投递进度各自推进。
#[derive(Default)]
struct ArchiveProgress {
    published: Option<watch::Receiver<u64>>,
    announced: u64,
}

impl ArchiveProgress {
    fn published(&self) -> Option<u64> {
        self.published.as_ref().map(|published| *published.borrow())
    }

    fn take_advance(&mut self) -> Option<u64> {
        let published = self.published()?;
        (published > self.announced).then(|| {
            self.announced = published;
            published
        })
    }

    async fn wait(&mut self) {
        if let Some(published) = &mut self.published
            && published.changed().await.is_ok()
        {
            return;
        }
        // 无存储或写端已关闭：保留最后真实水位，但不再唤醒。
        std::future::pending::<()>().await;
    }
}

impl MaiThreadEventSubscription {
    /// 接收同一 Thread 的 authoritative snapshot 或 typed notification。
    pub async fn recv(&mut self) -> Option<ThreadSubscriptionUpdate> {
        loop {
            if let Some((update, cursor)) = self.state.pending.pop_front() {
                if self
                    .state
                    .pending
                    .front()
                    .is_none_or(|(_, next)| *next != cursor)
                {
                    self.state.delivered = cursor;
                }
                return Some(update);
            }
            if self.lifecycle.is_cancelled() {
                return None;
            }
            if let Some(snapshot) = self.initial.take() {
                return self.first_frame(snapshot);
            }
            if self.state.previous.is_some()
                && let Some(durable_through) = self.archive.take_advance()
            {
                return Some(ThreadSubscriptionUpdate::HistoryAdvanced {
                    thread_id: self.thread_id.clone(),
                    durable_through,
                });
            }
            let state = match self.target.take() {
                Some(state) => state,
                None => tokio::select! {
                    _ = self.lifecycle.cancelled() => return None,
                    state = self.inner.next() => state?,
                    () = self.archive.wait(), if self.state.previous.is_some() => continue,
                },
            };
            if self.state.previous.is_none() {
                let snapshot = match self.project(&state, self.history_base()).await {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        tracing::warn!(thread_id = %self.thread_id, %error, "会话首帧投影失败");
                        return None;
                    }
                };
                self.history_cursor = snapshot.revision;
                return self.first_frame(snapshot);
            }
            match self.advance(&state).await {
                Ok(true) => self.target = Some(state),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(thread_id = %self.thread_id, %error, "会话订阅无法衔接提交");
                    return None;
                }
            }
        }
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    /// 同时已交付客户端和已写进历史存储的水位，可用于断线重连。
    pub fn delivered_durable_cursor(&self) -> Option<u64> {
        let committed = self.archive.published()?;
        let delivered = self.state.delivered.min(committed);
        (delivered > 0).then_some(delivered)
    }

    fn first_frame(&mut self, snapshot: ThreadSnapshot) -> Option<ThreadSubscriptionUpdate> {
        if let Err(error) = self.validator.validate_snapshot(&self.thread_id, &snapshot) {
            tracing::warn!(thread_id = %self.thread_id, %error, "无效的会话首帧");
            return None;
        }
        self.state.revision = snapshot.revision;
        self.state.delivered = snapshot.revision;
        self.state.previous = Some(snapshot.clone());
        Some(ThreadSubscriptionUpdate::Snapshot {
            snapshot: Box::new(snapshot),
        })
    }

    async fn project(&self, state: &CoreThreadSnapshot, base: u64) -> Result<ThreadSnapshot> {
        let summary = self.agent.summary.read().await.clone();
        let active_mcp_servers = self.agent.active_mcp_servers.read().await;
        let snapshot = project_thread_snapshot(&summary, state, &active_mcp_servers)?;
        translate_snapshot(snapshot, base)
    }

    fn history_base(&self) -> u64 {
        self.storage
            .as_ref()
            .map_or(0, |lease| lease.history_base())
    }

    /// 每次读一个有界提交页，消费者取完本页通知后再继续同一个追赶目标。
    async fn advance(&mut self, state: &CoreThreadSnapshot) -> Result<bool> {
        let base = self.history_base();
        let through = cursor(base, state.commit_sequence)?;
        if self.history_cursor < through {
            for event in self.commits_through(through).await? {
                let effect = &event.export.effect;
                let event_base = event.cursor.checked_sub(effect.sequence).ok_or_else(|| {
                    RuntimeError::InvalidInput("持久游标小于原始 SDK 序号".into())
                })?;
                let next = self.project(&event.export.state, event_base).await?;
                let terminal = effect
                    .turn
                    .as_ref()
                    .filter(|turn| turn.state != TurnState::Running)
                    .map(|record| {
                        project_turn(
                            &self.thread_id,
                            &event.export.state,
                            record,
                            None,
                            effect.committed_at.saturating_sub(
                                record.elapsed_ms.unwrap_or(0).div_ceil(1000) as i64,
                            ),
                            effect.committed_at,
                            event.cursor,
                        )
                    })
                    .transpose()
                    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
                self.apply_snapshot(next, terminal.as_ref())?;
                self.history_cursor = event.cursor;
            }
        }
        if self.history_cursor == through {
            let snapshot = self.project(state, base).await?;
            self.apply_snapshot(snapshot, None)?;
        }
        Ok(self.history_cursor < through)
    }

    async fn commits_through(&self, through: u64) -> Result<Vec<HistoryEvent>> {
        let base = self.history_base();
        let query = HistoryQuery {
            after: self.history_cursor,
            through: Some(through),
            limit: EFFECT_PAGE_LIMIT,
        };
        let mut events = self
            .runtime
            .session_history
            .read(self.agent_id)
            .await?
            .history(query)
            .await?
            .events;
        if events.is_empty() && self.history_cursor >= base {
            let local_cursor = self.history_cursor - base;
            let limit = (through - self.history_cursor).min(EFFECT_PAGE_LIMIT as u64) as usize;
            match self.host.history_export_page(
                local_cursor,
                NonZeroUsize::new(limit).expect("存在待读提交"),
            ) {
                Ok(exports) => {
                    for export in exports {
                        events.push(HistoryEvent {
                            cursor: cursor(base, export.effect.sequence)?,
                            runtime_epoch: self.host.runtime_epoch(),
                            export,
                        });
                    }
                }
                Err(error) if self.storage.is_some() => {
                    // 确认可能在两次读取之间释放 SDK 窗口，从持久页重读同一排他下界。
                    events = self
                        .runtime
                        .session_history
                        .read(self.agent_id)
                        .await?
                        .history(query)
                        .await?
                        .events;
                    if events.is_empty() {
                        return Err(RuntimeError::InvalidInput(format!(
                            "缺少已提交的 SDK 历史：{error}"
                        )));
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        validate_commit_cut(
            &events,
            self.host.runtime_epoch(),
            base,
            self.history_cursor,
            through,
        )?;
        Ok(events)
    }

    fn apply_snapshot(
        &mut self,
        mut snapshot: ThreadSnapshot,
        terminal: Option<&Turn>,
    ) -> Result<()> {
        if let Some(next) = snapshot.activity.as_mut()
            && let Some(previous) = self
                .state
                .previous
                .as_ref()
                .and_then(|view| view.activity.as_ref())
            && previous.identity == next.identity
        {
            next.revision = previous.revision;
            if next != previous {
                next.revision = previous.revision.saturating_add(1);
            }
        }
        let previous = self.state.previous.replace(snapshot).expect("已经投递快照");
        let next = self.state.previous.as_ref().expect("刚安装快照");
        let notifications = project_notifications(&previous, next, terminal);
        self.enqueue(&self.thread_id.clone(), next.revision, notifications)
    }

    fn enqueue(
        &mut self,
        thread_id: &str,
        cursor: u64,
        notifications: Vec<ThreadNotification>,
    ) -> Result<()> {
        for notification in notifications {
            let revision = self.state.revision.saturating_add(1);
            let envelope = ThreadNotificationEnvelope::new(
                thread_id.to_owned(),
                self.state.epoch,
                self.state.revision,
                revision,
                mai_protocol::now().timestamp(),
                notification,
            );
            self.validator.validate_notification(thread_id, &envelope)?;
            self.state.revision = revision;
            self.state.pending.push_back((
                ThreadSubscriptionUpdate::Notification {
                    notification: Box::new(envelope),
                },
                cursor,
            ));
        }
        Ok(())
    }
}

impl AgentRuntime {
    /// 校验产品 Thread 所有权后建立隔离的 canonical subscription。
    pub async fn subscribe_thread(
        self: &Arc<Self>,
        thread_id: String,
    ) -> Result<MaiThreadEventSubscription> {
        self.observe_thread(thread_id, None).await
    }

    /// 使用客户端已知的持久历史游标发送旧切点的首帧，并衔接持久历史与当前运行代。
    /// 通知封套中的 `revision` 仍属于本次连接的帧序号。
    pub async fn subscribe_thread_after(
        self: &Arc<Self>,
        thread_id: String,
        after: u64,
    ) -> Result<MaiThreadEventSubscription> {
        self.observe_thread(thread_id, Some(after)).await
    }

    async fn observe_thread(
        self: &Arc<Self>,
        thread_id: String,
        after: Option<u64>,
    ) -> Result<MaiThreadEventSubscription> {
        let product_agent_id = parse_thread_agent_id(&thread_id)?;
        let agent = self.agent(product_agent_id).await?;
        let summary = agent.summary.read().await.clone();
        ensure_readable_product_thread(&summary)?;
        let lifecycle = self
            .state
            .thread_subscriptions
            .guard(product_agent_id)
            .await
            .ok_or_else(|| RuntimeError::ThreadNotFound(thread_id.clone()))?;
        let resident = self.ensure_thread(product_agent_id).await?;
        ensure_live_canonical_thread(&thread_id, &resident.handle.snapshot())?;
        let inner = resident.handle.subscribe();
        let epoch = connection_epoch(resident.handle.runtime_epoch());
        let published = match &resident.storage {
            Some(lease) => Some(lease.subscribe_history_published().await?),
            None => None,
        };
        let mut subscription = MaiThreadEventSubscription {
            inner,
            runtime: Arc::clone(self),
            agent_id: product_agent_id,
            agent,
            host: resident.handle,
            storage: resident.storage,
            history_cursor: 0,
            archive: ArchiveProgress {
                published,
                ..Default::default()
            },
            initial: None,
            target: None,
            thread_id,
            lifecycle,
            validator: ThreadUpdateValidator::default(),
            state: SubscriptionState {
                epoch,
                ..SubscriptionState::default()
            },
        };
        if let Some(after) = after {
            if after
                > cursor(
                    subscription.history_base(),
                    subscription.host.snapshot().commit_sequence,
                )?
            {
                return invalid_thread_update("重连游标超出当前已发布水位");
            }
            let lower = after.checked_sub(1).ok_or_else(|| {
                RuntimeError::InvalidInput("重连游标必须是已提交的历史游标".into())
            })?;
            let page = self
                .session_history
                .read(product_agent_id)
                .await?
                .history(HistoryQuery {
                    after: lower,
                    through: Some(after),
                    limit: 1,
                })
                .await?;
            let event =
                page.events.into_iter().next().ok_or_else(|| {
                    RuntimeError::InvalidInput("重连游标没有已持久化的提交".into())
                })?;
            let epoch_base = after
                .checked_sub(event.export.effect.sequence)
                .ok_or_else(|| RuntimeError::InvalidInput("重连游标早于 SDK 序号".into()))?;
            subscription.initial = Some(
                subscription
                    .project(&event.export.state, epoch_base)
                    .await?,
            );
            subscription.history_cursor = after;
        }
        Ok(subscription)
    }

    /// 读取一个产品 Thread 的 authoritative snapshot。
    pub async fn thread_snapshot(self: &Arc<Self>, thread_id: String) -> Result<ThreadSnapshot> {
        let product_agent_id = parse_thread_agent_id(&thread_id)?;
        let agent = self.agent(product_agent_id).await?;
        let summary = agent.summary.read().await.clone();
        ensure_readable_product_thread(&summary)?;
        let resident = self.ensure_thread(product_agent_id).await?;
        let state = resident.handle.snapshot();
        ensure_live_canonical_thread(&thread_id, &state)?;
        let active_mcp_servers = agent.active_mcp_servers.read().await;
        let snapshot = project_thread_snapshot(&summary, &state, &active_mcp_servers)?;
        translate_snapshot(
            snapshot,
            resident
                .storage
                .as_ref()
                .map_or(0, |lease| lease.history_base()),
        )
    }

    /// 将 SDK 的当前 Turn 与已经落盘的历史组成运行中聊天。
    pub async fn active_thread_turn_history(
        self: &Arc<Self>,
        agent_id: AgentId,
    ) -> Result<Option<ThreadTurnHistory>> {
        let snapshot = self.thread_snapshot(agent_id.to_string()).await?;
        let Some(turn) = snapshot.active_turn else {
            return Ok(None);
        };
        self.read_active_turn_history(agent_id, turn).await.map(Some)
    }

    /// Review Run 只展示归属本次 input 的活动 Turn；冷 reviewer 无需为读取 Run 启动容器。
    pub(crate) async fn active_review_turn_history(
        self: &Arc<Self>,
        agent_id: AgentId,
        input_id: &str,
    ) -> Result<Option<ThreadTurnHistory>> {
        if self.resident_thread(agent_id).is_none() {
            return Ok(None);
        }
        let snapshot = self.thread_snapshot(agent_id.to_string()).await?;
        let Some(turn) = snapshot
            .active_turn
            .filter(|turn| turn.input_id.as_deref() == Some(input_id))
        else {
            return Ok(None);
        };
        self.read_active_turn_history(agent_id, turn).await.map(Some)
    }

    async fn read_active_turn_history(
        &self,
        agent_id: AgentId,
        turn: Turn,
    ) -> Result<ThreadTurnHistory> {
        let reader = self.session_history.read(agent_id).await?;
        let effects = turn_effects(&reader, &turn.id).await?;
        Ok(ThreadTurnHistory {
            items: project_active_turn_items_from_effects(&turn.thread_id, &effects, &turn.id),
            turn,
            context_disposition: ThreadContextDisposition::Active,
        })
    }

    /// 用 canonical Thread effect 分页读取一个 Thread 的 Turn history。
    ///
    /// 一轮 Turn 的 typed 事实分散在多条 effect 里，因此本方法按页读取 canonical effect，直到归并出
    /// `limit` 个完整 Turn（同时含起始与终态 effect），再把最旧一个 Turn 的终态提交序号作为
    /// `next_cursor`；该游标是本页的排他上界，必须原样传回。宿主只使用 pl-core 的 typed 解码与
    /// 所有权校验，不查询会话 SQLite 的表或键，也不从驻留快照猜旧历史。
    pub async fn thread_turns(
        &self,
        thread_id: String,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<ThreadTurnPage> {
        let product_agent_id = parse_thread_agent_id(&thread_id)?;
        let agent = self.agent(product_agent_id).await?;
        let summary = agent.summary.read().await.clone();
        ensure_readable_product_thread(&summary)?;
        // 历史查询只依赖 pl-core 的 durable effects；冷 Thread 无需为读历史而启动容器和 MCP。
        if let Some(resident) = self.resident_thread(product_agent_id) {
            flush_resident_history(&resident).await?;
        }
        let before_sequence = cursor.map(parse_turn_cursor).transpose()?;
        let limit = limit.clamp(1, EFFECT_PAGE_LIMIT);
        let reader = self.session_history.read(product_agent_id).await?;
        let mut effects = Vec::new();
        let mut before = before_sequence;
        let exhausted;
        let mut turns = Vec::new();
        loop {
            let page = effects_before(
                &reader,
                EffectWindow {
                    before_sequence: before,
                    limit: EFFECT_PAGE_LIMIT,
                },
            )
            .await?;
            if page.effects.is_empty() {
                exhausted = true;
                break;
            }
            let next_before_sequence = page.next_before_sequence;
            effects.extend(page.effects);
            turns = project_turn_history_from_effects(&thread_id, &effects)
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
            if turns.len() >= limit {
                exhausted = next_before_sequence.is_none();
                break;
            }
            match next_before_sequence {
                Some(sequence) => before = Some(sequence),
                None => {
                    exhausted = true;
                    break;
                }
            }
        }
        let has_more_loaded = turns.len() > limit;
        turns.truncate(limit);
        let next_cursor = if exhausted && !has_more_loaded {
            None
        } else {
            turns
                .last()
                .and_then(|turn| turn_terminal_sequence(&effects, &turn.turn.id))
                .map(|sequence| sequence.to_string())
        };
        Ok(ThreadTurnPage { turns, next_cursor })
    }

    /// 最近一轮或指定身份的 SDK 已完成轮次。包括只有终态收据的启动失败。
    pub(crate) async fn completed_thread_turn(
        &self,
        agent_id: AgentId,
        turn_id: Option<&str>,
    ) -> Result<Option<ThreadTurnHistory>> {
        let agent = self.agent(agent_id).await?;
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        if let Some(resident) = self.resident_thread(agent_id) {
            flush_resident_history(&resident).await?;
        }
        let reader = self.session_history.read(agent_id).await?;
        let record = match turn_id {
            Some(id) => reader.completed_turn(id).await?,
            None => reader.latest_completed_turn().await?,
        };
        let Some(record) = record else {
            return Ok(None);
        };
        let thread_id = agent_id.to_string();
        let effects = turn_effects(&reader, &record.turn_id).await?;
        crate::thread_projection::project_completed_turn(&thread_id, &effects, &record.turn_id)
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
    }
    pub(crate) async fn completed_thread_turn_for_input(
        &self,
        agent_id: AgentId,
        input_id: &str,
    ) -> Result<Option<ThreadTurnHistory>> {
        let agent = self.agent(agent_id).await?;
        ensure_readable_product_thread(&*agent.summary.read().await)?;
        if let Some(resident) = self.resident_thread(agent_id) {
            flush_resident_history(&resident).await?;
        }
        let reader = self.session_history.read(agent_id).await?;
        let Some(record) = reader.completed_turn_for_input(input_id).await? else {
            return Ok(None);
        };
        let effects = turn_effects(&reader, &record.turn_id).await?;
        crate::thread_projection::project_completed_turn(
            &agent_id.to_string(),
            &effects,
            &record.turn_id,
        )
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
    }
}

/// 查询指定轮次。读租约跨页固定会话，冷态保持不唤醒。
async fn turn_effects(
    reader: &mai_sessions::SessionReadLease,
    turn_id: &str,
) -> Result<Vec<HistoryEffect>> {
    let mut effects = Vec::new();
    let mut before = None;
    loop {
        let page = effects_before(
            reader,
            EffectWindow {
                before_sequence: before,
                limit: EFFECT_PAGE_LIMIT,
            },
        )
        .await?;
        let started = page.effects.iter().any(|event| {
            event
                .effect
                .turn
                .as_ref()
                .is_some_and(|turn| turn.turn_id == turn_id && turn.state == TurnState::Running)
        });
        effects.extend(page.effects);
        match page.next_before_sequence {
            Some(next) if !started => before = Some(next),
            _ => return Ok(effects),
        }
    }
}

fn cursor(base: u64, sequence: u64) -> Result<u64> {
    base.checked_add(sequence)
        .ok_or_else(|| RuntimeError::InvalidInput("持久会话游标溢出".into()))
}

pub(crate) fn translate_snapshot(
    mut snapshot: ThreadSnapshot,
    base: u64,
) -> Result<ThreadSnapshot> {
    snapshot.revision = cursor(base, snapshot.revision)?;
    if let Some(turn) = &mut snapshot.active_turn {
        turn.revision = cursor(base, turn.revision)?;
    }
    if let Some(storage) = &mut snapshot.storage {
        storage.accepted_sequence = storage
            .accepted_sequence
            .map(|sequence| cursor(base, sequence))
            .transpose()?;
        storage.durable_sequence = storage
            .durable_sequence
            .map(|sequence| cursor(base, sequence))
            .transpose()?;
    }
    Ok(snapshot)
}

fn connection_epoch(epoch: any_agent::thread::current::RuntimeEpoch) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hash = std::hash::DefaultHasher::new();
    epoch.hash(&mut hash);
    hash.finish() & ((1_u64 << 53) - 1)
}

fn validate_commit_cut(
    events: &[HistoryEvent],
    epoch: any_agent::thread::current::RuntimeEpoch,
    base: u64,
    mut after: u64,
    through: u64,
) -> Result<()> {
    if events.is_empty() {
        return invalid_thread_update("提交页没有推进游标");
    }
    for event in events {
        after = cursor(after, 1)?;
        if event.cursor != after
            || event.cursor > through
            || (after > base
                && (event.runtime_epoch != epoch || event.export.effect.sequence != after - base))
        {
            return invalid_thread_update("持久提交与当前运行代无法连续衔接");
        }
    }
    Ok(())
}

fn parse_turn_cursor(cursor: &str) -> Result<u64> {
    cursor.parse::<u64>().map_err(|error| {
        RuntimeError::InvalidInput(format!("invalid Thread turn cursor `{cursor}`: {error}"))
    })
}

pub(crate) fn ensure_readable_product_thread(summary: &AgentSummary) -> Result<()> {
    match summary.resource.state {
        AgentResourceState::Provisioning
        | AgentResourceState::Ready
        | AgentResourceState::Failed => Ok(()),
        AgentResourceState::Deleting | AgentResourceState::Deleted => {
            Err(RuntimeError::ThreadNotFound(summary.id.to_string()))
        }
    }
}

/// canonical Thread 是否仍处于可观察的 open 生命周期。
pub(crate) fn ensure_live_canonical_thread(
    thread_id: &str,
    snapshot: &CoreThreadSnapshot,
) -> Result<()> {
    match snapshot.lifecycle {
        ThreadLifecycle::Open => Ok(()),
        ThreadLifecycle::Closing | ThreadLifecycle::Closed => {
            Err(RuntimeError::ThreadNotFound(thread_id.to_owned()))
        }
    }
}

pub(crate) fn parse_thread_agent_id(thread_id: &str) -> Result<AgentId> {
    AgentId::parse_str(thread_id).map_err(|error| {
        RuntimeError::InvalidInput(format!("invalid product Thread id `{thread_id}`: {error}"))
    })
}

#[cfg(test)]
mod late_archive_tests;

#[cfg(test)]
mod tests {
    use any_agent::thread::ThreadSnapshot as CoreThreadSnapshot;
    use chrono::Utc;
    use mai_protocol::{
        AgentResourceSnapshot, AgentSummary, RuntimeUsageSnapshot, ThreadNotification,
        ThreadNotificationEnvelope, Turn,
    };
    use pretty_assertions::assert_eq;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn reconnect_replays_past_run_then_checks_the_live_run_sequence() {
        fn event(
            cursor: u64,
            sequence: u64,
            runtime_epoch: any_agent::thread::current::RuntimeEpoch,
        ) -> HistoryEvent {
            HistoryEvent {
                cursor,
                runtime_epoch,
                export: Arc::new(any_agent::thread::HistoryExport {
                    effect: Arc::new(any_agent::thread::ThreadEffectBatch {
                        sequence,
                        ..Default::default()
                    }),
                    state: CoreThreadSnapshot {
                        commit_sequence: sequence,
                        ..Default::default()
                    },
                    output_claim: None,
                }),
            }
        }
        let previous = any_agent::thread::current::RuntimeEpoch::new();
        let live = any_agent::thread::current::RuntimeEpoch::new();
        let seam = [event(3, 3, previous), event(4, 1, live)];
        assert!(validate_commit_cut(&seam, live, 3, 2, 4).is_ok());
        assert!(validate_commit_cut(&seam[1..], live, 3, 2, 4).is_err());
        assert!(validate_commit_cut(&seam, previous, 3, 2, 4).is_err());
        assert!(validate_commit_cut(&seam, live, 3, 3, 4).is_err());
    }

    #[test]
    fn thread_readability_and_liveness_follow_resource_and_lifecycle() {
        let id = Uuid::new_v4();
        let thread_id = id.to_string();
        let mut summary = summary(id);
        let mut snapshot = CoreThreadSnapshot::default();

        assert!(ensure_readable_product_thread(&summary).is_ok());
        assert!(ensure_live_canonical_thread(&thread_id, &snapshot).is_ok());

        summary.resource.state = AgentResourceState::Ready;
        assert!(ensure_readable_product_thread(&summary).is_ok());
        summary.resource.state = AgentResourceState::Failed;
        assert!(ensure_readable_product_thread(&summary).is_ok());
        summary.resource.state = AgentResourceState::Deleting;
        assert!(ensure_readable_product_thread(&summary).is_err());
        summary.resource.state = AgentResourceState::Deleted;
        assert!(ensure_readable_product_thread(&summary).is_err());

        snapshot.lifecycle = ThreadLifecycle::Closing;
        assert!(ensure_live_canonical_thread(&thread_id, &snapshot).is_err());
        snapshot.lifecycle = ThreadLifecycle::Closed;
        assert!(ensure_live_canonical_thread(&thread_id, &snapshot).is_err());
    }

    #[test]
    fn subscription_validator_enforces_ownership_and_sequence() {
        let mut validator = ThreadUpdateValidator::default();
        validator
            .validate_snapshot("thread-a", &ThreadSnapshot::empty("thread-a"))
            .expect("authoritative snapshot");
        assert!(
            validator
                .validate_snapshot("thread-a", &ThreadSnapshot::empty("thread-a"))
                .is_err()
        );

        let first = notification(
            "thread-a",
            1,
            ThreadNotification::TurnStarted {
                turn: turn("thread-a"),
            },
        );
        validator
            .validate_notification("thread-a", &first)
            .expect("first notification continues the snapshot");

        let crossed_thread = notification(
            "thread-b",
            2,
            ThreadNotification::TurnStarted {
                turn: turn("thread-b"),
            },
        );
        assert!(
            validator
                .validate_notification("thread-a", &crossed_thread)
                .is_err()
        );
        let crossed_turn = notification(
            "thread-a",
            2,
            ThreadNotification::TurnStarted {
                turn: turn("thread-b"),
            },
        );
        assert!(
            validator
                .validate_notification("thread-a", &crossed_turn)
                .is_err()
        );
        let gap = notification(
            "thread-a",
            3,
            ThreadNotification::TurnUpdated {
                turn: turn("thread-a"),
            },
        );
        assert!(validator.validate_notification("thread-a", &gap).is_err());

        let next = notification(
            "thread-a",
            2,
            ThreadNotification::TurnUpdated {
                turn: turn("thread-a"),
            },
        );
        validator
            .validate_notification("thread-a", &next)
            .expect("continuous notification");
    }

    #[test]
    fn notification_projection_reports_turn_and_terminal_facts() {
        let mut previous = ThreadSnapshot::empty("thread-a");
        let mut next = ThreadSnapshot::empty("thread-a");
        next.revision = 1;
        next.active_turn = Some(turn("thread-a"));
        assert_eq!(
            project_notifications(&previous, &next, None),
            vec![ThreadNotification::TurnStarted {
                turn: turn("thread-a"),
            }]
        );

        previous = next.clone();
        next.revision = 2;
        next.active_turn = None;
        assert_eq!(
            project_notifications(&previous, &next, Some(&turn("thread-a"))),
            vec![ThreadNotification::TurnCompleted {
                turn: turn("thread-a"),
            }]
        );
        // 没有 typed 终态事实时绝不伪造 TurnCompleted。
        assert!(project_notifications(&previous, &next, None).is_empty());
    }

    fn notification(
        thread_id: &str,
        revision: u64,
        notification: ThreadNotification,
    ) -> ThreadNotificationEnvelope {
        ThreadNotificationEnvelope::new(
            thread_id,
            0,
            revision.saturating_sub(1),
            revision,
            i64::try_from(revision).expect("revision timestamp"),
            notification,
        )
    }

    fn turn(thread_id: &str) -> Turn {
        Turn::queued("turn-a", thread_id, 0)
    }

    pub(super) fn summary(id: AgentId) -> AgentSummary {
        let now = Utc::now();
        AgentSummary {
            id,
            parent_id: None,
            task_id: None,
            project_id: None,
            role: None,
            profile_id: None,
            workspace: None,
            review_run_id: None,
            name: "thread".to_string(),
            resource: AgentResourceSnapshot::default(),
            runtime: None,
            last_turn: None,
            container_id: None,
            docker_image: String::new(),
            provider_id: "test".to_string(),
            provider_name: "test".to_string(),
            model: "test".to_string(),
            reasoning_effort: None,
            created_at: now,
            updated_at: now,
            usage: RuntimeUsageSnapshot::default(),
        }
    }
}
