pub(crate) mod definitions;
mod names;

#[cfg(test)]
use pl_agent_tool::ToolDefinition;

pub use names::*;

#[cfg(test)]
pub(crate) fn build_tool_specs() -> Vec<ToolDefinition> {
    crate::turn::product_tools::definitions()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pl_agent_tool::InputFormat;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    #[test]
    fn builtin_definitions_are_product_tools_only() {
        let tools = build_tool_specs();
        let names = tool_names(&tools);

        assert_eq!(
            names,
            vec![
                TOOL_SAVE_TASK_PLAN,
                TOOL_SUBMIT_REVIEW_RESULT,
                TOOL_SAVE_ARTIFACT,
                TOOL_READ_TOOL_ARTIFACT,
                TOOL_GITHUB_API_REQUEST,
                TOOL_QUEUE_PROJECT_REVIEW_PRS,
            ]
        );
    }

    #[test]
    fn github_request_schema_covers_read_write_without_credentials() {
        let tools = build_tool_specs();
        let request = tools
            .iter()
            .find(|tool| tool.name() == TOOL_GITHUB_API_REQUEST)
            .expect("github_api_request");
        let description = request.description();
        let InputFormat::JsonSchema(input_schema) = request.input() else {
            panic!("github_api_request must be a JSON tool");
        };
        assert_eq!(
            input_schema.get("required"),
            Some(&json!(["method", "path"]))
        );
        let properties = input_schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties");
        assert_eq!(
            properties.get("body").and_then(|schema| schema.get("type")),
            Some(&json!(["object", "null"]))
        );
        assert!(description.contains("single POST"));
        assert!(description.contains("event"));
        assert!(description.contains("pending review"));
        for forbidden in ["token", "env", "cwd", "repo_path", "worktree_path"] {
            assert!(
                !properties.contains_key(forbidden),
                "github_api_request exposes forbidden field {forbidden}"
            );
        }
    }

    #[test]
    fn tool_artifact_schema_has_one_unambiguous_range_contract() {
        let tools = build_tool_specs();
        let artifact = tools
            .iter()
            .find(|tool| tool.name() == TOOL_READ_TOOL_ARTIFACT)
            .expect("read_tool_artifact");
        let description = artifact.description();
        let InputFormat::JsonSchema(input_schema) = artifact.input() else {
            panic!("read_tool_artifact must be a JSON tool");
        };
        let properties = input_schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties");

        assert_eq!(
            input_schema.get("required"),
            Some(&json!(["callId", "artifactId", "range"]))
        );
        assert_eq!(
            input_schema.pointer("/$defs/ToolArtifactRange/enum"),
            Some(&json!(["lines", "bytes"]))
        );
        assert!(properties.contains_key("offset"));
        assert!(properties.contains_key("limit"));
        for ambiguous in ["startLine", "maxLines", "startByte", "maxBytes"] {
            assert!(!properties.contains_key(ambiguous), "{ambiguous}");
        }
        for receipt_field in ["outputArtifacts", "call_id", "id"] {
            assert!(
                description.contains(receipt_field),
                "description must identify receipt field {receipt_field}"
            );
        }
        assert!(description.contains("not outputFile"));
    }

    #[test]
    fn product_tool_schemas_use_codex_camel_case_fields() {
        let tools = build_tool_specs();
        let queue = tools
            .iter()
            .find(|tool| tool.name() == TOOL_QUEUE_PROJECT_REVIEW_PRS)
            .expect("queue_project_review_prs");
        let InputFormat::JsonSchema(input_schema) = queue.input() else {
            panic!("queue_project_review_prs must be a function tool");
        };
        let item_properties = input_schema
            .pointer("/$defs/QueueProjectReviewPr/properties")
            .and_then(Value::as_object)
            .expect("queue item properties");

        assert!(item_properties.contains_key("headSha"));
        assert!(!item_properties.contains_key("head_sha"));
    }

    fn tool_names(tools: &[ToolDefinition]) -> Vec<&str> {
        tools.iter().map(ToolDefinition::name).collect()
    }
}
