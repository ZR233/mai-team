//! mai 的会话存储句柄目录；Thread effect 的编解码和查询由 pl-core 负责。

use std::path::PathBuf;

pub(crate) use mai_sessions::SessionLease;
use mai_sessions::SessionStores;

use mai_protocol::{
    AgentId, ReviewInferenceBilling, ReviewInferenceBillingPage, ReviewInferenceStatus, TurnId,
};
use pl_core::persistence::{SessionStoreError, ThreadEffectPage, ThreadEffectQuery};
use pl_core::thread::AttemptOutcome;

/// 将产品 Agent 身份映射到由实际使用者持有的会话租约。
///
/// 驻留 Thread 与并发历史查询复用同一 writer；最后一个使用者退出后排空 writer、释放内存和
/// 数据库锁。目录本身不永久保留已完成会话，磁盘历史仍按既有保留策略管理。
#[derive(Debug)]
pub(crate) struct SessionHistory {
    stores: SessionStores,
}

impl SessionHistory {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            stores: SessionStores::new(root),
        }
    }

    /// 打开或复用某个 Agent 的 pl-core 会话存储。AgentId 是 UUID，不进入用户可控路径。
    pub(crate) async fn open(&self, agent_id: AgentId) -> Result<SessionLease, SessionStoreError> {
        self.stores.open(agent_id).await
    }

    /// 按序号倒序读取已持久化的 Thread effects。
    pub(crate) async fn effects(
        &self,
        agent_id: AgentId,
        query: ThreadEffectQuery,
    ) -> Result<ThreadEffectPage, SessionStoreError> {
        self.stores.effects(agent_id, query).await
    }

    /// 查询一个 review Turn 的模型计费事实；分页和完整性校验仍由 PL effect 查询负责。
    pub(crate) async fn billing(
        &self,
        agent_id: AgentId,
        turn_id: &TurnId,
        before_sequence: Option<u64>,
        limit: usize,
    ) -> Result<ReviewInferenceBillingPage, SessionStoreError> {
        let page = self
            .effects(
                agent_id,
                ThreadEffectQuery {
                    before_sequence,
                    limit,
                },
            )
            .await?;
        let mut records = Vec::new();
        for effect in page.effects {
            let Some(attempt) = effect.attempt else {
                continue;
            };
            if !attempt_belongs_to_input(&attempt.turn_id, turn_id) {
                continue;
            }
            let status = match &attempt.outcome {
                AttemptOutcome::Committed(_) => ReviewInferenceStatus::Committed,
                AttemptOutcome::Rejected { .. } => ReviewInferenceStatus::Rejected,
                AttemptOutcome::Cancelled { .. } => ReviewInferenceStatus::Cancelled,
                AttemptOutcome::Failed(_) => ReviewInferenceStatus::Failed,
                AttemptOutcome::Running | AttemptOutcome::Interrupted => continue,
            };
            let Some(billing) =
                pl_model::runtime::model_attempt_billing(&attempt, effect.committed_at)
                    .map_err(|error| SessionStoreError::Invalid(error.to_string()))?
            else {
                continue;
            };
            records.push(ReviewInferenceBilling {
                effect_sequence: effect.sequence,
                committed_at: effect.committed_at,
                turn_id: attempt.turn_id,
                attempt_id: attempt.attempt_id,
                status,
                billing,
            });
        }
        Ok(ReviewInferenceBillingPage {
            records,
            next_before_sequence: page.next_before_sequence,
        })
    }

    /// 产品 Agent 已删除且保留期到期后，通过 PL 的维护接口删除该会话。
    pub(crate) async fn delete(&self, agent_id: AgentId) -> Result<bool, SessionStoreError> {
        self.stores.delete(agent_id).await
    }

    /// Thread 关闭后等待该会话的空闲 writer 释放；仍有真实读取者时由最后一个租约负责。
    pub(crate) async fn close_idle(&self, agent_id: AgentId) -> Result<(), SessionStoreError> {
        self.stores.close_idle(agent_id).await
    }

    /// 停止所有已打开的持久化 writer；失败的句柄仍留在目录中以供重试。
    pub(crate) async fn shutdown(&self) -> Vec<(AgentId, std::sync::Arc<SessionStoreError>)> {
        self.stores.shutdown().await
    }
}

fn attempt_belongs_to_input(attempt_turn_id: &str, input_id: &TurnId) -> bool {
    attempt_turn_id.starts_with(&format!("input:{input_id}:"))
}

#[cfg(test)]
mod tests {
    use super::attempt_belongs_to_input;

    #[test]
    fn matches_only_the_canonical_input_turn_prefix() {
        assert!(attempt_belongs_to_input(
            "input:review-input:2",
            &"review-input".to_owned(),
        ));
        assert!(!attempt_belongs_to_input(
            "input:review-input-other:2",
            &"review-input".to_owned(),
        ));
        assert!(!attempt_belongs_to_input(
            "message:7",
            &"review-input".to_owned(),
        ));
    }
}
