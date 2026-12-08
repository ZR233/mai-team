//! 订阅帧投影：完整基线快照、相邻帧差异通知与持久水位推进。

use any_agent::thread::{HistoryExport, TurnState};
use mai_protocol::{
    ThreadNotification, ThreadNotificationEnvelope, ThreadObservation, ThreadSnapshot,
    ThreadSubscriptionUpdate, Turn,
};

use super::*;
use crate::runtime_agent_api::project_thread_snapshot;
use crate::runtime_thread_events::translate_snapshot;
use crate::thread_projection::{project_notifications, project_turn};

/// 本次连接记住的逻辑终态条数。
///
/// 只覆盖相邻切面重复携带、live→durable 与重建基线之间的重放窗口；不从更旧 `after`
/// 重连时，新的订阅不共享这份状态，未被客户端确认的历史事实仍会重新交付。
const TERMINAL_MEMORY: usize = 16;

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

    /// 同一来源内做增量投影；来源 kind、epoch 或基线种类变化时发完整 Snapshot。
    ///
    /// 只有 live 与 durable 基线能接续增量：checkpoint/uninitialized 之后的首个持久提交
    /// 一定先重基，即使 epoch 相同。同源 `durableThrough` 前进不是换代，不重发基线。
    /// `terminal` 只在该逻辑终态尚未投递给本连接时传入，重建基线也不会重复补发旧终态。
    pub(super) fn apply_or_rebase(
        &mut self,
        snapshot: ThreadSnapshot,
        terminal: Option<Turn>,
    ) -> Result<bool> {
        let terminal = terminal.filter(|turn| self.mark_terminal(&turn.id));
        let continues = self.previous.as_ref().is_some_and(|previous| {
            same_source(&previous.observation, &snapshot.observation)
                && kind_of(&previous.observation).accepts_notifications()
        });
        if continues {
            self.apply_diff(snapshot, terminal.as_ref())
        } else {
            self.accept_epoch(&snapshot.observation);
            self.send_snapshot(snapshot)?;
            Ok(true)
        }
    }

    /// 记录一个逻辑终态，并报告它是否是本连接中的第一次。
    ///
    /// 有界窗口只用于抑制同一终态的重放，不承担历史去重：更旧的 `after` 重连属于新订阅，
    /// 会按客户端真实游标重新交付未确认的持久事实。
    fn mark_terminal(&mut self, turn_id: &str) -> bool {
        if self.terminal_marks.iter().any(|known| known == turn_id) {
            return false;
        }
        if self.terminal_marks.len() == TERMINAL_MEMORY {
            self.terminal_marks.pop_front();
        }
        self.terminal_marks.push_back(turn_id.to_string());
        true
    }

    /// 基线切点自身携带的终态已经被该切面覆盖，不再补发完成通知。
    pub(super) fn remember_terminal(&mut self, turn_id: &str) {
        self.mark_terminal(turn_id);
    }

    /// 相邻两帧的 typed 通知；重复或未变化的事实不产生帧。
    fn apply_diff(
        &mut self,
        mut snapshot: ThreadSnapshot,
        terminal: Option<&Turn>,
    ) -> Result<bool> {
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
        let notifications = project_notifications(&previous, next, terminal);
        let framed = !notifications.is_empty();
        for notification in notifications {
            self.push_notification(notification)?;
        }
        Ok(framed)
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

    fn push_notification(&mut self, notification: ThreadNotification) -> Result<()> {
        let epoch = self
            .epoch
            .clone()
            .ok_or_else(|| RuntimeError::InvalidInput("通知缺少来源 epoch".into()))?;
        let revision = self.revision.saturating_add(1);
        let envelope = ThreadNotificationEnvelope::new(
            self.thread_id.clone(),
            epoch,
            self.revision,
            revision,
            mai_protocol::now().timestamp(),
            notification,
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

/// 该提交携带的 SDK 终态轮身份；`Running` 与缺失都不算完成。
pub(super) fn terminal_identity(export: &HistoryExport) -> Option<&str> {
    export
        .effect
        .turn
        .as_ref()
        .filter(|turn| turn.state != TurnState::Running)
        .map(|turn| turn.turn_id.as_str())
}
