use super::{project_review_cycle_result_for_wait_outcome, test_wait_outcome};
use mai_protocol::{
    FailedTurnState, ProviderFailureKind, RetryDisposition, TurnFailure, TurnFailureCategory,
    TurnState,
};
use pretty_assertions::assert_eq;

#[test]
fn output_limit_continues_review_without_retrying_context_overflow() {
    for (kind, code, expected) in [
        (
            ProviderFailureKind::OutputLimit,
            "max_output_tokens",
            RetryDisposition::Retryable {
                retry_after_ms: None,
            },
        ),
        (
            ProviderFailureKind::OutputLimit,
            "length",
            RetryDisposition::Retryable {
                retry_after_ms: None,
            },
        ),
        (
            ProviderFailureKind::Capacity,
            "context_length_exceeded",
            RetryDisposition::Permanent,
        ),
    ] {
        let failure = TurnFailure {
            category: TurnFailureCategory::ProviderCapacity,
            provider_kind: Some(kind),
            code: Some(code.to_owned()),
            http_status: None,
            message: "provider stopped generation".into(),
            retry: RetryDisposition::Permanent,
        };
        let outcome = test_wait_outcome(TurnState::Failed(FailedTurnState::new(None, 1, failure)));
        let result = project_review_cycle_result_for_wait_outcome(&outcome)
            .unwrap()
            .failure
            .unwrap();
        assert_eq!(
            (result.code.as_deref(), result.retry),
            (Some(code), expected)
        );
    }
}
