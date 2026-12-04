//! 用 SDK 原始结算和执行事实更新常驻累计用量。独立账本仍按原推理身份持久化。

use std::sync::Arc;

use any_agent::{
    AgentCommittedEvent,
    model::{InferenceAttemptOutcome, ModelUsage},
    thread::{AttemptOutcome, ThreadEffectBatch, UsageCost, UsageSummary},
    usage::{UsageOutcome, UsageSource},
};

pub(super) fn fold(summary: &mut UsageSummary, effect: &ThreadEffectBatch) {
    if effect.sequence <= summary.applied_sequence {
        return;
    }
    summary.applied_sequence = effect.sequence;
    let records = AgentCommittedEvent {
        effect: Arc::new(effect.clone()),
    }
    .billing();
    let records = match records {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(agent_id = %effect.thread_id, %error, "无法读取 SDK 用量收据");
            summary.pricing.incomplete = true;
            Vec::new()
        }
    };
    let main = effect.attempt.as_ref();
    let final_receipt = records.iter().rposition(|record| {
        record.attempt.as_ref().is_some_and(|receipt| {
            main.is_some_and(|attempt| attempt.attempt_id == receipt.core_attempt_id)
        })
    });
    for (index, record) in records.iter().enumerate() {
        summary.pricing.incomplete |= record.accounting.has_unpriced_usage();
        for cost in record.accounting.estimated_costs() {
            add_cost(
                &mut summary.pricing.estimated_costs,
                cost.currency,
                cost.amount,
            );
        }
        for cost in record.accounting.estimated_cache_savings() {
            add_cost(
                &mut summary.pricing.estimated_cache_savings,
                cost.currency,
                cost.amount,
            );
        }
        if Some(index) == final_receipt {
            continue;
        }
        let Some(attempt) = &record.attempt else {
            continue;
        };
        let usage = &record.accounting.usage;
        let usage = ModelUsage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            reasoning_tokens: usage.reasoning_tokens,
            total_tokens: usage.total_tokens,
        };
        let outcome = match attempt.outcome {
            InferenceAttemptOutcome::Succeeded => UsageOutcome::Succeeded,
            InferenceAttemptOutcome::Failed => UsageOutcome::Failed,
            InferenceAttemptOutcome::Cancelled => UsageOutcome::Cancelled,
        };
        summary.add_usage_sample(
            &usage,
            UsageSource {
                thread_id: effect.thread_id.clone(),
                call_id: record.inference_id.clone(),
                turn_id: effect
                    .auxiliary_settlements
                    .iter()
                    .find(|event| {
                        event.attempt_id == attempt.core_attempt_id
                            && event.generation == attempt.generation
                    })
                    .map_or_else(
                        || {
                            main.filter(|main| main.attempt_id == attempt.core_attempt_id)
                                .map(|main| main.turn_id.clone())
                        },
                        |event| event.turn_id.clone(),
                    ),
                effect_sequence: effect.sequence,
                observed_at: record.recorded_at,
                purpose: record.purpose.clone(),
                outcome,
            },
            false,
            None,
            Some(attempt.usage_is_terminal),
        );
    }
    let Some(attempt) = main else { return };
    summary.binding = attempt.usage_binding.clone();
    let missing = ModelUsage::default();
    let (usage, outcome) = match &attempt.outcome {
        AttemptOutcome::Running => return,
        AttemptOutcome::Interrupted => (&missing, UsageOutcome::Interrupted),
        AttemptOutcome::Committed(output) => (&output.usage, UsageOutcome::Succeeded),
        AttemptOutcome::Rejected { output, .. } => (&output.usage, UsageOutcome::Rejected),
        AttemptOutcome::Failed(error) => (error.usage.as_ref(), UsageOutcome::Failed),
        AttemptOutcome::Cancelled { result } => (
            match result {
                Ok(output) => &output.usage,
                Err(error) => error.usage.as_ref(),
            },
            UsageOutcome::Cancelled,
        ),
    };
    let receipt = final_receipt.map(|position| &records[position]);
    let terminal = receipt
        .and_then(|receipt| receipt.attempt.as_ref())
        .map(|attempt| attempt.usage_is_terminal);
    summary.add_usage_sample(
        usage,
        UsageSource {
            thread_id: effect.thread_id.clone(),
            call_id: receipt.map_or_else(
                || attempt.attempt_id.clone(),
                |receipt| receipt.inference_id.clone(),
            ),
            turn_id: Some(attempt.turn_id.clone()),
            effect_sequence: effect.sequence,
            observed_at: effect.committed_at,
            purpose: receipt.and_then(|receipt| receipt.purpose.clone()),
            outcome,
        },
        true,
        None,
        terminal,
    );
    summary.pricing.incomplete |= receipt.is_none();
}

fn add_cost(totals: &mut Vec<UsageCost>, currency: String, amount: f64) {
    match totals.iter_mut().find(|cost| cost.currency == currency) {
        Some(cost) => cost.amount += amount,
        None => totals.push(UsageCost { currency, amount }),
    }
}
