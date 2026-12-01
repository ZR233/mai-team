//! 产品会话目录和 PL 的冷历史入口。

use std::path::{Path, PathBuf};

use mai_protocol::AgentId;
use pl_studio_runtime::{
    NativeSessionHost,
    history::{HistoryLimits, HistoryReader, HistoryStore},
};

use crate::{Result, RuntimeError};

pub(crate) struct SessionHistory {
    root: PathBuf,
    pub(crate) host: NativeSessionHost,
}

impl SessionHistory {
    pub(crate) async fn open(root: PathBuf, accounting: &Path) -> Result<Self> {
        let host = NativeSessionHost::open(accounting)
            .await
            .map_err(RuntimeError::SessionStore)?;
        Ok(Self { root, host })
    }

    pub(crate) fn directory(&self, agent_id: AgentId) -> PathBuf {
        self.root.join(agent_id.to_string())
    }

    pub(crate) async fn reader(&self, agent_id: AgentId) -> Result<HistoryReader> {
        Ok(HistoryStore::open_reader(
            self.directory(agent_id).join("history.sqlite"),
            &agent_id.to_string(),
            HistoryLimits::default(),
        )
        .await?)
    }

    /// 移除已经关闭且产品保留期已到期的会话目录。
    pub(crate) async fn delete(&self, agent_id: AgentId) -> Result<()> {
        match tokio::fs::remove_dir_all(self.directory(agent_id)).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
