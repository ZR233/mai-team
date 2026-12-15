//! 自动审查拥有自己的存储恢复决策。只通过 SDK 的写入收据和同代恢复命令继续执行。
use any_agent::{
    AgentHost,
    thread::{ExecutionPhase, ThreadSnapshot, cold::PersistenceState},
};
use tokio::time::{Duration, Instant};

use crate::{Result, RuntimeError};

const STALL_LIMIT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Progress {
    blocked: Option<(u64, Instant)>,
    retried: Option<u64>,
    resumed: Option<u64>,
}

#[derive(Debug, PartialEq)]
enum Action {
    Observe,
    RetryOutput,
    Resume(u64),
}

impl Progress {
    fn observe(&mut self, snapshot: &ThreadSnapshot, now: Instant) -> Action {
        let state = &snapshot.persistence;
        let blocked = state.resume_required
            || state.pressure_paused
            || snapshot.execution.as_ref().is_some_and(|exec| {
                matches!(
                    exec.phase,
                    ExecutionPhase::AwaitingStorage | ExecutionPhase::Stopping
                )
            });
        if !blocked {
            self.blocked = None;
            return Action::Observe;
        }
        if self
            .blocked
            .is_none_or(|(seq, _)| seq != state.durable_sequence)
        {
            self.blocked = Some((state.durable_sequence, now + STALL_LIMIT));
        }
        self.recovery(state)
    }

    fn recovery(&mut self, state: &PersistenceState) -> Action {
        let generation = state.fault_generation;
        if state.resume_required && state.resume_ready && self.resumed != Some(generation) {
            self.resumed = Some(generation);
            return Action::Resume(generation);
        }
        if !state.output_obligations.is_empty() && self.retried != Some(generation) {
            self.retried = Some(generation);
            return Action::RetryOutput;
        }
        Action::Observe
    }
}

impl Progress {
    async fn before_deadline<T>(&self, operation: impl Future<Output = T>) -> Result<T> {
        match self.blocked {
            Some((_, at)) => tokio::time::timeout_at(at, operation).await.map_err(|_| {
                RuntimeError::InvalidInput("审查存储或取消操作持续 60 秒未推进".into())
            }),
            None => Ok(operation.await),
        }
    }
}

pub(super) async fn monitor(handle: AgentHost) -> Result<()> {
    let mut snapshots = handle.subscribe();
    let mut progress = Progress::default();
    while let Some(snapshot) = progress.before_deadline(snapshots.next()).await? {
        let result = match progress.observe(&snapshot, Instant::now()) {
            Action::Observe => continue,
            Action::RetryOutput => {
                progress
                    .before_deadline(handle.retry_output_storage())
                    .await?
            }
            Action::Resume(generation) => {
                progress
                    .before_deadline(handle.resume_storage(generation))
                    .await?
            }
        };
        if let Err(error) = result {
            tracing::warn!(%error, "审查存储恢复未完成，等待同代持久化通知");
        }
    }
    // 发布代结束时，轮次结果仍由业务等待者从已提交记录判定。
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn repeated_snapshot_cannot_extend_storage_deadline_or_repeat_resume() {
        let mut progress = Progress::default();
        let mut snapshot = ThreadSnapshot::default();
        let now = Instant::now();
        snapshot.persistence.resume_required = true;
        snapshot.persistence.fault_generation = 7;
        assert_eq!(Action::Observe, progress.observe(&snapshot, now));
        snapshot.persistence.resume_ready = true;
        assert_eq!(Action::Resume(7), progress.observe(&snapshot, now));
        assert_eq!(
            Action::Observe,
            progress.observe(&snapshot, now + Duration::from_secs(30))
        );
        assert_eq!(Some((0, now + STALL_LIMIT)), progress.blocked);
        snapshot.persistence.durable_sequence = 1;
        progress.observe(&snapshot, now + Duration::from_secs(30));
        assert_eq!(Some((1, now + Duration::from_secs(90))), progress.blocked);
        snapshot.persistence.resume_required = false;
        progress.observe(&snapshot, now);
        assert_eq!(None, progress.blocked);
    }
}
