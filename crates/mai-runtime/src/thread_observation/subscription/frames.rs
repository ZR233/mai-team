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

    /// 同一来源 epoch 内做增量投影；来源或 epoch 变化时发完整 Snapshot。
    pub(super) fn apply_or_rebase(
        &mut self,
        snapshot: ThreadSnapshot,
        terminal: Option<&Turn>,
    ) -> Result<bool> {
        let same_source = self.previous.as_ref().is_some_and(|previous| {
            previous.observation.epoch() == snapshot.observation.epoch()
                && previous.observation.is_live() == snapshot.observation.is_live()
        });
        if same_source {
            self.apply_diff(snapshot, terminal)
        } else {
            self.accept_epoch(&snapshot.observation);
            self.send_snapshot(snapshot)?;
            Ok(true)
        }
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
pub(super) fn terminal_turn(
    thread_id: &str,
    export: &HistoryExport,
    revision: u64,
) -> Result<Option<Turn>> {
    let effect = &export.effect;
    effect
        .turn
        .as_ref()
        .filter(|turn| turn.state != TurnState::Running)
        .map(|record| {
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
        })
        .transpose()
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
}
