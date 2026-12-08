//! 产品订阅帧的投影与连续性校验。

use std::collections::HashMap;

use mai_protocol::{ThreadNotification, ThreadNotificationEnvelope, ThreadSnapshot, Turn};

use crate::{Result, RuntimeError};

/// 产品通知封套的所有权与序号校验。
///
/// 校验与产品客户端一致：Thread 身份必须匹配、同一来源 epoch 内水位必须严格逐帧 +1。任何
/// 不一致都表示订阅会拼出一个有洞的视图，因此直接失败而不是继续降级。来源或 epoch 变化时
/// 服务端先发完整 Snapshot 重建基线，该快照会重置本校验器；同一连接内允许出现多帧快照。
#[derive(Debug, Default)]
pub(crate) struct ThreadUpdateValidator {
    epoch: Option<String>,
    revision: Option<u64>,
}

impl ThreadUpdateValidator {
    /// 接受一帧权威快照，并用它的 revision 重播通知水位。
    ///
    /// 快照既可以是首帧，也可以是来源/epoch 变化后的基线替换；两种情况都重置 epoch 与
    /// 通知水位，后续通知从这帧 revision 连续递增。
    pub(crate) fn validate_snapshot(
        &mut self,
        thread_id: &str,
        snapshot: &ThreadSnapshot,
    ) -> Result<()> {
        if snapshot.thread.id != thread_id {
            return invalid_thread_update(format!(
                "snapshot belongs to {}, expected {thread_id}",
                snapshot.thread.id
            ));
        }
        if snapshot
            .active_turn
            .as_ref()
            .is_some_and(|turn| turn.thread_id != thread_id)
        {
            return invalid_thread_update("snapshot active Turn crossed Thread ownership");
        }
        self.epoch = None;
        self.revision = Some(snapshot.revision);
        Ok(())
    }

    /// 校验一条出站通知封套的 Thread 身份、epoch 与连续水位。
    pub(crate) fn validate_notification(
        &mut self,
        thread_id: &str,
        envelope: &ThreadNotificationEnvelope,
    ) -> Result<()> {
        if envelope.thread_id != thread_id {
            return invalid_thread_update(format!(
                "notification belongs to {}, expected {thread_id}",
                envelope.thread_id
            ));
        }
        if matches!(envelope.notification, ThreadNotification::Lagged { .. }) {
            // lagged 帧携带新的 epoch 与水位，客户端据此重同步而不是继续拼接。
            self.epoch = Some(envelope.epoch.clone());
            self.revision = Some(envelope.revision);
            return Ok(());
        }
        match &self.epoch {
            None => self.epoch = Some(envelope.epoch.clone()),
            Some(epoch) if epoch == &envelope.epoch => {}
            Some(epoch) => {
                return invalid_thread_update(format!(
                    "epoch changed from {epoch} to {}",
                    envelope.epoch
                ));
            }
        }
        let expected = self
            .revision
            .map(|revision| revision.saturating_add(1))
            .ok_or_else(|| {
                RuntimeError::InvalidInput("notification arrived before snapshot".to_string())
            })?;
        if envelope.revision != expected {
            return invalid_thread_update(format!(
                "Thread revision gap: expected {expected}, got {}",
                envelope.revision
            ));
        }
        self.validate_ownership(thread_id, &envelope.notification)?;
        self.revision = Some(envelope.revision);
        Ok(())
    }

    fn validate_ownership(&self, thread_id: &str, notification: &ThreadNotification) -> Result<()> {
        match notification {
            ThreadNotification::TurnStarted { turn }
            | ThreadNotification::TurnUpdated { turn }
            | ThreadNotification::TurnCompleted { turn } => {
                if turn.thread_id != thread_id {
                    return invalid_thread_update(format!(
                        "Turn {} crossed Thread ownership",
                        turn.id
                    ));
                }
            }
            ThreadNotification::InteractionChanged { interaction } => {
                if interaction.scope.thread_id != thread_id {
                    return invalid_thread_update("interaction crossed Thread ownership");
                }
            }
            ThreadNotification::ThreadRuntimeUpdated { runtime } => {
                if runtime.thread_id != thread_id {
                    return invalid_thread_update("runtime snapshot crossed Thread ownership");
                }
            }
            ThreadNotification::ThreadStatusChanged { .. }
            | ThreadNotification::ActivityChanged { .. }
            | ThreadNotification::StorageChanged { .. }
            | ThreadNotification::Lagged { .. } => {}
        }
        Ok(())
    }
}

/// 由相邻两帧权威快照推导 typed 通知。
///
/// 只投影 snapshot 本身能确定的事实：Turn 生命周期、interaction、runtime、storage 与 activity。
/// 已经提交的终态 Turn 不在快照里，由调用方从 SDK 真实终态事实补齐后传入；传入前必须按逻辑
/// 终态身份去重，缺失时不生成 `TurnCompleted`，绝不把活动轮为空推导成完成，也不把运行中的
/// Turn 冒充成终态。
pub(crate) fn project_notifications(
    previous: &ThreadSnapshot,
    next: &ThreadSnapshot,
    terminal_turn: Option<&Turn>,
) -> Vec<ThreadNotification> {
    let mut notifications = Vec::new();
    if previous.thread.status != next.thread.status {
        notifications.push(ThreadNotification::ThreadStatusChanged {
            status: next.thread.status,
        });
    }
    // 同一终态在一帧里只表达一次；历史重放没有活动轮，完成仍来自提交携带的终态事实。
    let mut completed: Option<&str> = None;
    match (previous.active_turn.as_ref(), next.active_turn.as_ref()) {
        (None, Some(turn)) => {
            notifications.push(ThreadNotification::TurnStarted { turn: turn.clone() })
        }
        (Some(before), Some(after)) if before.id == after.id => {
            if before != after {
                notifications.push(ThreadNotification::TurnUpdated {
                    turn: after.clone(),
                });
            }
        }
        (Some(before), Some(after)) => {
            if let Some(turn) = terminal_turn.filter(|turn| turn.id == before.id) {
                completed = Some(turn.id.as_str());
                notifications.push(ThreadNotification::TurnCompleted { turn: turn.clone() });
            }
            notifications.push(ThreadNotification::TurnStarted {
                turn: after.clone(),
            });
        }
        (Some(before), None) => {
            if let Some(turn) = terminal_turn.filter(|turn| turn.id == before.id) {
                completed = Some(turn.id.as_str());
                notifications.push(ThreadNotification::TurnCompleted { turn: turn.clone() });
            }
        }
        (None, None) => {}
    }
    if let Some(turn) = terminal_turn
        && completed != Some(turn.id.as_str())
    {
        notifications.insert(0, ThreadNotification::TurnCompleted { turn: turn.clone() });
    }

    let known = previous
        .interactions
        .iter()
        .map(|interaction| (interaction.interaction_id.as_str(), interaction))
        .collect::<HashMap<_, _>>();
    for interaction in &next.interactions {
        if known
            .get(interaction.interaction_id.as_str())
            .is_none_or(|before| *before != interaction)
        {
            notifications.push(ThreadNotification::InteractionChanged {
                interaction: Box::new(interaction.clone()),
            });
        }
    }

    if previous.runtime != next.runtime
        && let Some(runtime) = next.runtime.clone()
    {
        notifications.push(ThreadNotification::ThreadRuntimeUpdated {
            runtime: Box::new(runtime),
        });
    }
    if previous.storage != next.storage {
        notifications.push(ThreadNotification::StorageChanged {
            storage: next.storage.clone().map(Box::new),
        });
    }
    if previous.activity != next.activity {
        notifications.push(ThreadNotification::ActivityChanged {
            activity: next.activity.clone().map(Box::new),
        });
    }
    notifications
}

pub(crate) fn invalid_thread_update<T>(message: impl Into<String>) -> Result<T> {
    Err(RuntimeError::InvalidInput(message.into()))
}
