use mai_protocol::{
    ProjectReviewDecision, ProjectReviewFailure, ProjectReviewFailureCategory,
    ProjectReviewOutcome, RetryDisposition,
};
use serde::Deserialize;

use super::ProjectReviewCycleResult;
use crate::{Result, RuntimeError};

#[derive(Debug, Clone, Deserialize)]
struct ProjectReviewCycleReport {
    outcome: ProjectReviewOutcome,
    #[serde(default)]
    review_event: Option<ProjectReviewDecision>,
    #[serde(default)]
    pr: Option<u64>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

pub(crate) fn parse_project_review_cycle_report(text: &str) -> Result<ProjectReviewCycleResult> {
    let value = match serde_json::from_str::<ProjectReviewCycleReport>(text) {
        Ok(value) => value,
        Err(_) => {
            let json = extract_json_object(text).ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "invalid project review final JSON: missing json object".to_string(),
                )
            })?;
            serde_json::from_str::<ProjectReviewCycleReport>(json).map_err(|err| {
                RuntimeError::InvalidInput(format!("invalid project review final JSON: {err}"))
            })?
        }
    };
    if matches!(
        value.outcome,
        ProjectReviewOutcome::ClosedWithComment | ProjectReviewOutcome::CiEvidenceIncomplete
    ) && (value.pr.is_none_or(|pr| pr == 0)
        || value.error.is_some()
        || value
            .summary
            .as_deref()
            .is_none_or(|summary| summary.trim().is_empty()))
    {
        return Err(RuntimeError::InvalidInput(
            "评论关闭和等待 CI 必须提供目标 PR、结果摘要且 error 为 null".into(),
        ));
    }
    let review_event = match (value.outcome.clone(), value.review_event) {
        (ProjectReviewOutcome::ReviewSubmitted, Some(review_event)) => Some(review_event),
        (ProjectReviewOutcome::ReviewSubmitted, None) => {
            return Err(RuntimeError::InvalidInput(
                "invalid project review final JSON: review_event is required for review_submitted"
                    .to_string(),
            ));
        }
        (
            ProjectReviewOutcome::ClosedWithComment
            | ProjectReviewOutcome::CiEvidenceIncomplete
            | ProjectReviewOutcome::NoEligiblePr
            | ProjectReviewOutcome::Failed,
            None,
        ) => None,
        (
            ProjectReviewOutcome::ClosedWithComment
            | ProjectReviewOutcome::CiEvidenceIncomplete
            | ProjectReviewOutcome::NoEligiblePr
            | ProjectReviewOutcome::Failed,
            Some(_),
        ) => {
            return Err(RuntimeError::InvalidInput(
                "invalid project review final JSON: review_event must be null unless review_submitted"
                    .to_string(),
            ));
        }
    };
    let summary = value
        .summary
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let pr_summary = value.pr.map(|pr| format!("PR #{pr}"));
    let mut error = value
        .error
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let failure = (value.outcome == ProjectReviewOutcome::Failed).then(|| ProjectReviewFailure {
        category: ProjectReviewFailureCategory::Validation,
        code: Some("reviewer_reported_failure".to_string()),
        http_status: None,
        message: error
            .clone()
            .unwrap_or_else(|| "reviewer reported failure".to_string()),
        retry: RetryDisposition::Permanent,
    });
    if error.is_none() {
        error = failure.as_ref().map(|failure| failure.message.clone());
    }
    Ok(ProjectReviewCycleResult {
        outcome: value.outcome,
        review_event,
        pr: value.pr,
        summary: summary.or(pr_summary),
        error,
        failure,
    })
}

fn extract_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in text[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let end = start + offset + ch.len_utf8();
                    return Some(&text[start..end]);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn parses_cycle_json_from_final_text() {
        let report = parse_project_review_cycle_report(
            r#"Done.
            {"outcome":"no_eligible_pr","pr":null,"summary":"Nothing to review.","error":null}"#,
        )
        .expect("parse report");
        assert_eq!(report.outcome, ProjectReviewOutcome::NoEligiblePr);
        assert_eq!(report.summary.as_deref(), Some("Nothing to review."));
        assert_eq!(report.error, None);
    }

    #[test]
    fn parses_review_submitted_events() {
        let cases = [
            ("approve", ProjectReviewDecision::Approve),
            ("request_changes", ProjectReviewDecision::RequestChanges),
            ("comment", ProjectReviewDecision::Comment),
        ];
        for (raw_event, expected_event) in cases {
            let report = parse_project_review_cycle_report(&format!(
                r#"{{"outcome":"review_submitted","review_event":"{raw_event}","pr":42,"summary":"Submitted review.","error":null}}"#
            ))
            .expect("parse submitted review");

            assert_eq!(report.outcome, ProjectReviewOutcome::ReviewSubmitted);
            assert_eq!(report.review_event, Some(expected_event));
            assert_eq!(report.pr, Some(42));
        }
    }

    #[test]
    fn review_submitted_requires_review_event() {
        let err = parse_project_review_cycle_report(
            r#"{"outcome":"review_submitted","pr":42,"summary":"Submitted review.","error":null}"#,
        )
        .expect_err("submitted review without event should be rejected");

        assert!(err.to_string().contains("review_event"));
    }

    #[test]
    fn business_failure_retains_structured_diagnostics() {
        let result = parse_project_review_cycle_report(
            r#"{"outcome":"failed","pr":42,"summary":" stopped ","error":" context mismatch "}"#,
        )
        .unwrap();
        assert_eq!(
            (
                result.outcome,
                result.review_event,
                result.pr,
                result.summary,
                result.error,
                result.failure
            ),
            (
                ProjectReviewOutcome::Failed,
                None,
                Some(42),
                Some("stopped".into()),
                Some("context mismatch".into()),
                Some(ProjectReviewFailure {
                    category: ProjectReviewFailureCategory::Validation,
                    code: Some("reviewer_reported_failure".into()),
                    http_status: None,
                    message: "context mismatch".into(),
                    retry: RetryDisposition::Permanent,
                }),
            )
        );
    }

    #[test]
    fn business_failure_without_message_has_stable_fallback() {
        for error in [
            None,
            Some(serde_json::Value::Null),
            Some(serde_json::json!("   ")),
        ] {
            let mut input = serde_json::json!({"outcome":"failed"});
            if let Some(error) = error {
                input["error"] = error;
            }
            let result = parse_project_review_cycle_report(&input.to_string()).unwrap();
            assert_eq!(
                (result.error, result.failure),
                (
                    Some("reviewer reported failure".into()),
                    Some(ProjectReviewFailure {
                        category: ProjectReviewFailureCategory::Validation,
                        code: Some("reviewer_reported_failure".into()),
                        http_status: None,
                        message: "reviewer reported failure".into(),
                        retry: RetryDisposition::Permanent,
                    }),
                )
            );
        }
    }
}

#[cfg(test)]
mod business_results {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn business_outcomes_preserve_the_reason_without_claiming_a_review() {
        for name in ["closed_with_comment", "ci_evidence_incomplete"] {
            let raw = format!(
                r#"{{"outcome":"{name}","pr":42,"summary":"说明","review_event":null,"error":null}}"#
            );
            let result =
                parse_project_review_cycle_report(&raw).expect("应识别非 Review 的业务结果");
            assert_eq!(
                (
                    name.to_string(),
                    Some(42),
                    Some("说明".to_string()),
                    None,
                    None,
                    None
                ),
                (
                    result.outcome.to_string(),
                    result.pr,
                    result.summary,
                    result.review_event,
                    result.error,
                    result.failure
                )
            );
            for invalid in [
                raw.replace(":42", ":null"),
                raw.replace(":42", ":0"),
                raw.replace("说明", " "),
                raw.replace("null", r#""approve""#),
                raw.replace(r#""error":null"#, r#""error":"出错""#),
            ] {
                assert!(
                    parse_project_review_cycle_report(&invalid).is_err(),
                    "{invalid}"
                );
            }
        }
    }
}
