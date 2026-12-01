//! Review 模型请求诊断。PL 账本是请求记录与分页位置的来源。

use mai_protocol::{
    AgentId, ReviewInferenceBilling, ReviewInferenceBillingPage, ReviewInferenceStatus,
    RuntimeCostAmount, RuntimeUsageSnapshot,
};
use pl_model::completion::InferenceAttemptOutcome;
use pl_studio_runtime::{
    NativeCallLedgerQuery, NativeSessionHost,
    history::{HistoryDemand, HistoryReader},
};

use crate::{Result, RuntimeError};

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(tag = "source", content = "position", rename_all = "snake_case")]
enum BillingCursor {
    Request((i64, String)),
    Legacy(Option<String>),
}

pub(crate) struct ReviewBillingQuery<'a> {
    pub(crate) agent_id: AgentId,
    pub(crate) turn_id: &'a str,
    pub(crate) repair_turn_id: Option<&'a str>,
    pub(crate) cursor: Option<&'a str>,
    pub(crate) limit: usize,
    pub(crate) incomplete_coverage: bool,
}

pub(crate) async fn page(
    host: &NativeSessionHost,
    reader: Option<&HistoryReader>,
    query: ReviewBillingQuery<'_>,
) -> Result<ReviewInferenceBillingPage> {
    let thread_id = query.agent_id.to_string();
    let cursor = query
        .cursor
        .map(serde_json::from_str::<BillingCursor>)
        .transpose()
        .map_err(|_| RuntimeError::InvalidInput("invalid Review billing cursor".into()))?;
    let limit = query.limit.clamp(1, 256);
    let mut result = ReviewInferenceBillingPage {
        incomplete_coverage: query.incomplete_coverage,
        ..Default::default()
    };
    let legacy_cursor = match cursor {
        Some(BillingCursor::Legacy(cursor)) => cursor,
        request => {
            let before = match request {
                Some(BillingCursor::Request(position)) => Some(position),
                None => None,
                Some(BillingCursor::Legacy(_)) => unreachable!("已接收旧账单游标"),
            };
            let (records, next) = request_page(host, &thread_id, &query, before, limit).await?;
            result.records = records;
            if let Some(position) = next {
                result.next_cursor = Some(serialize_cursor(BillingCursor::Request(position))?);
            }
            None
        }
    };
    let Some(reader) = reader else {
        return Ok(result);
    };
    let remaining = limit - result.records.len();
    let read_entries = result.next_cursor.is_none() && remaining != 0;
    let max_rows = if read_entries {
        remaining as u32 + u32::from(legacy_cursor.is_none())
    } else {
        1
    };
    let legacy = reader
        .legacy_attempt_accounting_page(
            query.turn_id,
            None,
            legacy_cursor,
            HistoryDemand {
                max_rows,
                ..HistoryDemand::default()
            },
        )
        .await?;
    result.incomplete_coverage |= legacy.coverage.is_some();
    result.legacy_coverage = legacy.coverage;
    if read_entries {
        result.legacy_attempts = legacy.entries;
        if let Some(position) = legacy.next {
            result.next_cursor = Some(serialize_cursor(BillingCursor::Legacy(Some(position)))?);
        }
    } else if result.next_cursor.is_none() && legacy.next.is_some() {
        result.next_cursor = Some(serialize_cursor(BillingCursor::Legacy(legacy.next))?);
    }
    Ok(result)
}

fn serialize_cursor(cursor: BillingCursor) -> Result<String> {
    serde_json::to_string(&cursor).map_err(|error| RuntimeError::InvalidInput(error.to_string()))
}

async fn request_page(
    host: &NativeSessionHost,
    thread_id: &str,
    query: &ReviewBillingQuery<'_>,
    mut before: Option<(i64, String)>,
    limit: usize,
) -> Result<(Vec<ReviewInferenceBilling>, Option<(i64, String)>)> {
    let mut records = Vec::with_capacity(limit);
    let mut last_included = None;
    loop {
        let ledger = host
            .call_ledger(NativeCallLedgerQuery {
                thread_id,
                before: before.as_ref(),
            })
            .await
            .map_err(RuntimeError::SessionStore)?;
        if ledger.is_empty() {
            return Ok((records, None));
        }
        before = ledger.last().map(|entry| entry.position.clone());
        for entry in ledger {
            let Some(turn_id) = entry.receipt.turn_id else {
                continue;
            };
            if turn_id != query.turn_id && Some(turn_id.as_str()) != query.repair_turn_id {
                continue;
            }
            if records.len() == limit {
                return Ok((records, last_included));
            }
            let billing = entry.receipt.billing;
            let status = match billing.attempt.as_ref().map(|attempt| attempt.outcome) {
                Some(InferenceAttemptOutcome::Succeeded) => ReviewInferenceStatus::Committed,
                Some(InferenceAttemptOutcome::Cancelled) => ReviewInferenceStatus::Cancelled,
                Some(InferenceAttemptOutcome::Failed) => ReviewInferenceStatus::Failed,
                None => ReviewInferenceStatus::Unknown,
            };
            records.push(ReviewInferenceBilling {
                committed_at: entry.position.0,
                turn_id,
                attempt_id: entry.receipt.attempt_id,
                status,
                billing,
            });
            last_included = Some(entry.position);
        }
    }
}

/// 汇总同一 Review Run 的两段 PL 结算；以实际请求记录为输入，保留各自的 Turn 和币种。
pub(crate) fn include_repair_usage(usage: &mut RuntimeUsageSnapshot, repair: RuntimeUsageSnapshot) {
    usage.prompt_tokens = usage.prompt_tokens.saturating_add(repair.prompt_tokens);
    usage.completion_tokens = usage
        .completion_tokens
        .saturating_add(repair.completion_tokens);
    usage.cached_prompt_tokens = usage
        .cached_prompt_tokens
        .saturating_add(repair.cached_prompt_tokens);
    usage.cache_write_tokens = usage
        .cache_write_tokens
        .saturating_add(repair.cache_write_tokens);
    usage.cache_miss_tokens = usage
        .cache_miss_tokens
        .saturating_add(repair.cache_miss_tokens);
    usage.reasoning_tokens = usage
        .reasoning_tokens
        .saturating_add(repair.reasoning_tokens);
    usage.inference_count = usage.inference_count.saturating_add(repair.inference_count);
    usage.total_tokens = usage.total_tokens.saturating_add(repair.total_tokens);
    usage.has_incomplete_usage |= repair.has_incomplete_usage;
    usage.has_unpriced_usage |= repair.has_unpriced_usage;
    if !repair.model.is_empty() {
        usage.model = repair.model;
        usage.context_window = repair.context_window;
        usage.latest_context_tokens = repair.latest_context_tokens;
    }
    usage.updated_at = usage.updated_at.max(repair.updated_at);
    merge_costs(&mut usage.estimated_costs, repair.estimated_costs);
    merge_costs(
        &mut usage.estimated_cache_savings,
        repair.estimated_cache_savings,
    );
}

fn merge_costs(target: &mut Vec<RuntimeCostAmount>, additional: Vec<RuntimeCostAmount>) {
    for cost in additional {
        if let Some(current) = target
            .iter_mut()
            .find(|item| item.currency == cost.currency)
        {
            current.amount += cost.amount;
        } else {
            target.push(cost);
        }
    }
    target.sort_by(|left, right| left.currency.cmp(&right.currency));
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn repair_usage_preserves_actual_request_counts_and_keeps_currencies_separate() {
        let cost = |currency: &str, amount| RuntimeCostAmount {
            currency: currency.into(),
            amount,
        };
        let mut usage = RuntimeUsageSnapshot {
            inference_count: 2,
            total_tokens: 42,
            estimated_costs: vec![cost("USD", 0.25)],
            ..Default::default()
        };
        include_repair_usage(
            &mut usage,
            RuntimeUsageSnapshot {
                inference_count: 3,
                total_tokens: 19,
                estimated_costs: vec![cost("USD", 0.5), cost("EUR", 0.125)],
                has_incomplete_usage: true,
                ..Default::default()
            },
        );
        assert_eq!(
            usage,
            RuntimeUsageSnapshot {
                inference_count: 5,
                total_tokens: 61,
                estimated_costs: vec![cost("EUR", 0.125), cost("USD", 0.75)],
                has_incomplete_usage: true,
                ..Default::default()
            }
        );
    }
}
