//! PL 会话 writer 的共享租约与释放责任；不持有 Review 业务或产品数据库。

mod directory;
mod lease;

use std::{path::PathBuf, sync::Arc};

use directory::SessionDirectory;
use mai_protocol::AgentId;
use pl_core::persistence::{SessionStoreError, ThreadEffectPage, ThreadEffectQuery};

pub use lease::SessionLease;

/// 同一会话的写入者与读取者共享一个 owner，最后一个使用者退出后排空并释放。
///
/// 目录只保留活动或关闭失败的 owner，磁盘历史继续由明确的保留策略管理。
#[derive(Debug)]
pub struct SessionStores {
    directory: Arc<SessionDirectory>,
}

impl SessionStores {
    /// 选择独立会话数据库的根目录，不提前打开任何会话。
    pub fn new(root: PathBuf) -> Self {
        Self {
            directory: Arc::new(SessionDirectory::new(root)),
        }
    }

    /// 获取或共享会话租约；不同 Agent 的打开、查询和关闭不持有同一把 I/O 锁。
    ///
    /// 打开过程归独立任务所有，请求取消后仍完成并释放无人接收的租约。
    pub async fn open(&self, agent_id: AgentId) -> Result<SessionLease, SessionStoreError> {
        let directory = Arc::clone(&self.directory);
        tokio::spawn(async move { directory.acquire(agent_id).await })
            .await
            .map_err(|_| SessionStoreError::Panicked)?
    }

    /// 读取一页 PL 校验的历史事实，并在返回前完成该读取者的释放责任。
    pub async fn effects(
        &self,
        agent_id: AgentId,
        query: ThreadEffectQuery,
    ) -> Result<ThreadEffectPage, SessionStoreError> {
        let session = self.open(agent_id).await?;
        let result = session
            .query_thread_effects(&agent_id.to_string(), query)
            .await;
        session.release().await?;
        result
    }

    /// 等待已有使用者退出，再通过 PL 维护接口删除已到保留期的会话。
    pub async fn delete(&self, agent_id: AgentId) -> Result<bool, SessionStoreError> {
        self.directory.delete(agent_id).await
    }

    /// 等待空闲会话排空；仍有实际使用者时，释放责任由最后一个租约接续。
    pub async fn close_idle(&self, agent_id: AgentId) -> Result<(), SessionStoreError> {
        self.directory.close_idle(agent_id).await
    }

    /// 关闭新准入并排空所有 writer；失败 owner 保留，可对同一目录重试。
    pub async fn shutdown(&self) -> Vec<(AgentId, Arc<SessionStoreError>)> {
        self.directory.shutdown().await
    }
}

#[cfg(test)]
mod tests;
