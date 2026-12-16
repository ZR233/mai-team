use super::{CancellationToken, FakeWorkerOps, Uuid};
use crate::projects::review::job_heartbeat::run_project_review_job_heartbeat;
use tokio::time::{Duration, Instant};

#[tokio::test(start_paused = true)]
async fn busy_heartbeat_uses_confirmed_lease_without_renewing_it_locally() {
    let project_id = Uuid::new_v4();
    let mut ops = FakeWorkerOps::new(project_id);
    let (probe, mut calls) = tokio::sync::mpsc::unbounded_channel();
    ops.heartbeat_probe = Some(probe);
    let attempt = CancellationToken::new();
    let start = Instant::now();
    let worker = tokio::spawn(run_project_review_job_heartbeat(
        ops,
        project_id,
        Uuid::new_v4(),
        Some(chrono::Utc::now() + chrono::TimeDelta::seconds(60)),
        "owner".to_owned(),
        CancellationToken::new(),
        attempt.clone(),
    ));
    for _ in 0..3 {
        calls.recv().await.expect("仍有足够租期，应继续尝试续租");
    }
    assert!(!attempt.is_cancelled());
    tokio::time::timeout(Duration::from_secs(60), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(attempt.is_cancelled());
    assert!(start.elapsed() < Duration::from_secs(60));
}
