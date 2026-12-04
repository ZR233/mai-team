//! SDK Current 捕获、独立落盘和同一运行代内的保存回执。

use std::{fs, io::Write, sync::Arc};

use any_agent::{
    AgentHost, AgentState,
    thread::{
        cold::ColdStoreError,
        current::{ProcessObservationSave, RuntimeEpoch, ThreadCurrent},
    },
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{
    Result, SessionStoreError,
    layout::{Paths, regular_file_exists, sync_directory},
    sink::cold_error,
};

/// SDK 运行代及其已经持久化的逻辑快照修订。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentReceipt {
    pub runtime_epoch: RuntimeEpoch,
    pub revision: u64,
}

#[derive(Debug)]
pub(super) struct CurrentWriter {
    pub paths: Paths,
    pub receipt: Mutex<Option<CurrentReceipt>>,
    pub stopped: CancellationToken,
    pub stop_retries: CancellationToken,
}

impl CurrentWriter {
    pub fn load(paths: &Paths) -> Result<Option<AgentState>> {
        let path = paths.current();
        if !regular_file_exists(&path)? {
            return Ok(None);
        }
        Ok(Some(AgentState::from_json(
            &fs::read(path)?,
            &paths.id.to_string(),
        )?))
    }

    pub async fn save(
        self: &Arc<Self>,
        host: AgentHost,
        demand: Option<CurrentReceipt>,
    ) -> Result<CurrentReceipt> {
        let writer = Arc::clone(self);
        // 请求取消不释放写序列化锁，也不让旧快照覆盖后续写入。
        tokio::spawn(async move {
            let mut saved = writer.receipt.lock().await;
            if writer.stopped.is_cancelled() {
                return Err(SessionStoreError::Inactive);
            }
            if let Some(demand) = demand {
                if demand.runtime_epoch != host.runtime_epoch() {
                    return Err(SessionStoreError::Invalid(
                        "Current 保存请求的运行代不匹配".into(),
                    ));
                }
                if let Some(receipt) = *saved
                    && receipt.runtime_epoch == demand.runtime_epoch
                    && receipt.revision >= demand.revision
                {
                    return Ok(receipt);
                }
            }
            let current = host.capture_current(CancellationToken::new()).await?;
            if current.saved_runtime_epoch != host.runtime_epoch()
                || demand.is_some_and(|demand| demand.revision > current.snapshot_revision)
            {
                return Err(SessionStoreError::Invalid(
                    "捕获的 Current 修订没有覆盖所需版本".into(),
                ));
            }
            let receipt = writer.persist(current, *saved, SaveKind::Snapshot).await?;
            *saved = Some(receipt);
            Ok(receipt)
        })
        .await?
    }

    /// 独立于调用者等候任务的生命周期完成已封存的观察，并在释放写锁前报告给 SDK。
    pub async fn save_observation(
        self: &Arc<Self>,
        host: AgentHost,
        observation: ProcessObservationSave,
    ) -> std::result::Result<(), Arc<ColdStoreError>> {
        let writer = Arc::clone(self);
        tokio::spawn(async move {
            let mut saved = writer.receipt.lock().await;
            let result: Result<()> = async {
                if writer.stopped.is_cancelled() {
                    return Err(SessionStoreError::Inactive);
                }
                let mut current = host.capture_current(CancellationToken::new()).await?;
                current.apply_process_observation_save(&observation)?;
                if !host
                    .admit_process_observation_save(observation.clone())
                    .await?
                {
                    return Err(SessionStoreError::Invalid("进程观察已撤回".into()));
                }
                *saved = Some(
                    writer
                        .persist(current, *saved, SaveKind::Observation)
                        .await?,
                );
                Ok(())
            }
            .await;
            let result = result.map_err(|error| Arc::new(cold_error(error)));
            host.finish_process_observation_save(observation, result.clone())
                .await
                .map_err(|error| Arc::new(cold_error(error)))?;
            result
        })
        .await
        .map_err(|error| Arc::new(cold_error(error)))?
    }

    async fn persist(
        &self,
        current: ThreadCurrent,
        previous: Option<CurrentReceipt>,
        kind: SaveKind,
    ) -> Result<CurrentReceipt> {
        let receipt = CurrentReceipt {
            runtime_epoch: current.saved_runtime_epoch,
            revision: current.snapshot_revision,
        };
        if previous.is_some_and(|previous| {
            previous.runtime_epoch != receipt.runtime_epoch || previous.revision > receipt.revision
        }) {
            return Err(SessionStoreError::Invalid(
                "Current 修订倒退或运行代变更".into(),
            ));
        }
        let confirm = kind == SaveKind::Observation
            || current
                .last_process_observation_revision()
                .is_some_and(|revision| previous.is_none_or(|saved| saved.revision < revision));
        let paths = self.paths.clone();
        let directory = paths.agent();
        tokio::task::spawn_blocking(move || {
            let bytes = serde_json::to_vec(&AgentState::from(current))?;
            let mut file = tempfile::Builder::new()
                .prefix(".current-")
                .tempfile_in(paths.agent())?;
            file.write_all(&bytes)?;
            file.as_file().sync_all()?;
            // 如果原子替换已返回成功，目录同步失败不能当作“旧内容仍在”。
            file.persist(paths.current()).map_err(|error| error.error)?;
            Ok::<_, SessionStoreError>(())
        })
        .await??;

        confirm_directory(receipt, &self.stop_retries, if confirm { 4 } else { 1 }, || {
            let directory = directory.clone();
            async move { tokio::task::spawn_blocking(move || sync_directory(&directory)).await? }
        }).await?;
        Ok(receipt)
    }

    pub fn follow(
        self: &Arc<Self>,
        host: AgentHost,
        stop: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let writer = Arc::clone(self);
        let mut dirty = host.subscribe_current_dirty();
        tokio::spawn(async move {
            loop {
                let revision = *dirty.borrow_and_update();
                let result = writer
                    .save(
                        host.clone(),
                        Some(CurrentReceipt {
                            runtime_epoch: host.runtime_epoch(),
                            revision,
                        }),
                    )
                    .await;
                if let Err(error) = result {
                    tracing::warn!(agent_id = %writer.paths.id, %error, "Current 保存失败，保留原 owner 重试");
                    tokio::select! {
                        () = stop.cancelled() => break,
                        () = tokio::time::sleep(std::time::Duration::from_millis(500)) => continue,
                    }
                }
                tokio::select! {
                    () = stop.cancelled() => break,
                    result = dirty.changed() => if result.is_err() { break; },
                }
            }
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveKind {
    Snapshot,
    Observation,
}

// 首次同步始终执行，关停只跳过后续重试。阻塞 I/O 只负责一次系统调用；
// 不在阻塞线程内睡眠，也不在替换后把调用者取消当作已保存。
async fn confirm_directory<F: std::future::Future<Output = Result<()>>>(
    receipt: CurrentReceipt,
    stop: &CancellationToken,
    attempts: usize,
    mut sync: impl FnMut() -> F,
) -> Result<()> {
    let mut remaining = attempts;
    loop {
        let source = match sync().await {
            Ok(()) => return Ok(()),
            Err(SessionStoreError::Io(error)) => error,
            Err(error) => std::io::Error::other(error),
        };
        remaining -= 1;
        let unresolved = || SessionStoreError::CurrentDurabilityUnconfirmed {
            runtime_epoch: receipt.runtime_epoch,
            revision: receipt.revision,
            source,
        };
        if remaining == 0 {
            return Err(unresolved());
        }
        tokio::select! {
            biased;
            () = stop.cancelled() => return Err(unresolved()),
            () = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn replaced_current_reports_durability_failure_on_exhaustion_and_shutdown() {
        let receipt = CurrentReceipt {
            runtime_epoch: RuntimeEpoch::new(),
            revision: 23,
        };
        for (shutdown, expected) in [(false, 3), (true, 1)] {
            let stop = CancellationToken::new();
            let mut attempted = 0;
            let result = confirm_directory(receipt, &stop, 3, || {
                attempted += 1;
                if shutdown {
                    // 原子替换在确认前已经发生；关停发生在第一次目录同步失败时。
                    stop.cancel();
                }
                std::future::ready(Err(std::io::Error::other(
                    "injected directory fsync failure",
                )
                .into()))
            })
            .await;
            let SessionStoreError::CurrentDurabilityUnconfirmed {
                runtime_epoch,
                revision,
                source,
            } = result.unwrap_err()
            else {
                panic!("未确认的替换不能报告成功或未写入")
            };
            assert_eq!(
                (attempted, runtime_epoch, revision, source.to_string()),
                (
                    expected,
                    receipt.runtime_epoch,
                    23,
                    "injected directory fsync failure".into()
                )
            );
        }
    }
}
