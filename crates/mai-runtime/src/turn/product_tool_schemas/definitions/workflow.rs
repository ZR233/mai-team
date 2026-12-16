use schemars::JsonSchema;
use serde::Deserialize;

pub(crate) const SAVE_TASK_PLAN_DESCRIPTION: &str = "保存或更新任务计划。每次调用都会替换上一版计划并递增版本号。\
     计划必须决策完备，确保 Executor 实施时无需再做设计拍板。\
     保存前如仍有歧义，请先调用 `request_user_input` 向用户澄清。";

pub(crate) const SUBMIT_REVIEW_RESULT_DESCRIPTION: &str =
    "为任务工作流提交结构化审查结论。仅绑定到任务的审查 Agent 可调用。";

pub(crate) const SAVE_ARTIFACT_DESCRIPTION: &str = "将文件注册为可供用户下载的交付物。\
     当你生成了报告、代码产物、导出数据或文档等可供用户在 Web 界面下载的交付文件时，请调用此工具。";

pub(crate) const READ_TOOL_ARTIFACT_DESCRIPTION: &str = "从已归档的输出附件中读取一段有界区间。\n\n\
     `callId` 必须使用 `outputArtifacts` 回执中的 `call_id`，不要传 `outputFile`、PID、路径、tool item ID 或 provider call ID。\
     `artifactId` 使用回执中的 `id`（对 `exec` 为 `stdout` 或 `stderr`）；仅 `github_api_request` 可省略 `artifactId`。\
     托管进程仍在运行时，请用 `proc.read` 读取输出流。\
     仅选择一种范围模式：`lines` 为 UTF-8 文本（起始行号从 1 开始，`limit` 最多 500）；\
     `bytes` 为 base64 字节（起始偏移从 0 开始，`limit` 最多 65536）。下一页的 offset 取返回的 nextStartLine 或 nextStartByte，末页省略该字段，立即停止读取。";

#[derive(Debug, Clone, JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveTaskPlanInput {
    /// Plan title.
    pub(crate) title: String,
    /// Full plan document in Markdown.
    pub(crate) markdown: String,
}

#[derive(Debug, Clone, JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SubmitReviewResultInput {
    /// Whether the reviewed work passed.
    pub(crate) passed: bool,
    /// Structured findings in Markdown.
    pub(crate) findings: String,
    /// Short summary of the review verdict.
    pub(crate) summary: String,
}

#[derive(Debug, Clone, JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveArtifactInput {
    /// Absolute path of the file inside the agent workspace.
    pub(crate) path: String,
    /// Display name for the artifact. Defaults to the filename from path.
    pub(crate) name: Option<String>,
}

#[derive(Debug, Clone, JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReadToolArtifactInput {
    /// Call id copied from outputArtifacts[].call_id.
    pub(crate) call_id: String,
    /// Omit for github_api_request; otherwise use the archived attachment receipt ID.
    pub(crate) artifact_id: Option<String>,
    /// Use lines for text output and bytes for binary output.
    pub(crate) range: ToolArtifactRange,
    /// 1-based first line for range=lines; 0-based first byte for range=bytes. Defaults to 1 or 0 respectively.
    pub(crate) offset: Option<u64>,
    /// Maximum lines (at most 500) or bytes (at most 65536) to return.
    #[validate(range(min = 1, max = 65536))]
    pub(crate) limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, JsonSchema, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ToolArtifactRange {
    Lines,
    Bytes,
}
