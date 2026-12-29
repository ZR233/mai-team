use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

pub(crate) const GITHUB_API_REQUEST_DESCRIPTION: &str = "通过托管 gh sidecar 调用当前 Mai 项目的 GitHub REST API。\
     可用于提交 PR Review、发送 Issue 评论、管理标签以及其他 GitHub 读写操作。\n\n\
     GET 查询参数写在 `path` 中，不传 `query`。`fields` 只接受顶层字段名数组，不接受逗号分隔字符串、嵌套路径或 jq 表达式。例如：`{\"method\":\"GET\",\"path\":\"/repos/OWNER/REPO/pulls/PR/reviews?per_page=100\",\"fields\":[\"id\",\"state\",\"commit_id\"]}`。\n\n\
     返回的 `output` 是有界文本预览，不保证是完整 JSON。先检查 `outputArtifacts`：非空时，完整响应在附件中，禁止直接 `json.decode(output)` 或把预览当原始 JSON 交给脚本。优先用分页及 `fields` 缩小响应；需要完整 JSON 时，以附件回执的 `call_id` 调用 `read_tool_artifact`、使用 `range=bytes`，按 `nextStartByte` 读取并解码 base64，完整拼接后才解析 JSON。\n\n\
     审查代理的请求面向项目基线仓库 `OWNER/REPO`。审查代理调用 GET `/search/issues`、`/search/code` 或 `/search/commits` 时，不要在 `q` 中写 `repo:`，工具会自动注入项目仓库（例如 `/search/issues?q=is%3Apr+is%3Aopen`）；词项之间使用 `+` 或 `%20` 分隔，不同检索方案请分多次请求。\
     读取 CI 注解请访问 `/repos/OWNER/REPO/check-runs/CHECK_RUN_ID/annotations`（check run ID 可从 `/repos/OWNER/REPO/commits/HEAD_SHA/check-runs` 获取）。\
     获取 CI 日志前，先从 workflow run 的任务列表或 `/repos/OWNER/REPO/actions/jobs/JOB_ID` 获取 job ID 与 `conclusion`；获取步骤日志前，从同一响应中确认步骤的 `number` 与 `steps[].conclusion`。成功的任务也可能包含被跳过的步骤，仅对实际运行过的任务和步骤请求日志。\
     Actions 日志路径包括 `/repos/OWNER/REPO/actions/jobs/JOB_ID/logs`、`/repos/OWNER/REPO/actions/jobs/JOB_ID/steps/STEP_NUMBER/logs`（纯文本），以及 `/repos/OWNER/REPO/actions/runs/RUN_ID/logs`、`/repos/OWNER/REPO/actions/runs/RUN_ID/attempts/ATTEMPT/logs`（ZIP 解包为具名文本文件）。请求日志响应时不要传 `fields`。超出预览长度的完整日志会按每次调用保存为一个输出产物，可用 `read_tool_artifact` 传入 `outputArtifacts[].call_id` 作为 `callId`、`range=lines` 并留空 `artifactId` 分段读取；下载与展开后的文本各有 64MiB 硬限制。\
     通过单次 POST `/repos/OWNER/REPO/pulls/PR/reviews` 提交最终 PR Review，在请求的 `body` 对象内嵌套 `event`、非空审查正文 `body` 与可选 `comments` 数组，例如：`{\"method\":\"POST\",\"path\":\"/repos/OWNER/REPO/pulls/PR/reviews\",\"body\":{\"event\":\"COMMENT\",\"body\":\"审查发现\",\"comments\":[]}}`。一次性提交结论与全部行内评论可避免产生 pending review。行内评论须先对照 PR diff 核实 `path`、`line` 与 `side`；无法确认 diff 行号的问题请写入审查正文。若 GitHub 因行内行号返回 HTTP 422，可发送修正后的审查。\
     凭据由服务端注入，Agent 容器内不可访问。";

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
    let example = description
        .split('`')
        .find(|part| part.starts_with(r#"{"method":"GET""#))
        .unwrap();
    let request: GithubApiRequest = serde_json::from_str(example).unwrap();
    pretty_assertions::assert_eq!(
        (request.method, request.path.as_str(), request.fields),
        (
            GithubHttpMethod::Get,
            "/repos/rcore-os/tgoskits/pulls/PR/reviews?per_page=100",
            vec!["id".to_owned(), "state".to_owned(), "commit_id".to_owned()],
        )
    );
    assert!(description.contains("\"body\":{\"event\":\"COMMENT\",\"body\":"));
    assert!(description.contains("先检查 `outputArtifacts`"));
    assert!(description.contains("禁止直接 `json.decode(output)`"));
    assert!(description.contains("完整拼接后才解析 JSON"));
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
