use mai_protocol::{McpServerDescriptor, McpStartupStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub model_name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default)]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerStatus {
    pub server: String,
    pub status: McpStartupStatus,
    pub error: Option<String>,
    pub required: bool,
}

#[derive(Debug)]
pub(crate) struct McpServerHealth {
    pub(crate) server: McpServerDescriptor,
    pub(crate) availability: String,
    pub(crate) message: Option<String>,
    pub(crate) last_checked_at: Option<i64>,
    pub(crate) tool_count: Option<usize>,
}
