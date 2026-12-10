use mai_protocol::{ProjectReviewFailure, ProjectReviewFailureCategory};
use serde_json::{Map, Value};

use crate::{Result, RuntimeError};

const GITHUB_REVIEW_VALIDATION_FAILED_CODE: &str = "github_review_validation_failed";

pub(super) fn validate_review_comments(body: &Map<String, Value>) -> Result<()> {
    if body
        .get("comments")
        .is_some_and(|comments| !comments.is_array())
    {
        return Err(RuntimeError::InvalidInput(
            "review body.comments must be an array when present; omit it or use json.array({}) for an empty array".to_string(),
        ));
    }
    Ok(())
}

pub(super) fn github_review_validation_rejection(response: &str, diagnostic: &str) -> bool {
    let Ok(Value::Object(response)) = serde_json::from_str::<Value>(response) else {
        return false;
    };
    let Some(message) = response.get("message").and_then(Value::as_str) else {
        return false;
    };
    if message.trim().is_empty() || response.get("status").and_then(Value::as_str) != Some("422") {
        return false;
    }
    let mut has_gh_error = false;
    let mut found_422 = false;
    for line in diagnostic.lines() {
        if line.starts_with("gh: ") {
            has_gh_error = true;
        }
        if !has_gh_error {
            continue;
        }
        let Some((_, suffix)) = line.split_once("(HTTP ") else {
            continue;
        };
        let Some(status) = suffix.strip_suffix(')') else {
            return false;
        };
        if status.len() != 3 || !status.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        if status != "422" {
            return false;
        }
        found_422 = true;
    }
    found_422
}

pub(super) fn github_review_validation_failure(message: String) -> ProjectReviewFailure {
    ProjectReviewFailure {
        category: ProjectReviewFailureCategory::Github,
        code: Some(GITHUB_REVIEW_VALIDATION_FAILED_CODE.to_string()),
        http_status: Some(422),
        message,
        retry: mai_protocol::RetryDisposition::Permanent,
    }
}

#[cfg(test)]
mod tests {
    use mai_protocol::ProjectReviewFailureCategory;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::{
        GITHUB_REVIEW_VALIDATION_FAILED_CODE, github_review_validation_failure,
        github_review_validation_rejection, validate_review_comments,
    };

    #[test]
    fn comments_must_be_arrays_when_present() {
        for invalid in [json!({}), json!(null), json!("comments"), json!(7)] {
            let body = serde_json::from_value::<serde_json::Map<String, serde_json::Value>>(
                json!({"comments": invalid}),
            )
            .unwrap();
            assert!(validate_review_comments(&body).is_err());
        }
        for valid in [
            json!({}),
            json!({"comments": []}),
            json!({"comments": [{"body":"x"}]}),
        ] {
            let body = serde_json::from_value::<serde_json::Map<String, serde_json::Value>>(valid)
                .unwrap();
            assert!(validate_review_comments(&body).is_ok());
        }
    }

    #[test]
    fn structured_422_is_message_agnostic_but_status_and_diagnostic_must_agree() {
        let gh_422 =
            "gh: Validation Failed\n\nFor 'properties/comments', {} is not an array. (HTTP 422)\n";
        let invalid_comments = r#"{"message":"Invalid request.\n\nFor 'properties/comments', {} is not an array.","status":"422"}"#;
        let validation_failed = r#"{"message":"Validation Failed","errors":[{"resource":"PullRequestReview","code":"missing_field","field":"body"}],"status":"422"}"#;
        assert!(github_review_validation_rejection(invalid_comments, gh_422));
        assert!(github_review_validation_rejection(
            validation_failed,
            gh_422
        ));

        let failure = github_review_validation_failure("Validation Failed".into());
        assert_eq!(
            (
                failure.category,
                failure.code.as_deref(),
                failure.http_status,
                failure.retry,
            ),
            (
                ProjectReviewFailureCategory::Github,
                Some(GITHUB_REVIEW_VALIDATION_FAILED_CODE),
                Some(422),
                mai_protocol::RetryDisposition::Permanent,
            )
        );

        assert!(!github_review_validation_rejection(
            invalid_comments,
            "gh: Validation Failed (HTTP 500)\n"
        ));
        assert!(!github_review_validation_rejection(
            invalid_comments,
            "gh: Validation Failed\n\nFor 'properties/comments', {} is not an array. (HTTP 500)\n"
        ));
        assert!(!github_review_validation_rejection(
            r#"{"message":"Validation Failed","status":"500"}"#,
            gh_422
        ));
        assert!(!github_review_validation_rejection(
            r#"{"message":"Validation Failed","status":"422"}"#,
            "connection reset"
        ));
        assert!(!github_review_validation_rejection("not json", gh_422));
        assert!(!github_review_validation_rejection(r#"[]"#, gh_422));
        assert!(!github_review_validation_rejection(
            r#"{"message":"","status":"422"}"#,
            gh_422
        ));
        assert!(!github_review_validation_rejection(
            r#"{"message":"Validation Failed"}"#,
            gh_422
        ));
        assert!(!github_review_validation_rejection(
            invalid_comments,
            "gh: Validation Failed (HTTP 500)\nFor 'properties/comments', {} is not an array. (HTTP 422)\n"
        ));
        assert!(!github_review_validation_rejection(
            invalid_comments,
            "gh: Validation Failed (HTTP 422)\nFor 'properties/comments', {} is not an array. (HTTP 500)\n"
        ));
    }
}
