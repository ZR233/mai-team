use std::sync::Arc;

mod submission;

use crate::shell_quote_word;
use chrono::{DateTime, Utc};
use mai_docker::{SidecarParams, project_agent_workspace_volume};
use mai_protocol::{
    GitProvider, ProjectId, ProjectReviewDecision, ProjectReviewFailure,
    ProjectReviewFailureCategory, ProjectReviewSubmissionIntent, ProjectReviewSubmissionReceipt,
    ProjectSummary, now,
};
use serde_json::Value;
use uuid::Uuid;

use crate::github::GitAccountToken;
use crate::state::AgentRecord;
use crate::turn::product_tools::{GithubApiExecution, GithubOutputKind};
use crate::{AgentRuntime, Result, RuntimeError, github, projects, redact_secret, turn};

const INVALID_INLINE_POSITION_CODE: &str = "invalid_inline_position";
const GITHUB_REVIEW_VALIDATION_FAILED_CODE: &str = "github_review_validation_failed";

fn github_receipt_execution(
    receipt: &ProjectReviewSubmissionReceipt,
) -> Result<GithubApiExecution> {
    let full_output = serde_json::to_string(receipt).map_err(|error| {
        RuntimeError::InvalidInput(format!(
            "failed to serialize GitHub review receipt: {error}"
        ))
    })?;
    Ok(GithubApiExecution::new(full_output, GithubOutputKind::Json))
}

impl AgentRuntime {
    pub(crate) async fn project_git_token(&self, project_id: ProjectId) -> Result<Option<String>> {
        Ok(self
            .project_git_token_details(project_id)
            .await?
            .map(|token| token.token))
    }

    pub(crate) async fn project_git_token_details(
        &self,
        project_id: ProjectId,
    ) -> Result<Option<GitAccountToken>> {
        let project = self.project(project_id).await?;
        let summary = project.summary.read().await.clone();
        let Some(account_id) = summary.git_account_id else {
            return Ok(None);
        };
        Ok(Some(
            self.deps.git_accounts.token_details(&account_id).await?,
        ))
    }

    pub(crate) async fn project_github_api_get(
        &self,
        account: Option<&GitAccountToken>,
        path: &str,
    ) -> Result<Value> {
        let account = account.ok_or_else(|| {
            RuntimeError::InvalidInput("project git account token is not configured".to_string())
        })?;
        self.github_get_cache
            .get(
                &self.deps.github_http,
                &self.github_api_base_url,
                account.into(),
                path,
            )
            .await
    }

    pub(crate) async fn execute_project_github_api_request(
        &self,
        agent: &AgentRecord,
        request: &turn::product_tools::GithubApiRequest,
        call: &any_agent::tool::opaque::CallContext,
    ) -> Result<GithubApiExecution> {
        let method = github::normalize_github_api_method(request.method.as_str())?;
        let path = github::normalize_github_api_get_path(&request.path)?;
        let summary = agent.summary.read().await.clone();
        let project_id = summary.project_id.ok_or_else(|| {
            RuntimeError::InvalidInput("agent is not attached to a project".to_string())
        })?;
        let project = self.project(project_id).await?;
        let project_summary = project.summary.read().await.clone();
        let path = projects::review::resolve_project_reviewer_github_api_path(
            &method,
            path,
            summary.role.as_ref(),
            &project_summary.owner,
            &project_summary.repo,
        )?;
        let account = self
            .project_git_token_details(project_id)
            .await?
            .ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "project git account token is not configured".to_string(),
                )
            })?;
        let token = &account.token;
        let review_context = if summary.role == Some(mai_protocol::AgentRole::Reviewer) {
            Some(agent.review_context.read().await.clone().ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "reviewer GitHub API request is missing its review context snapshot"
                        .to_string(),
                )
            })?)
        } else {
            None
        };
        let workspace_volume =
            project_agent_workspace_volume(&project_id.to_string(), &summary.id.to_string());
        let mut env = vec![("GH_TOKEN".to_string(), token.clone())];
        let sidecar_name = format!("mai-tool-gh-api-{}-{}", summary.id, Uuid::new_v4());
        let mut body = projects::review::project_review_github_api_body_with_model_footer(
            &method,
            &path,
            request.body.clone().map(serde_json::Value::Object),
            summary.role.as_ref(),
            &summary.model,
        )?;
        let mut submission = None;
        if let Some(submitted_pr) = projects::review::project_review_submission_pr(&method, &path) {
            let context = review_context.as_ref().ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "only a prepared reviewer may submit a project review".to_string(),
                )
            })?;
            if submitted_pr != context.target.pr {
                return Err(RuntimeError::InvalidInput(format!(
                    "reviewer may submit only its prepared PR #{}",
                    context.target.pr
                )));
            }
            let detail_path = format!(
                "/repos/{}/{}/pulls/{}",
                github::github_path_segment(&project_summary.owner),
                github::github_path_segment(&project_summary.repo),
                context.target.pr
            );
            let detail = self
                .project_github_api_get(Some(&account), &detail_path)
                .await?;
            let current_head = detail
                .get("head")
                .and_then(|head| head.get("sha"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|sha| !sha.is_empty())
                .ok_or_else(|| {
                    RuntimeError::InvalidInput(format!(
                        "GitHub pull request #{} response is missing head SHA",
                        context.target.pr
                    ))
                })?;
            if current_head != context.target.head_sha {
                context.mark_target_stale();
                return Err(RuntimeError::InvalidInput(format!(
                    "{} for PR #{}: prepared {}, current {}",
                    projects::review::REVIEW_TARGET_HEAD_CHANGED,
                    context.target.pr,
                    context.target.head_sha,
                    current_head
                )));
            }
            let body_object = body
                .as_mut()
                .and_then(Value::as_object_mut)
                .ok_or_else(|| {
                    RuntimeError::InvalidInput(
                        "review submission body must be a JSON object".to_string(),
                    )
                })?;
            validate_review_comments(body_object)?;
            body_object.insert(
                "commit_id".to_string(),
                Value::String(context.target.head_sha.clone()),
            );
            append_review_job_marker(body_object, context.run_id)?;
            let intent =
                review_submission_intent(context.run_id, &context.target.head_sha, body_object)?;
            let caller = self
                .review_submission_caller(project_id, summary.id, context.run_id, call)
                .await?;
            submission = Some((caller, intent));
            tracing::info!(
                project_id = %project_id,
                run_id = %context.run_id,
                pr = context.target.pr,
                base_sha = %context.project_revision.base_sha,
                head_sha = %context.target.head_sha,
                "verified project review target before GitHub submission"
            );
        }
        if method == "GET" {
            return super::github_read::execute(
                &self.github_get_cache,
                &self.deps.github_http,
                &self.github_api_base_url,
                (&account).into(),
                &path,
                &request.fields,
            )
            .await;
        }
        let command = if let Some(body) = &body {
            let body = serde_json::to_string(body).map_err(|err| {
                RuntimeError::InvalidInput(format!("invalid GitHub API JSON body: {err}"))
            })?;
            env.push(("MAI_GH_API_BODY".to_string(), body));
            format!(
                "printf '%s' \"$MAI_GH_API_BODY\" | gh api --method {} --input - {}",
                shell_quote_word(&method),
                shell_quote_word(&path)
            )
        } else {
            format!(
                "gh api --method {} {}",
                shell_quote_word(&method),
                shell_quote_word(&path)
            )
        };
        let send = async {
            self.deps
                .docker
                .run_sidecar_shell_env(&SidecarParams {
                    name: &sidecar_name,
                    image: &self.sidecar_image,
                    command: &command,
                    args: &[],
                    cwd: Some(projects::workspace::AGENT_WORKSPACE_REPO_PATH),
                    env: &env,
                    workspace_volume: Some(&workspace_volume),
                    mounts: &[],
                    timeout_secs: Some(120),
                })
                .await
                .map_err(RuntimeError::from)
        };
        if let Some((caller, intent)) = submission {
            let account = &account;
            let project_summary = &project_summary;
            return submission::dispatch_review_submission(
                &self.deps.store,
                caller,
                intent,
                token,
                || !self.is_review_shutdown_requested(),
                send,
                |pending| async move {
                    self.reconcile_project_review_submission(account, project_summary, &pending)
                        .await
                },
            )
            .await;
        }
        let output = send.await?;
        if output.status != 0 {
            let message = redact_secret(&format!("{}{}", output.stdout, output.stderr), token);
            return Err(RuntimeError::InvalidInput(format!(
                "GitHub API {method} {path} failed: {message}"
            )));
        }
        Ok(GithubApiExecution::new(
            output.stdout,
            GithubOutputKind::Json,
        ))
    }

    pub(crate) async fn reconcile_project_review_submission(
        &self,
        account: &GitAccountToken,
        project: &ProjectSummary,
        intent: &ProjectReviewSubmissionIntent,
    ) -> Result<Option<ProjectReviewSubmissionReceipt>> {
        let job = self
            .deps
            .store
            .load_project_review_job(project.id, intent.job_id)
            .await?
            .ok_or_else(|| {
                RuntimeError::InvalidInput(format!(
                    "project review job {} is missing during reconciliation",
                    intent.job_id
                ))
            })?;
        submission::reconcile_review_receipt(&self.deps.store, intent, |page| async move {
            let path = format!(
                "/repos/{}/{}/pulls/{}/reviews?per_page=100&page={page}",
                github::github_path_segment(&project.owner),
                github::github_path_segment(&project.repo),
                job.pr
            );
            self.project_github_api_get(Some(account), &path).await
        })
        .await
    }
}

impl projects::review::eligibility::ProjectReviewEligibilityOps for Arc<AgentRuntime> {
    async fn project_summary(&self, project_id: ProjectId) -> Result<ProjectSummary> {
        let project = AgentRuntime::project(self.as_ref(), project_id).await?;
        Ok(project.summary.read().await.clone())
    }

    async fn project_review_identity(
        &self,
        project_id: ProjectId,
    ) -> Result<projects::review::selector::ProjectReviewIdentity> {
        let project = AgentRuntime::project(self.as_ref(), project_id).await?;
        let summary = project.summary.read().await.clone();
        let account_id = summary.git_account_id.ok_or_else(|| {
            RuntimeError::InvalidInput("project git account is not configured".to_string())
        })?;
        let account = self.deps.git_accounts.summary(&account_id).await?;
        let user_id = match account.provider {
            GitProvider::Github => {
                let token = self.project_git_token_details(project_id).await?;
                let value = self.project_github_api_get(token.as_ref(), "/user").await?;
                value.get("id").and_then(Value::as_u64).ok_or_else(|| {
                    RuntimeError::InvalidInput(
                        "GitHub /user response missing durable user ID".to_string(),
                    )
                })?
            }
            GitProvider::GithubAppRelay => self
                .deps
                .github_backend
                .github_app_settings()
                .await?
                .bot_user_id
                .ok_or_else(|| {
                    RuntimeError::InvalidInput(
                        "GitHub App bot user ID is not configured; refresh the verified identity"
                            .to_string(),
                    )
                })?,
        };
        Ok(projects::review::selector::ProjectReviewIdentity { user_id })
    }

    async fn github_api_get_json(&self, project_id: ProjectId, path: String) -> Result<Value> {
        let token = self.project_git_token_details(project_id).await?;
        self.project_github_api_get(token.as_ref(), &path).await
    }
}

fn append_review_job_marker(body: &mut serde_json::Map<String, Value>, job_id: Uuid) -> Result<()> {
    let review_body = body
        .get_mut("body")
        .and_then(|value| value.as_str())
        .ok_or_else(|| {
            RuntimeError::InvalidInput(
                "review submission body must contain a text body".to_string(),
            )
        })?
        .to_string();
    let marker = review_job_marker(job_id);
    if !review_body.contains(&marker) {
        body.insert(
            "body".to_string(),
            Value::String(format!("{}\n\n{marker}", review_body.trim_end())),
        );
    }
    Ok(())
}

fn review_job_marker(job_id: Uuid) -> String {
    format!("<!-- mai-review-job:{job_id} -->")
}

fn validate_review_comments(body: &serde_json::Map<String, Value>) -> Result<()> {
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

fn github_review_comments_rejection(response: &str, diagnostic: &str) -> bool {
    let Ok(response) = serde_json::from_str::<Value>(response) else {
        return false;
    };
    let status = response.get("status").and_then(Value::as_str);
    let message = response.get("message").and_then(Value::as_str);
    let exact_message = "Invalid request.\n\nFor 'properties/comments', {} is not an array.";
    status == Some("422")
        && message == Some(exact_message)
        && diagnostic.lines().any(|line| {
            line == "gh: Invalid request."
                || line == ""
                || line == "gh: For 'properties/comments', {} is not an array. (HTTP 422)"
        })
        && diagnostic.contains("gh: Invalid request.")
        && diagnostic.contains("For 'properties/comments', {} is not an array. (HTTP 422)")
}

fn github_review_validation_failure(message: String) -> ProjectReviewFailure {
    ProjectReviewFailure {
        category: ProjectReviewFailureCategory::Github,
        code: Some(GITHUB_REVIEW_VALIDATION_FAILED_CODE.to_string()),
        http_status: Some(422),
        message,
        retry: mai_protocol::RetryDisposition::Permanent,
    }
}

fn github_inline_position_is_invalid(response: &str, diagnostic: &str) -> bool {
    if !diagnostic
        .lines()
        .any(|line| line.starts_with("gh: ") && line.ends_with("(HTTP 422)"))
    {
        return false;
    }
    let Ok(response) = serde_json::from_str::<Value>(response) else {
        return false;
    };
    response
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| {
            errors.iter().any(|error| {
                error
                    .as_str()
                    .or_else(|| error.get("message").and_then(Value::as_str))
                    .is_some_and(|message| {
                        message.eq_ignore_ascii_case("Line could not be resolved")
                    })
            })
        })
}

fn invalid_inline_position_failure(message: String) -> ProjectReviewFailure {
    ProjectReviewFailure {
        category: ProjectReviewFailureCategory::Github,
        code: Some(INVALID_INLINE_POSITION_CODE.to_string()),
        http_status: Some(422),
        message,
        retry: mai_protocol::RetryDisposition::Permanent,
    }
}

fn review_submission_intent(
    job_id: Uuid,
    head_sha: &str,
    body: &serde_json::Map<String, Value>,
) -> Result<ProjectReviewSubmissionIntent> {
    let event = match body.get("event").and_then(Value::as_str) {
        Some("APPROVE") => ProjectReviewDecision::Approve,
        Some("REQUEST_CHANGES") => ProjectReviewDecision::RequestChanges,
        Some("COMMENT") => ProjectReviewDecision::Comment,
        Some(event) => {
            return Err(RuntimeError::InvalidInput(format!(
                "unsupported review event `{event}`"
            )));
        }
        None => {
            return Err(RuntimeError::InvalidInput(
                "review submission is missing event".to_string(),
            ));
        }
    };
    let review_body = body.get("body").and_then(Value::as_str).unwrap_or_default();
    let comment_count = body
        .get("comments")
        .and_then(Value::as_array)
        .map_or(0, |comments| comments.len() as u64);
    Ok(ProjectReviewSubmissionIntent {
        job_id,
        head_sha: head_sha.to_string(),
        event,
        body_hash: any_agent::context::content_hash(review_body.as_bytes()),
        comment_count,
        created_at: now(),
    })
}

fn review_submission_receipt_from_response(
    intent: &ProjectReviewSubmissionIntent,
    response: &str,
) -> Result<ProjectReviewSubmissionReceipt> {
    let value = serde_json::from_str::<Value>(response).map_err(|error| {
        RuntimeError::InvalidInput(format!(
            "GitHub review submission returned invalid JSON: {error}"
        ))
    })?;
    review_submission_receipt_from_value(intent, &value)
}

fn review_submission_receipt_from_value(
    intent: &ProjectReviewSubmissionIntent,
    value: &Value,
) -> Result<ProjectReviewSubmissionReceipt> {
    let github_review_id = value.get("id").and_then(Value::as_u64).ok_or_else(|| {
        RuntimeError::InvalidInput(
            "GitHub review submission response is missing review id".to_string(),
        )
    })?;
    let head_sha = value
        .get("commit_id")
        .and_then(Value::as_str)
        .unwrap_or(&intent.head_sha)
        .to_string();
    if head_sha != intent.head_sha {
        return Err(RuntimeError::InvalidInput(format!(
            "GitHub review receipt head `{head_sha}` does not match intended head `{}`",
            intent.head_sha
        )));
    }
    let submitted_at = value
        .get("submitted_at")
        .and_then(Value::as_str)
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(now);
    Ok(ProjectReviewSubmissionReceipt {
        github_review_id,
        event: intent.event.clone(),
        head_sha,
        html_url: value
            .get("html_url")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        submitted_at,
    })
}

pub(super) fn select_github_fields(value: Value, requested: &[String]) -> Value {
    if requested.is_empty() {
        return value;
    }
    const ALWAYS_RETAINED: [&str; 9] = [
        "message",
        "documentation_url",
        "status",
        "url",
        "total_count",
        "incomplete_results",
        "has_next_page",
        "next",
        "last",
    ];
    let requested = requested
        .iter()
        .map(|field| field.trim())
        .filter(|field| !field.is_empty())
        .take(32)
        .collect::<std::collections::BTreeSet<_>>();
    let select_object = |map: serde_json::Map<String, Value>| {
        Value::Object(
            map.into_iter()
                .filter(|(key, _)| {
                    requested.contains(key.as_str()) || ALWAYS_RETAINED.contains(&key.as_str())
                })
                .collect(),
        )
    };
    match value {
        Value::Object(map) => select_object(map),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| match item {
                    Value::Object(map) => select_object(map),
                    Value::Array(_)
                    | Value::String(_)
                    | Value::Number(_)
                    | Value::Bool(_)
                    | Value::Null => item,
                })
                .collect(),
        ),
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => value,
    }
}

#[cfg(test)]
mod tests {
    use mai_protocol::{ProjectReviewFailure, ProjectReviewFailureCategory};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::{
        GITHUB_REVIEW_VALIDATION_FAILED_CODE, INVALID_INLINE_POSITION_CODE,
        github_inline_position_is_invalid, github_review_comments_rejection,
        github_review_validation_failure, invalid_inline_position_failure, select_github_fields,
        validate_review_comments,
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
    fn review_comments_rejection_requires_matching_structured_github_422() {
        let response = r#"{"message":"Invalid request.\n\nFor 'properties/comments', {} is not an array.","documentation_url":"https://docs.github.com/rest/pulls/reviews#create-a-review-for-a-pull-request","status":"422"}"#;
        let diagnostic =
            "gh: Invalid request.\n\nFor 'properties/comments', {} is not an array. (HTTP 422)\n";
        assert!(github_review_comments_rejection(response, diagnostic));
        let failure = github_review_validation_failure("reject".into());
        assert_eq!(
            failure.code.as_deref(),
            Some(GITHUB_REVIEW_VALIDATION_FAILED_CODE)
        );
        assert_eq!(failure.http_status, Some(422));
        assert!(!github_review_comments_rejection(
            response,
            "connection reset"
        ));
        assert!(!github_review_comments_rejection(
            r#"{"message":"Invalid request.\n\nFor 'properties/comments', {} is not an array.","status":"4220"}"#,
            diagnostic
        ));
        assert!(!github_review_comments_rejection(
            r#"{"message":"something properties/comments is not an array","status":"422"}"#,
            diagnostic
        ));
    }

    #[test]
    fn github_field_projection_keeps_requested_and_protocol_metadata() {
        let projected = select_github_fields(
            json!({
                "total_count": 2,
                "check_runs": [{"name": "test", "status": "completed"}],
                "large_unused": [1, 2, 3],
            }),
            &["check_runs".to_string()],
        );

        assert_eq!(
            projected,
            json!({
                "total_count": 2,
                "check_runs": [{"name": "test", "status": "completed"}],
            })
        );
    }

    #[test]
    fn invalid_inline_rejection_requires_a_github_422_response() {
        let failure = invalid_inline_position_failure("Line could not be resolved".to_string());
        assert_eq!(
            failure,
            ProjectReviewFailure {
                category: ProjectReviewFailureCategory::Github,
                code: Some(INVALID_INLINE_POSITION_CODE.to_string()),
                http_status: Some(422),
                message: "Line could not be resolved".to_string(),
                retry: mai_protocol::RetryDisposition::Permanent,
            }
        );

        let response = r#"{"message":"Unprocessable Entity","errors":["Line could not be resolved"],"status":"422"}"#;
        assert!(github_inline_position_is_invalid(
            response,
            "gh: Unprocessable Entity (HTTP 422)\n"
        ));
        assert!(github_inline_position_is_invalid(
            r#"{"message":"Validation Failed","errors":[{"message":"Line could not be resolved"}]}"#,
            "gh: Validation Failed (HTTP 422)\n"
        ));
        assert!(!github_inline_position_is_invalid(
            response,
            "gh: connection reset"
        ));
        assert!(!github_inline_position_is_invalid(
            r#"{"message":"Line could not be resolved"}"#,
            "gh: Unprocessable Entity (HTTP 422)\n"
        ));
    }
}
