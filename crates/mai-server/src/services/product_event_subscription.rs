//! 产品事件断线补放与实时流使用同一序列；重同步信号不前移 SSE 游标。

use std::{collections::VecDeque, sync::Arc};

use mai_protocol::MaiProductEventEnvelope;
use mai_store::MaiStore;
use serde::Serialize;
use tokio::sync::broadcast;

const REPLAY_PAGE: usize = 1_000;

pub(super) struct ProductSubscription {
    live: broadcast::Receiver<MaiProductEventEnvelope>,
    store: Arc<MaiStore>,
    replay: VecDeque<MaiProductEventEnvelope>,
    replay_pending: bool,
    cursor: Option<u64>,
    ended: bool,
}

pub(super) enum ProductUpdate {
    Event(Box<MaiProductEventEnvelope>),
    Resync(ProductResync),
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProductResync {
    last_event_id: Option<u64>,
    reason: ResyncReason,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ResyncReason {
    Lagged { dropped: u64 },
    ReplayFailed,
    HistoryGap,
}

impl ProductSubscription {
    /// 调用方必须先订阅广播；历史查询期间提交的新事件要么被补放、要么留在广播中。
    pub(super) fn open(
        live: broadcast::Receiver<MaiProductEventEnvelope>,
        store: Arc<MaiStore>,
        cursor: Option<u64>,
    ) -> Self {
        // 由 SSE 流驱动首批查询，让任何补放故障走同一个控制消息。
        Self {
            live,
            store,
            replay_pending: cursor.is_some(),
            replay: VecDeque::new(),
            cursor,
            ended: false,
        }
    }

    pub(super) async fn next(&mut self) -> Option<ProductUpdate> {
        if self.ended {
            return None;
        }
        loop {
            if let Some(event) = self.replay.pop_front() {
                return Some(self.deliver(event));
            }
            if self.replay_pending {
                let cursor = self.cursor.expect("补放必须从已交付事件之后继续");
                match self.store.product_events_after(cursor, REPLAY_PAGE).await {
                    Ok(page) => {
                        self.replay_pending = page.len() == REPLAY_PAGE;
                        self.replay = page.into();
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%error, cursor, "产品 SSE 补放失败");
                        return Some(self.resync(ResyncReason::ReplayFailed));
                    }
                }
            }
            match self.live.recv().await {
                Ok(event) if self.cursor.is_some_and(|cursor| event.sequence <= cursor) => {}
                Ok(event) => return Some(self.deliver(event)),
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    return Some(self.resync(ResyncReason::Lagged { dropped }));
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    fn deliver(&mut self, event: MaiProductEventEnvelope) -> ProductUpdate {
        if self
            .cursor
            .is_some_and(|cursor| event.sequence != cursor.saturating_add(1))
        {
            return self.resync(ResyncReason::HistoryGap);
        }
        self.cursor = Some(event.sequence);
        ProductUpdate::Event(Box::new(event))
    }

    fn resync(&mut self, reason: ResyncReason) -> ProductUpdate {
        // 当前流已经不连续。客户端可以依 reason 补放或刷新产品数据后新建订阅。
        self.ended = true;
        ProductUpdate::Resync(ProductResync {
            last_event_id: self.cursor,
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn subscription_overlaps_durable_replay_and_broadcast_without_loss_or_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(
            MaiStore::open_with_config_path(
                temp.path().join("db.sqlite3"),
                temp.path().join("config.toml"),
            )
            .await
            .unwrap(),
        );
        let (tx, live) = broadcast::channel(4);
        let event = |sequence| MaiProductEventEnvelope {
            sequence,
            timestamp: mai_protocol::now(),
            kind: mai_protocol::MaiProductEventKind::OperationFailed {
                scope: "test".into(),
                agent_id: None,
                message: sequence.to_string(),
            },
        };
        store.append_product_event(&event(1)).await.unwrap();
        tx.send(event(1)).unwrap();
        let mut stream = ProductSubscription::open(live, store.clone(), Some(0));
        let mut received = Vec::new();
        for seq in [1, 2] {
            let update = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
                .await
                .unwrap()
                .unwrap();
            let ProductUpdate::Event(delivered) = update else {
                panic!("预期产品事件")
            };
            received.push(delivered.sequence);
            if seq == 1 {
                // 首批补放读取后才写入第二个事件，覆盖接续广播及重复首事件。
                store.append_product_event(&event(2)).await.unwrap();
                tx.send(event(2)).unwrap();
            }
        }
        assert_eq!(received, [1, 2]);

        for seq in 3..8 {
            tx.send(event(seq)).unwrap();
        }
        let Some(ProductUpdate::Resync(signal)) = stream.next().await else {
            panic!("滞后时必须明确通知客户端重同步");
        };
        assert_eq!(
            signal,
            ProductResync {
                last_event_id: Some(2),
                reason: ResyncReason::Lagged { dropped: 1 },
            }
        );
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn initial_replay_failure_delivers_control_signal_without_advancing_cursor() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("db.sqlite3");
        let store = Arc::new(
            MaiStore::open_with_config_path(&db, temp.path().join("config.toml"))
                .await
                .unwrap(),
        );
        let (_tx, live) = broadcast::channel(2);
        let mut stream = ProductSubscription::open(live, store, Some(42));
        rusqlite::Connection::open(db)
            .unwrap()
            .execute("DROP TABLE product_events", [])
            .unwrap();
        let Some(ProductUpdate::Resync(resync)) = stream.next().await else {
            panic!("首批失败仍须交付一个 SSE 控制事件");
        };
        assert_eq!(
            serde_json::to_value(resync).unwrap(),
            serde_json::json!({"lastEventId":42,"reason":"replayFailed"})
        );
        assert!(stream.next().await.is_none());
    }
}
