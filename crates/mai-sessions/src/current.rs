//! SDK Current 捕获、独立落盘和同一运行代内的保存回执。

use std::{fs, io::Write, sync::Arc};

use any_agent::{AgentHost, AgentState, thread::current::RuntimeEpoch};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{
    Result, SessionStoreError,
    layout::{Paths, regular_file_exists, sync_directory},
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
            let receipt = CurrentReceipt {
                runtime_epoch: current.saved_runtime_epoch,
                revision: current.snapshot_revision,
            };
            if receipt.runtime_epoch != host.runtime_epoch()
                || demand.is_some_and(|demand| demand.revision > receipt.revision)
                || saved.is_some_and(|previous| previous.revision > receipt.revision)
            {
                return Err(SessionStoreError::Invalid(
                    "捕获的 Current 修订没有覆盖所需版本".into(),
                ));
            }
            let state = AgentState::from(current);
            let paths = writer.paths.clone();
            tokio::task::spawn_blocking(move || {
                let mut file = tempfile::Builder::new()
                    .prefix(".current-")
                    .tempfile_in(paths.agent())?;
                serde_json::to_writer(&mut file, &state)?;
                file.flush()?;
                file.as_file().sync_all()?;
                file.persist(paths.current()).map_err(|error| error.error)?;
                sync_directory(&paths.agent())
            })
            .await??;
            *saved = Some(receipt);
            Ok(receipt)
        })
        .await?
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
