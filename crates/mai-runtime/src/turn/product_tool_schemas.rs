pub(crate) mod definitions;
mod names;

#[cfg(test)]
use any_agent::ToolDefinition;

pub use names::*;

#[cfg(test)]
pub(crate) fn build_tool_specs() -> Vec<ToolDefinition> {
    crate::turn::product_tools::definitions()
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let input_schema = json_schema(request);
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
        assert!(
            input_schema
                .pointer("/properties/body/properties/comments/items/properties/line")
                .is_some()
        );
        assert!(!properties.contains_key("comments"));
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
        let input_schema = json_schema(artifact);
        let properties = input_schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties");

        assert_eq!(
            input_schema.get("required"),
            Some(&json!(["callId", "range"]))
        );
        assert_eq!(
            input_schema.pointer("/$defs/ToolArtifactRange/enum"),
            Some(&json!(["lines", "bytes"]))
        );
        assert!(properties.contains_key("offset"));
        assert!(properties.contains_key("limit"));
        assert!(properties.contains_key("artifactId"));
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
        let input_schema = json_schema(queue);
        let item_properties = input_schema
            .pointer("/$defs/QueueProjectReviewPr/properties")
            .and_then(Value::as_object)
            .expect("queue item properties");

        assert!(item_properties.contains_key("headSha"));
        assert!(!item_properties.contains_key("head_sha"));
    }

    fn json_schema(definition: &ToolDefinition) -> Value {
        let mut input = serde_json::to_value(definition.input()).expect("工具输入可序列化");
        input
            .as_object_mut()
            .expect("需要 JSON Schema 输入")
            .remove("JsonSchema")
            .expect("需要 JSON Schema 输入")
    }

    fn tool_names(tools: &[ToolDefinition]) -> Vec<&str> {
        tools.iter().map(ToolDefinition::name).collect()
    }
}
