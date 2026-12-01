use std::{future::pending, sync::Arc, time::Duration};

use futures::{future::try_join_all, poll};
use pl_studio_runtime::{NativeSessionOptions, NativeSessionStart, native_text_input};
use pretty_assertions::assert_eq;
use tokio::{sync::oneshot, time::timeout};

use super::*;

async fn seed(history: &SessionHistory, id: AgentId) -> u64 {
    let thread = id.to_string();
    let session = history
        .host
        .open_session(NativeSessionOptions {
            thread_id: thread.clone(),
            root_thread_id: thread,
            directory: history.directory(id),
            start: NativeSessionStart::Fresh,
            resources: None,
        })
        .await
        .unwrap();
    session
        .thread()
        .submit_input(
            native_text_input("saved".into(), "已提交输入".into()).unwrap(),
            None,
        )
        .await
        .unwrap();
    session.flush().await.unwrap();
    let head = session.history().head().await.unwrap();
    assert!(head > 0);
    session.close().await.unwrap();
    head
}

#[tokio::test]
async fn native_close_and_concurrent_cold_readers_leave_writer_lock_available() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionHistory::open(root.path().join("sessions"), &root.path().join("calls"))
        .await
        .unwrap();
    let id = AgentId::new_v4();
    let head = seed(&history, id).await;
    let readers = try_join_all((0..8).map(|_| history.reader(id)))
        .await
        .unwrap();
    let writer = HistoryStore::open(
        history.directory(id).join("history.sqlite"),
        &id.to_string(),
        HistoryLimits::default(),
    )
    .await
    .expect("退役会话与冷读取都不会保留 writer 文件锁");
    let observed = try_join_all(readers.iter().map(|reader| reader.head()))
        .await
        .unwrap();
    assert_eq!(observed, vec![head; 8]);
    drop(readers);
    writer.close().await.unwrap();
    history.shutdown().await.unwrap();
}

#[tokio::test]
async fn retirement_waits_for_a_cancelled_request_and_keeps_other_sessions_readable() {
    let root = tempfile::tempdir().unwrap();
    let history = Arc::new(
        SessionHistory::open(root.path().join("sessions"), &root.path().join("calls"))
            .await
            .unwrap(),
    );
    let retired = AgentId::new_v4();
    let current = AgentId::new_v4();
    let retired_head = seed(&history, retired).await;
    let current_head = seed(&history, current).await;
    let (started, ready) = oneshot::channel();
    let request = {
        let history = Arc::clone(&history);
        tokio::spawn(async move {
            let reader = history.reader(retired).await.unwrap();
            started.send(reader.head().await.unwrap()).unwrap();
            pending::<()>().await;
            drop(reader);
        })
    };
    assert_eq!(ready.await.unwrap(), retired_head);

    let mut deletion = std::pin::pin!(history.delete(retired));
    assert!(poll!(deletion.as_mut()).is_pending());
    let mut late_reader = std::pin::pin!(history.reader(retired));
    assert!(poll!(late_reader.as_mut()).is_pending());
    let other = history.reader(current).await.unwrap();
    assert_eq!(other.head().await.unwrap(), current_head);

    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(10), deletion)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        late_reader.await,
        Err(RuntimeError::History(
            pl_studio_runtime::history::HistoryError::NotFound(_)
        ))
    ));
    assert_eq!(other.head().await.unwrap(), current_head);
    drop(other);
    history.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_history_open_releases_admission_and_shutdown_stops_new_queries() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionHistory::open(root.path().join("sessions"), &root.path().join("calls"))
        .await
        .unwrap();
    let id = AgentId::new_v4();
    let wrong_id = AgentId::new_v4();
    seed(&history, id).await;
    seed(&history, wrong_id).await;
    let mismatched = AgentId::new_v4();
    tokio::fs::rename(history.directory(wrong_id), history.directory(mismatched))
        .await
        .unwrap();
    assert!(history.reader(mismatched).await.is_err());
    timeout(Duration::from_secs(10), history.delete(mismatched))
        .await
        .unwrap()
        .unwrap();

    let reader = history.reader(id).await.unwrap();
    let mut shutdown = std::pin::pin!(history.shutdown());
    assert!(poll!(shutdown.as_mut()).is_pending());
    assert!(matches!(
        history.reader(id).await,
        Err(RuntimeError::ThreadNotFound(closed)) if closed == id.to_string()
    ));
    drop(reader);
    timeout(Duration::from_secs(10), shutdown)
        .await
        .unwrap()
        .unwrap();
}
