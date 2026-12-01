//! 原生广播身份、缺口和删除撤销的订阅回归。

use super::*;
use chrono::Utc;
use mai_protocol::{AgentResourceSnapshot, RuntimeUsageSnapshot};
use pl_core::thread::{LoopEventBatch, current::RuntimeEpoch};
use pretty_assertions::assert_eq;
use std::sync::atomic::AtomicBool;
use tokio::sync::{RwLock, broadcast};
use uuid::Uuid;

fn subscription() -> (
    MaiThreadEventSubscription,
    broadcast::Sender<Arc<LoopEventBatch>>,
) {
    let id = Uuid::new_v4();
    let now = Utc::now();
    let summary = AgentSummary {
        id,
        parent_id: None,
        task_id: None,
        project_id: None,
        role: None,
        profile_id: None,
        workspace: None,
        review_run_id: None,
        name: "Thread".into(),
        resource: AgentResourceSnapshot::default(),
        runtime: None,
        last_turn: None,
        container_id: None,
        docker_image: String::new(),
        provider_id: "test".into(),
        provider_name: "test".into(),
        model: "test".into(),
        reasoning_effort: None,
        created_at: now,
        updated_at: now,
        usage: RuntimeUsageSnapshot::default(),
    };
    let agent = Arc::new(AgentRecord {
        summary: RwLock::new(summary),
        registration_pending: AtomicBool::new(false),
        container: RwLock::new(None),
        mcp: RwLock::new(None),
        active_mcp_servers: RwLock::new(Vec::new()),
        review_context: RwLock::new(None),
        system_prompt: None,
    });
    let (sender, receiver) = broadcast::channel(2);
    (
        MaiThreadEventSubscription {
            inner: LoopEventSubscription {
                runtime_epoch: RuntimeEpoch::new(),
                last_event_seq: 40,
                view: Arc::default(),
                receiver,
            },
            agent,
            thread_id: id.to_string(),
            lifecycle: CancellationToken::new(),
            initial: true,
            closed: false,
        },
        sender,
    )
}

fn batch(subscription: &MaiThreadEventSubscription, sequence: u64) -> Arc<LoopEventBatch> {
    Arc::new(LoopEventBatch {
        thread_id: subscription.thread_id.clone().into(),
        runtime_epoch: subscription.inner.runtime_epoch,
        event_seq: sequence,
        view: Arc::clone(&subscription.inner.view),
        events: Vec::new(),
    })
}

#[tokio::test]
async fn original_epoch_and_sequence_are_preserved_even_when_commit_revision_is_unchanged() {
    let (mut subscription, sender) = subscription();
    let first = subscription.recv().await.unwrap();
    let ThreadSubscriptionUpdate::Snapshot {
        snapshot,
        epoch,
        last_event_seq,
        live_turn,
    } = first
    else {
        panic!("首帧必须是原子快照");
    };
    assert_eq!(
        (epoch.clone(), last_event_seq, live_turn),
        (subscription.inner.runtime_epoch.to_string(), 40, None)
    );
    sender.send(batch(&subscription, 41)).unwrap();
    sender.send(batch(&subscription, 42)).unwrap();
    for sequence in [41, 42] {
        assert_eq!(
            subscription.recv().await,
            Some(ThreadSubscriptionUpdate::Notification {
                notification: Box::new(ThreadNotificationEnvelope {
                    thread_id: subscription.thread_id.clone(),
                    epoch: epoch.clone(),
                    base_event_seq: sequence - 1,
                    event_seq: sequence,
                    notification: ThreadNotification::SnapshotUpdated {
                        snapshot: snapshot.clone(),
                        history_changed: false,
                        live_turn: None
                    }
                })
            })
        );
    }
}

#[tokio::test]
async fn lagged_subscription_reports_the_gap_and_requires_a_new_atomic_cut() {
    let (mut subscription, sender) = subscription();
    subscription.recv().await.unwrap();
    for sequence in [41, 42, 43] {
        sender.send(batch(&subscription, sequence)).unwrap();
    }
    assert_eq!(
        subscription.recv().await,
        Some(ThreadSubscriptionUpdate::Notification {
            notification: Box::new(ThreadNotificationEnvelope {
                thread_id: subscription.thread_id.clone(),
                epoch: subscription.inner.runtime_epoch.to_string(),
                base_event_seq: 40,
                event_seq: 40,
                notification: ThreadNotification::Lagged { dropped: 1 }
            })
        })
    );
    assert!(subscription.recv().await.is_none());
}

#[tokio::test]
async fn stale_epoch_and_cross_thread_batches_never_update_the_view() {
    for crossed_thread in [false, true] {
        let (mut subscription, sender) = subscription();
        subscription.recv().await.unwrap();
        let mut event = batch(&subscription, 41);
        let event = Arc::get_mut(&mut event).unwrap();
        if crossed_thread {
            event.thread_id = "another-thread".into();
        } else {
            event.runtime_epoch = RuntimeEpoch::new();
        }
        sender
            .send(Arc::new(LoopEventBatch {
                thread_id: event.thread_id.clone(),
                runtime_epoch: event.runtime_epoch,
                event_seq: event.event_seq,
                view: event.view.clone(),
                events: Vec::new(),
            }))
            .unwrap();
        assert!(matches!(subscription.recv().await,
            Some(ThreadSubscriptionUpdate::Notification { notification }) if matches!(notification.notification, ThreadNotification::Lagged { dropped: 0 })));
        assert!(subscription.recv().await.is_none());
    }
}

#[tokio::test]
async fn deletion_revocation_wins_over_initial_and_queued_batches() {
    let (mut first, _) = subscription();
    first.lifecycle.cancel();
    assert!(first.recv().await.is_none());
    let (mut running, sender) = subscription();
    running.recv().await.unwrap();
    sender.send(batch(&running, 41)).unwrap();
    running.lifecycle.cancel();
    assert!(running.recv().await.is_none());
}
