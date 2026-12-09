//! 产品会话的只读窗口与计费关联。

use std::{path::PathBuf, sync::Arc};

use any_agent::model::InferenceAttemptOutcome;

mod billing_projection;
use billing_projection::project_billing;
use mai_protocol::{
    AgentId, ReviewInferenceBilling, ReviewInferenceBillingPage, ReviewInferenceStatus,
};
use mai_sessions::{
    BillingBefore, BillingBeforeTurn, BillingEntry, HistoryEffect, HistoryQuery,
    SessionStoreError, SessionStores,
};
pub(crate) use mai_sessions::{SessionLease, SessionReadLease};

use crate::{Result as RuntimeResult, agent_registry::ResidentAgent};

#[derive(Debug)]
pub(crate) struct SessionHistory {
    stores: SessionStores,
}

#[derive(Clone, Copy)]
pub(crate) struct EffectWindow {
    pub(crate) before_sequence: Option<u64>,
    pub(crate) limit: usize,
}

pub(crate) struct EffectPage {
    pub(crate) effects: Vec<HistoryEffect>,
    pub(crate) next_before_sequence: Option<u64>,
}

impl SessionHistory {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            stores: SessionStores::new(root),
        }
    }

    pub(crate) async fn open(&self, id: AgentId) -> Result<SessionLease, SessionStoreError> {
        self.stores.open(id).await
    }

    /// 只打开已存在的会话。取消等控制面操作不得为不存在的会话创建目录。
    pub(crate) async fn open_existing(
        &self,
        id: AgentId,
    ) -> Result<Option<SessionLease>, SessionStoreError> {
        self.stores.open_existing(id).await
    }

    pub(crate) async fn read(&self, id: AgentId) -> Result<SessionReadLease, SessionStoreError> {
        self.stores.read(id).await
    }

    /// 按受理输入分页；账本通过其轮次关联读取 SDK 结算，不以 SDK Turn ID 作查询键。
    pub(crate) async fn billing_for_input(
        &self,
        id: AgentId,
        input_id: &str,
        before_sequence: Option<u64>,
        limit: usize,
    ) -> Result<ReviewInferenceBillingPage, SessionStoreError> {
        let limit = limit.clamp(1, 1000);
        let entries = self
            .stores
            .billing_before(BillingBefore {
                agent_id: id,
                input_id: input_id.to_owned(),
                before: before_sequence,
                limit: limit + 1,
            })
            .await?;
        project_billing_entries(entries, limit)
    }

    /// 按 SDK 轮次精确分页：续跑轮没有受理输入，仍读取该轮自己的账本。
    pub(crate) async fn billing_for_turn(
        &self,
        id: AgentId,
        turn_id: &str,
        before_sequence: Option<u64>,
        limit: usize,
    ) -> Result<ReviewInferenceBillingPage, SessionStoreError> {
        let limit = limit.clamp(1, 1000);
        let entries = self
            .stores
            .billing_before_turn(BillingBeforeTurn {
                agent_id: id,
                turn_id: turn_id.to_owned(),
                before: before_sequence,
                limit: limit + 1,
            })
            .await?;
        project_billing_entries(entries, limit)
    }

    pub(crate) async fn delete(&self, id: AgentId) -> Result<bool, SessionStoreError> {
        self.stores.delete(id).await
    }

    pub(crate) async fn close_idle(&self, id: AgentId) -> Result<(), SessionStoreError> {
        self.stores.close(id).await
    }

    pub(crate) async fn shutdown(&self) -> Vec<(AgentId, Arc<SessionStoreError>)> {
        self.stores.shutdown().await
    }
}

fn project_billing_entries(
    entries: Vec<BillingEntry>,
    limit: usize,
) -> Result<ReviewInferenceBillingPage, SessionStoreError> {
        let next_before_sequence = (entries.len() > limit).then(|| entries[limit - 1].cursor);
        let mut records = Vec::new();
        for entry in entries.into_iter().take(limit) {
            let turn_id = entry
                .turn_id
                .ok_or_else(|| SessionStoreError::Invalid("已关联输入的结算缺少原轮次".into()))?;
            let source = entry.record;
            let attempt_id = source
                .attempt
                .as_ref()
                .map(|attempt| attempt.core_attempt_id.clone())
                .unwrap_or_default();
            let billing = project_billing(&source)?;
            let status = match source.attempt.as_ref().map(|attempt| attempt.outcome) {
                Some(InferenceAttemptOutcome::Failed) => ReviewInferenceStatus::Failed,
                Some(InferenceAttemptOutcome::Cancelled) => ReviewInferenceStatus::Cancelled,
                Some(InferenceAttemptOutcome::Succeeded) | None => ReviewInferenceStatus::Committed,
            };
            records.push(ReviewInferenceBilling {
                effect_sequence: entry.cursor,
                committed_at: source.recorded_at,
                turn_id,
                attempt_id,
                status,
                billing,
            });
        }
        Ok(ReviewInferenceBillingPage {
            records,
            next_before_sequence,
        })
    }

/// 从同一读租约查询指定游标之前的提交，保持原生事件的运行代和原始序号。
pub(crate) async fn effects_before(
    reader: &SessionReadLease,
    window: EffectWindow,
) -> Result<EffectPage, SessionStoreError> {
    let watermark = reader.durable_through().await?;
    let end = window
        .before_sequence
        .map_or(watermark, |before| watermark.min(before.saturating_sub(1)));
    let limit = window.limit.clamp(1, 1000);
    let start = end.saturating_sub(limit as u64);
    let mut effects = reader
        .history_effects(HistoryQuery {
            after: start,
            through: Some(end),
            limit,
        })
        .await?
        .events;
    effects.reverse();
    let next_before_sequence = effects
        .last()
        .map(|effect| effect.cursor)
        .filter(|cursor| *cursor > 1);
    Ok(EffectPage {
        effects,
        next_before_sequence,
    })
}

/// 排空同一个已取得的运行代。会话读 API 可以在冷态直接读取。
pub(crate) async fn flush_resident_history(resident: &ResidentAgent) -> RuntimeResult<()> {
    if let Some(storage) = &resident.storage {
        match storage.flush_history().await {
            Err(SessionStoreError::Inactive)
                if resident.handle.snapshot().lifecycle
                    == any_agent::thread::ThreadLifecycle::Closed => {}
            result => result?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use mai_protocol::InferenceTiming;

    #[test]
    fn billing_projects_sdk_timing_and_preserves_unknown_usage() {
        let source = serde_json::from_value(json!({
            "inferenceId": "original",
            "accountId": "account",
            "accountDisplayName": "Account",
            "modelId": "model",
            "timing": {"firstOutputSource": "unobserved", "responseMillis": 345},
            "accounting": {"usage": {"outputTokens": 17}, "costs": {"standard": {"value": {"kind": "unknown", "reason": "missingPrice"}}, "actual": {"value": {"kind": "unknown", "reason": "missingPrice"}}}},
            "recordedAt": 42
        }))
        .unwrap();
        let result = project_billing(&source).unwrap();

        assert_eq!(
            (result.inference_id, result.timing, result.accounting.usage),
            (
                "original".to_owned(),
                Some(InferenceTiming {
                    ttft_millis: None,
                    decode_millis: None,
                    total_millis: 345
                }),
                mai_protocol::InferenceUsageReport {
                    output_tokens: Some(17),
                    ..Default::default()
                },
            ),
        );
    }
}
