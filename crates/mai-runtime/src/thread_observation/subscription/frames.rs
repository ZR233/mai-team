//! 订阅帧投影：完整基线快照、按真实 SDK 提交聚合的增量批次与持久水位推进。

use any_agent::thread::{HistoryExport, TurnState};
use mai_protocol::{
    ThreadNotification, ThreadNotificationEnvelope, ThreadObservation, ThreadSnapshot,
    ThreadSubscriptionUpdate, Turn,
};

use super::*;
use crate::runtime_agent_api::project_thread_snapshot;
use crate::runtime_thread_events::translate_snapshot;
use crate::thread_projection::{project_notifications, project_turn};

/// 来源身份中的 observation 部分。
///
/// `durableThrough` 是同一来源内的持久推进，不属于来源换代；四种来源必须分开比较，
/// 否则 checkpoint 基线会直接接上首个 durable 提交的增量，而不是先重基。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourceKind {
    Live,
    Durable,
    Checkpoint,
    Uninitialized,
}

impl SourceKind {
    fn of(observation: &ThreadObservation) -> (Self, Option<&str>) {
        match observation {
            ThreadObservation::Live { epoch, .. } => (Self::Live, Some(epoch.as_str())),
            ThreadObservation::Durable { epoch, .. } => (Self::Durable, Some(epoch.as_str())),
            ThreadObservation::Checkpoint { epoch, .. } => (Self::Checkpoint, Some(epoch.as_str())),
            ThreadObservation::Uninitialized => (Self::Uninitialized, None),
        }
    }

    /// 只有 live 与 durable 基线可以接续 typed 增量。
    pub(super) fn accepts_notifications(self) -> bool {
        matches!(self, Self::Live | Self::Durable)
    }
}

/// 两帧是否属于同一来源：kind 与 SDK epoch 都必须一致。
pub(super) fn same_source(previous: &ThreadObservation, next: &ThreadObservation) -> bool {
    SourceKind::of(previous) == SourceKind::of(next)
}

fn kind_of(observation: &ThreadObservation) -> SourceKind {
    SourceKind::of(observation).0
}

impl MaiThreadEventSubscription {
    /// 投影一个 canonical 状态为产品快照；live 才读取实时字段。
    pub(super) async fn project_state(
        &self,
        state: &CoreThreadSnapshot,
        observation: &ThreadObservation,
        base: u64,
    ) -> Result<ThreadSnapshot> {
        let summary = self.agent.summary.read().await.clone();
        let active_mcp_servers = if observation.is_live() {
            Some(self.agent.active_mcp_servers.read().await.clone())
        } else {
            None
        };
        let snapshot =
            project_thread_snapshot(&summary, state, observation, active_mcp_servers.as_deref())?;
        translate_snapshot(snapshot, base)
    }

    /// 把一笔真实提交投影成批次；来源 kind、epoch 或基线种类变化时改发完整 Snapshot。
    ///
    /// 只有 live 与 durable 基线能接续提交批次：checkpoint/uninitialized 之后的首个持久
    /// 提交一定先重基，即使 epoch 相同。同源 `durableThrough` 前进不是换代，不重发基线。
    /// `completion` 是该笔提交 `effect.turn` 携带的真实非 Running 终态，批内只映射一次；
    /// 合法 rebase/重连再次交付同一提交是至少一次重放，由消费方幂等归约。
    pub(super) fn apply_or_rebase(
        &mut self,
        snapshot: ThreadSnapshot,
        completion: Option<Turn>,
    ) -> Result<()> {
        let continues = self.previous.as_ref().is_some_and(|previous| {
            same_source(&previous.observation, &snapshot.observation)
                && kind_of(&previous.observation).accepts_notifications()
        });
        if continues {
            self.apply_commit(snapshot, completion)
        } else {
            self.accept_epoch(&snapshot.observation);
            self.send_snapshot(snapshot)
        }
    }

    /// 一笔真实提交：所有 typed 变化装进同一个批次，空变化也推进真实切点。
    fn apply_commit(
        &mut self,
        mut snapshot: ThreadSnapshot,
        completion: Option<Turn>,
    ) -> Result<()> {
        if let Some(next) = snapshot.activity.as_mut()
            && let Some(previous) = self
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
        let previous = self.previous.replace(snapshot).expect("已经建立基线快照");
        let next = self.previous.as_ref().expect("刚安装快照");
        let mut changes = project_notifications(&previous, next);
        if let Some(turn) = completion {
            changes.insert(0, ThreadNotification::TurnCompleted { turn });
        }
        self.send_batch(changes)
    }

    pub(super) fn send_snapshot(&mut self, snapshot: ThreadSnapshot) -> Result<()> {
        self.validator
            .validate_snapshot(&self.thread_id, &snapshot)?;
        self.revision = snapshot.revision;
        self.previous = Some(snapshot.clone());
        self.pending.push_back(ThreadSubscriptionUpdate::Snapshot {
            snapshot: Box::new(snapshot),
        });
        Ok(())
    }

    /// 未产生新提交的瞬态观察变化用完整 Snapshot 表达，沿用原提交切点；没有变化则不发帧。
    pub(super) fn send_view_snapshot(&mut self, snapshot: ThreadSnapshot) -> Result<()> {
        if self.previous.as_ref() == Some(&snapshot) {
            return Ok(());
        }
        self.send_snapshot(snapshot)
    }

    /// 投递一笔真实提交的原子批次；`base` 是上一已投影提交切点，`revision` 是这笔提交切点。
    fn send_batch(&mut self, changes: Vec<ThreadNotification>) -> Result<()> {
        let epoch = self
            .epoch
            .clone()
            .ok_or_else(|| RuntimeError::InvalidInput("提交批次缺少来源 epoch".into()))?;
        let revision = self.previous.as_ref().expect("批次需要已安装快照").revision;
        let base = self.revision;
        let envelope = ThreadNotificationEnvelope::new(
            self.thread_id.clone(),
            epoch,
            base,
            revision,
            mai_protocol::now().timestamp(),
            changes,
        );
        self.validator
            .validate_notification(&self.thread_id, &envelope)?;
        self.revision = revision;
        self.pending
            .push_back(ThreadSubscriptionUpdate::Notification {
                notification: Box::new(envelope),
            });
        Ok(())
    }

    pub(super) fn push_history_advanced(&mut self, durable_through: u64) {
        self.pending
            .push_back(ThreadSubscriptionUpdate::HistoryAdvanced {
                thread_id: self.thread_id.clone(),
                durable_through,
            });
    }

    pub(super) fn accept_epoch(&mut self, observation: &ThreadObservation) {
        self.epoch = observation.epoch().map(str::to_string);
    }

    pub(super) fn projected_cursor(&self) -> u64 {
        match &self.source {
            Some(Source::Live(live)) => live.cursor,
            Some(Source::Cold) | None => self.delivered,
        }
    }

    /// 只推进已经投影到的 durable 部分；不把 SDK revision 冒充持久水位。
    pub(super) fn advance_delivered(&mut self) {
        let target = self.durable.current().min(self.projected_cursor());
        if target > self.delivered {
            self.delivered = target;
        }
    }

    pub(super) fn announce_projected(&mut self) {
        if self.delivered > self.announced {
            self.announced = self.delivered;
            self.push_history_advanced(self.delivered);
        }
    }
}

/// 从一次提交导出的 SDK 效果投影终态轮次；缺失时不伪造完成。
///
/// `Running` 与缺失都不算完成：完成帧只能来自 SDK 真实终态事实，不能以活动轮是否为空
/// 推导。调用方负责按逻辑终态身份去重后再投影。
pub(super) fn terminal_turn(
    thread_id: &str,
    export: &HistoryExport,
    revision: u64,
) -> Result<Option<Turn>> {
    let effect = &export.effect;
    let Some(record) = effect
        .turn
        .as_ref()
        .filter(|record| record.state != TurnState::Running)
    else {
        return Ok(None);
    };
    project_turn(
        thread_id,
        &export.state,
        record,
        None,
        effect
            .committed_at
            .saturating_sub(record.elapsed_ms.unwrap_or(0).div_ceil(1000) as i64),
        effect.committed_at,
        revision,
    )
    .map(Some)
    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
}
