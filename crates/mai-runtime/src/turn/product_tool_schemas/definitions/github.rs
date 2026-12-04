use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

pub(crate) const GITHUB_API_REQUEST_DESCRIPTION: &str = "Call the current Mai project's GitHub REST API through the managed gh sidecar. \
     Use this for PR review submission, issue comments, labels, and other GitHub reads or writes. \
     Reviewer requests target the project's base repository `OWNER/REPO`. For Reviewer GET `/search/issues`, `/search/code`, or `/search/commits`, omit `repo:` from `q`; the tool supplies the project repository. For example, `/search/issues?q=is%3Apr+is%3Aopen`. Separate terms with `+` or `%20` and use separate requests for alternative searches. \
     Read CI annotations at `/repos/OWNER/REPO/check-runs/CHECK_RUN_ID/annotations`. Obtain the check run ID from `/repos/OWNER/REPO/commits/HEAD_SHA/check-runs`. \
     Before requesting CI logs, obtain the job ID and `conclusion` from the workflow run's job list or `/repos/OWNER/REPO/actions/jobs/JOB_ID`. Before requesting step logs, find the step's `number` and `steps[].conclusion` in that same response. A successful job can contain skipped steps. Request logs only for jobs and steps that ran. \
     Actions log paths are `/repos/OWNER/REPO/actions/jobs/JOB_ID/logs`, `/repos/OWNER/REPO/actions/jobs/JOB_ID/steps/STEP_NUMBER/logs` (plain text), `/repos/OWNER/REPO/actions/runs/RUN_ID/logs` and `/repos/OWNER/REPO/actions/runs/RUN_ID/attempts/ATTEMPT/logs` (ZIP decoded as named text files). Omit `fields` for log responses. Full logs exceeding the preview are saved as one output artifact per call. Read it with read_tool_artifact using outputArtifacts[].call_id as callId and range=lines. Leave artifactId unset. Download and expanded text each have a 64MiB hard limit. \
     Submit a final pull request review in a single POST to `/repos/OWNER/REPO/pulls/PR/reviews`. Put `event`, the non-empty review text `body`, and any `comments` array inside the request's `body` object. Example: `{\"method\":\"POST\",\"path\":\"/repos/OWNER/REPO/pulls/PR/reviews\",\"body\":{\"event\":\"COMMENT\",\"body\":\"Review findings\",\"comments\":[]}}`. Submitting the decision and all inline comments together avoids creating a pending review. For inline comments, confirm the path, line and side against the PR diff. Put findings with no confirmed diff line in the review text. If GitHub rejects an inline line with HTTP 422, you can send a corrected review. \
     Credentials are supplied server-side and are not available to the agent container.";

pub(crate) fn github_api_request_description(owner: &str, repo: &str) -> String {
    GITHUB_API_REQUEST_DESCRIPTION.replace("OWNER/REPO", &format!("{owner}/{repo}"))
}

#[cfg(test)]
#[test]
fn github_api_request_description_uses_the_project_repository() {
    let description = github_api_request_description("rcore-os", "tgoskits");
    assert!(description.contains("/repos/rcore-os/tgoskits/actions/jobs/JOB_ID/logs"));
    assert!(description.contains("`steps[].conclusion`"));
    assert!(description.contains("/search/issues?q=is%3Apr+is%3Aopen"));
    assert!(description.contains("\"body\":{\"event\":\"COMMENT\",\"body\":"));
    assert!(!description.contains("OWNER"));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, JsonSchema, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum GithubHttpMethod {
    Get,
    Post,
    Patch,
    Put,
    Delete,
}

impl GithubHttpMethod {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Clone, JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GithubApiRequest {
    /// HTTP method for gh api.
    pub(crate) method: GithubHttpMethod,
    /// GitHub API path beginning with `/`. Use `/search/issues`, `/search/code`, or `/search/commits` with a `q` query for repository-scoped searches.
    pub(crate) path: String,
    /// JSON request payload object. A review nests `event`, review text `body`, and any `comments` here.
    #[schemars(schema_with = "github_request_body_schema")]
    #[serde(default, deserialize_with = "deserialize_optional_json_object")]
    pub(crate) body: Option<serde_json::Map<String, Value>>,
    /// Optional top-level response fields to retain. For array responses the selection is applied to each object. Error and pagination metadata are always retained.
    #[serde(default)]
    #[validate(length(max = 32))]
    pub(crate) fields: Vec<String>,
}

fn github_request_body_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["object", "null"],
        "properties": {
            "event": { "description": "For a PR review, use APPROVE, REQUEST_CHANGES or COMMENT." },
            "body": { "description": "For a PR review, the non-empty Markdown review text." },
            "comments": {
                "description": "Optional inline PR review comments. Omit this field if all findings are in the review text.",
                "items": {
                    "properties": {
                        "path": { "description": "Repository-relative file path as shown in the PR diff." },
                        "line": { "description": "Line number in the selected side of the PR diff." },
                        "side": { "description": "LEFT for the base side or RIGHT for the head side." },
                        "body": { "description": "The inline comment text." }
                    }
                }
            }
        },
        "additionalProperties": true
    })
}

fn deserialize_optional_json_object<'de, D>(
    deserializer: D,
) -> Result<Option<serde_json::Map<String, Value>>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        Some(Value::Object(object)) => Ok(Some(object)),
        Some(_) => Err(serde::de::Error::custom(
            "field `body` must be a JSON object or null",
        )),
        None => Ok(None),
    }
}
