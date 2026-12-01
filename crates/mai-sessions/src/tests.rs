use super::*;
use pl_core::{
    context::OpaquePayload,
    persistence::{SqliteSessionOptions, SqliteSessionStore},
};

#[tokio::test]
async fn completed_history_query_releases_the_database_lease() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionStores::new(root.path().to_owned());
    let agent_id = AgentId::new_v4();
    history
        .effects(
            agent_id,
            ThreadEffectQuery {
                before_sequence: None,
                limit: 1,
            },
        )
        .await
        .unwrap();

    // 已完成的历史查询不能继续占用数据库的跨进程独占租约。
    let reopened = SqliteSessionStore::open(SqliteSessionOptions {
        path: root
            .path()
            .join(agent_id.to_string())
            .join("history.sqlite"),
    })
    .await
    .expect("历史查询返回后必须已经释放数据库租约");
    reopened.shutdown().await.unwrap();
    assert!(history.shutdown().await.is_empty());
}

#[tokio::test]
async fn concurrent_readers_share_one_writer_until_the_last_release() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let readers = futures::future::try_join_all((0..8).map(|_| history.open(id)))
        .await
        .unwrap();
    let options = SqliteSessionOptions {
        path: root.path().join(id.to_string()).join("history.sqlite"),
    };
    let last = readers.last().unwrap().clone();
    for reader in readers {
        reader.release().await.unwrap();
    }
    assert!(SqliteSessionStore::open(options.clone()).await.is_err());
    last.release().await.unwrap();
    let reopened = SqliteSessionStore::open(options).await.unwrap();
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_query_keeps_the_resident_writer_writable() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let writer = history.open(id).await.unwrap();
    history
        .effects(
            id,
            ThreadEffectQuery {
                before_sequence: None,
                limit: 1,
            },
        )
        .await
        .unwrap();
    writer
        .register_resource(
            &id.to_string(),
            "after-query",
            OpaquePayload::text("durable"),
        )
        .unwrap();
    writer.flush().await.unwrap();
    writer.release().await.unwrap();
    let reader = history.open(id).await.unwrap();
    assert!(
        !reader
            .replay_entries(&id.to_string(), None)
            .await
            .unwrap()
            .is_empty()
    );
    reader.release().await.unwrap();
}

#[tokio::test]
async fn corrupt_history_is_reported_and_its_reader_still_releases_the_lease() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let writer = history.open(id).await.unwrap();
    writer
        .register_resource(
            &id.to_string(),
            "thread-commit.00000000000000000001",
            pl_core::thread::ThreadEffectBatch {
                thread_id: id.to_string(),
                sequence: 1,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    writer.flush().await.unwrap();
    let path = root.path().join(id.to_string()).join("history.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    let original: String = db
        .query_row("SELECT payload_hash FROM session_entries", [], |row| {
            row.get(0)
        })
        .unwrap();
    db.execute("UPDATE session_entries SET payload_hash='corrupt-hash'", [])
        .unwrap();
    assert!(
        history
            .effects(
                id,
                ThreadEffectQuery {
                    before_sequence: None,
                    limit: 1
                }
            )
            .await
            .is_err()
    );
    db.execute("UPDATE session_entries SET payload_hash=?1", [&original])
        .unwrap();
    drop(db);
    writer.release().await.unwrap();
    let reopened = SqliteSessionStore::open(SqliteSessionOptions { path })
        .await
        .unwrap();
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn retention_delete_waits_for_the_existing_reader() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let reader = history.open(id).await.unwrap();
    reader
        .register_resource(&id.to_string(), "retained", OpaquePayload::text("history"))
        .unwrap();
    reader.flush().await.unwrap();
    let deletion = history.delete(id);
    tokio::pin!(deletion);
    assert!(futures::poll!(deletion.as_mut()).is_pending());
    reader.release().await.unwrap();
    assert!(deletion.await.unwrap());
}

#[tokio::test]
async fn cancelled_reader_hands_its_release_to_the_directory() {
    let root = tempfile::tempdir().unwrap();
    let history = Arc::new(SessionStores::new(root.path().to_owned()));
    let id = AgentId::new_v4();
    let (ready, received) = tokio::sync::oneshot::channel();
    let owner = Arc::clone(&history);
    let query = tokio::spawn(async move {
        let lease = owner.open(id).await.unwrap();
        ready.send(()).unwrap();
        std::future::pending::<()>().await;
        drop(lease);
    });
    received.await.unwrap();
    query.abort();
    assert!(query.await.unwrap_err().is_cancelled());
    history.close_idle(id).await.unwrap();
    let reopened = SqliteSessionStore::open(SqliteSessionOptions {
        path: root.path().join(id.to_string()).join("history.sqlite"),
    })
    .await
    .unwrap();
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_closes_admission_and_releases_its_directory_owners() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let reader = history.open(id).await.unwrap();
    assert!(history.shutdown().await.is_empty());
    assert!(matches!(
        history.open(id).await,
        Err(SessionStoreError::Stopped)
    ));
    reader.release().await.unwrap();
    assert!(history.shutdown().await.is_empty());
    let reopened = SqliteSessionStore::open(SqliteSessionOptions {
        path: root.path().join(id.to_string()).join("history.sqlite"),
    })
    .await
    .unwrap();
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn successive_retired_queries_release_every_database_lease_and_keep_history_files() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionStores::new(root.path().to_owned());
    for _ in 0..32 {
        let id = AgentId::new_v4();
        history
            .effects(
                id,
                ThreadEffectQuery {
                    before_sequence: None,
                    limit: 1,
                },
            )
            .await
            .unwrap();
        let path = root.path().join(id.to_string()).join("history.sqlite");
        assert!(path.is_file());
        let reopened = SqliteSessionStore::open(SqliteSessionOptions { path })
            .await
            .unwrap();
        reopened.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn failed_release_retains_the_owner_and_original_write_until_the_same_writer_recovers() {
    let root = tempfile::tempdir().unwrap();
    let history = SessionStores::new(root.path().to_owned());
    let id = AgentId::new_v4();
    let writer = history.open(id).await.unwrap();
    let options = SqliteSessionOptions {
        path: root.path().join(id.to_string()).join("history.sqlite"),
    };
    let db = rusqlite::Connection::open(&options.path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_history BEFORE INSERT ON session_entries
         BEGIN SELECT RAISE(FAIL, 'injected writer failure'); END;",
    )
    .unwrap();
    writer
        .register_resource(&id.to_string(), "retained", OpaquePayload::text("accepted"))
        .unwrap();
    assert!(writer.flush().await.is_err());
    assert!(matches!(
        writer.release().await,
        Err(SessionStoreError::MaintenanceShutdown(_))
    ));
    assert!(SqliteSessionStore::open(options.clone()).await.is_err());

    // 一个会话的失败不得持有全局目录锁，阻断其它 Agent 的历史查询。
    history
        .effects(
            AgentId::new_v4(),
            ThreadEffectQuery {
                before_sequence: None,
                limit: 1,
            },
        )
        .await
        .unwrap();
    db.execute_batch("DROP TRIGGER reject_history;").unwrap();
    drop(db);
    history.close_idle(id).await.unwrap();
    let reopened = SqliteSessionStore::open(options).await.unwrap();
    let entries = reopened
        .replay_entries(&id.to_string(), None)
        .await
        .unwrap();
    pretty_assertions::assert_eq!(
        entries
            .into_iter()
            .map(|entry| (entry.id, entry.payload))
            .collect::<Vec<_>>(),
        vec![("pl.resource.retained".to_owned(), "accepted".to_owned())],
    );
    reopened.shutdown().await.unwrap();
}
