use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

pub(crate) const GITHUB_API_REQUEST_DESCRIPTION: &str = "Call the current Mai project's GitHub REST API through the managed gh sidecar. \
     Use this for PR review submission, issue comments, labels, and other GitHub reads or writes. \
     Reviewer requests target the project's base repository `OWNER/REPO`. For GET `/search/issues`, `/search/code`, or `/search/commits`, include exactly one qualifier for that repository in `q`, for example `/search/issues?q=repo%3AOWNER%2FREPO+is%3Apr+is%3Aopen`. Separate terms with `+` or `%20`. \
     Read CI annotations at `/repos/OWNER/REPO/check-runs/CHECK_RUN_ID/annotations`. Obtain the check run ID from `/repos/OWNER/REPO/commits/HEAD_SHA/check-runs`. \
     GET supports JSON and GitHub Actions logs: `/repos/OWNER/REPO/actions/jobs/JOB_ID/logs` (plain text), `/actions/jobs/JOB_ID/steps/STEP_NUMBER/logs`, `/actions/runs/RUN_ID/logs` and `/actions/runs/RUN_ID/attempts/ATTEMPT/logs` (ZIP decoded as named text files). Identify the job and its conclusion from the run's job list or `/repos/OWNER/REPO/actions/jobs/JOB_ID`. A skipped job or step has no logs. Logs are not JSON; omit fields. Full logs exceeding the model preview are saved as outputArtifacts; read them with read_tool_artifact using outputArtifacts[].call_id and outputArtifacts[].id, range=lines. Download and expanded text each have a 64MiB hard limit. \
     For pull request reviews, submit the final review in one single POST to `/repos/OWNER/REPO/pulls/PR/reviews` with `event`, non-empty `body`, and optional inline comments in the `comments` array; do not create pending reviews, submit `/reviews/ID/events`, or POST inline comments to `/pulls/PR/comments`. \
     Credentials are supplied server-side and are not available to the agent container.";

pub(crate) fn github_api_request_description(owner: &str, repo: &str) -> String {
    GITHUB_API_REQUEST_DESCRIPTION
        .replace(
            "OWNER%2FREPO",
            &format!(
                "{}%2F{}",
                crate::github::github_path_segment(owner),
                crate::github::github_path_segment(repo)
            ),
        )
        .replace("OWNER/REPO", &format!("{owner}/{repo}"))
}

#[cfg(test)]
#[test]
fn github_api_request_description_uses_the_project_repository() {
    let description = github_api_request_description("rcore-os", "tgoskits");
    assert!(description.contains("/repos/rcore-os/tgoskits/actions/jobs/JOB_ID/logs"));
    assert!(
        description.contains("/search/issues?q=repo%3Arcore%2Dos%2Ftgoskits+is%3Apr+is%3Aopen")
    );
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
    /// GitHub API path beginning with `/`, optionally including a query string.
    pub(crate) path: String,
    /// Optional JSON object request body passed to gh api via stdin. Do not provide this field as a JSON-encoded string.
    #[serde(default, deserialize_with = "deserialize_optional_json_object")]
    pub(crate) body: Option<serde_json::Map<String, Value>>,
    /// Optional top-level response fields to retain. For array responses the selection is applied to each object. Error and pagination metadata are always retained.
    #[serde(default)]
    #[validate(length(max = 32))]
    pub(crate) fields: Vec<String>,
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
