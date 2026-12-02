//! 运行快照保留 SDK 主尝试的用量视图，所有原始结算由独立账本保存。

use any_agent::{
    model::ModelUsage,
    thread::{
        AttemptOutcome, ThreadEffectBatch, UsageSummary, model_committed_sub_attempt_billing,
    },
    usage::{UsageOutcome, UsageSource},
};

pub(super) fn fold(summary: &mut UsageSummary, effect: &ThreadEffectBatch) {
    if effect.sequence <= summary.applied_sequence {
        return;
    }
    summary.applied_sequence = effect.sequence;
    let Some(attempt) = &effect.attempt else {
        return;
    };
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
    let terminal = model_committed_sub_attempt_billing(attempt)
        .ok()
        .flatten()
        .and_then(|record| record.attempt)
        .map(|record| record.usage_is_terminal);
    summary.add_usage_sample(
        usage,
        UsageSource {
            thread_id: effect.thread_id.clone(),
            call_id: attempt.attempt_id.clone(),
            turn_id: Some(attempt.turn_id.clone()),
            effect_sequence: effect.sequence,
            observed_at: effect.committed_at,
            purpose: None,
            outcome,
        },
        true,
        None,
        terminal,
    );
    summary.pricing.incomplete = true;
}
