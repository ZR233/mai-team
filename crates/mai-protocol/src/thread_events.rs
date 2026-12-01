//! Mai Thread 订阅协议：事件身份直接承接原生 LoopEventSubscription 的原子切面。

use crate::{ThreadSnapshot, ThreadTurnHistory};
use serde::{Deserialize, Serialize};

/// 每个原生 batch 的产品投影；仅包含允许展示的产品事实。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ThreadNotification {
    /// 同一原生 batch 的完整产品快照，历史内容仍从 History 读取。
    SnapshotUpdated {
        snapshot: Box<ThreadSnapshot>,
        history_changed: bool,
        live_turn: Option<Box<ThreadTurnHistory>>,
    },
    /// 广播接收器发生缺口，客户端必须重新订阅并回读历史。
    Lagged { dropped: u64 },
}

/// 一条原生 batch 对应一个封套，不为单个产品字段额外分配事件身份。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadNotificationEnvelope {
    pub thread_id: String,
    /// 原生 runtime epoch 的 UUID 字符串。
    pub epoch: String,
    pub base_event_seq: u64,
    pub event_seq: u64,
    pub notification: ThreadNotification,
}

/// 原子订阅首帧或后续原生 batch 投影。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ThreadSubscriptionUpdate {
    Snapshot {
        snapshot: Box<ThreadSnapshot>,
        epoch: String,
        last_event_seq: u64,
        live_turn: Option<Box<ThreadTurnHistory>>,
    },
    Notification {
        notification: Box<ThreadNotificationEnvelope>,
    },
}
