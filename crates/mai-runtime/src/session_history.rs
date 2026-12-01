//! 产品会话目录和 PL 的冷历史入口。

mod access;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use mai_protocol::AgentId;
use pl_studio_runtime::{
    NativeSessionHost,
    history::{HistoryLimits, HistoryStore},
};

use crate::{Result, RuntimeError};

use access::HistoryAccess;
pub(crate) use access::HistoryReadLease;

pub(crate) struct SessionHistory {
    root: PathBuf,
    pub(crate) host: NativeSessionHost,
    access: HistoryAccess,
}

impl SessionHistory {
    pub(crate) async fn open(root: PathBuf, accounting: &Path) -> Result<Self> {
        let host = NativeSessionHost::open(accounting)
            .await
            .map_err(RuntimeError::SessionStore)?;
        Ok(Self {
            root,
            host,
            access: HistoryAccess::default(),
        })
    }

    pub(crate) fn directory(&self, agent_id: AgentId) -> PathBuf {
        self.root.join(agent_id.to_string())
    }

    pub(crate) async fn reader(&self, agent_id: AgentId) -> Result<HistoryReadLease> {
        let (gate, pending) = self.access.admit(agent_id)?;
        let guard = gate.read_owned().await;
        let path = self.directory(agent_id).join("history.sqlite");
        // 打开连接期间若请求取消，仍由打开任务持有读取准入并收尾。
        tokio::spawn(async move {
            let reader =
                HistoryStore::open_reader(path, &agent_id.to_string(), HistoryLimits::default())
                    .await?;
            Ok(HistoryReadLease::new(reader, guard, pending))
        })
        .await
        .map_err(|error| RuntimeError::SessionStore(error.into()))?
    }

    /// 移除已经关闭且产品保留期已到期的会话目录。
    pub(crate) async fn delete(&self, agent_id: AgentId) -> Result<()> {
        let (gate, pending) = self.access.admit(agent_id)?;
        let guard = gate.write_owned().await;
        let directory = self.directory(agent_id);
        // Tokio 可能已把删除交给阻塞线程。取消调用方时，仍等到实际删除结束才放行后来者。
        tokio::spawn(async move {
            let _locked = (guard, pending);
            match tokio::fs::remove_dir_all(directory).await {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        })
        .await
        .map_err(|error| RuntimeError::SessionStore(error.into()))?
    }

    pub(crate) async fn shutdown(&self) -> Result<()> {
        self.access.close().await;
        self.host.close().await.map_err(RuntimeError::SessionStore)
    }
}
