use std::io::BufRead;
use std::sync::Arc;

use base64::Engine;
use mai_protocol::{AgentId, ToolOutputArtifactInfo};

use crate::turn::product_tool_schemas::definitions::{ReadToolArtifactInput, ToolArtifactRange};
use crate::{AgentRuntime, Result, RuntimeError};

const DEFAULT_MAX_LINES: usize = 200;
const MAX_LINES: usize = 500;
const DEFAULT_MAX_BYTES: usize = 12 * 1024;
const MAX_BYTES: usize = 64 * 1024;

pub(super) async fn read(
    runtime: &AgentRuntime,
    agent_id: AgentId,
    input: ReadToolArtifactInput,
) -> Result<serde_json::Value> {
    validate_range(&input)?;
    let (artifact, bytes) = runtime
        .tool_output_artifact(agent_id, input.call_id.clone(), input.artifact_id.clone())
        .await?;
    match input.range {
        ToolArtifactRange::Lines => read_lines(artifact, bytes, input).await,
        ToolArtifactRange::Bytes => read_bytes(artifact, bytes, input).await,
    }
}

fn validate_range(input: &ReadToolArtifactInput) -> Result<()> {
    match input.range {
        ToolArtifactRange::Lines => {
            if input.offset == Some(0) {
                return Err(RuntimeError::InvalidInput(
                    "read_tool_artifact line offset is 1-based".to_string(),
                ));
            }
            if input
                .limit
                .is_some_and(|value| value == 0 || value > MAX_LINES)
            {
                return Err(RuntimeError::InvalidInput(format!(
                    "read_tool_artifact line limit must be between 1 and {MAX_LINES}"
                )));
            }
        }
        ToolArtifactRange::Bytes => {
            if input
                .limit
                .is_some_and(|value| value == 0 || value > MAX_BYTES)
            {
                return Err(RuntimeError::InvalidInput(format!(
                    "read_tool_artifact byte limit must be between 1 and {MAX_BYTES}"
                )));
            }
        }
    }
    Ok(())
}

async fn read_lines(
    artifact: ToolOutputArtifactInfo,
    bytes: Arc<[u8]>,
    input: ReadToolArtifactInput,
) -> Result<serde_json::Value> {
    tokio::task::spawn_blocking(move || {
        let start_line = usize::try_from(input.offset.unwrap_or(1)).map_err(|_| {
            RuntimeError::InvalidInput("read_tool_artifact line offset is too large".to_string())
        })?;
        let max_lines = input.limit.unwrap_or(DEFAULT_MAX_LINES);
        let mut lines = bytes.as_ref().lines().skip(start_line - 1);
        let mut selected = Vec::new();
        for line in lines.by_ref().take(max_lines) {
            selected.push(line?);
        }
        let has_more = lines.next().transpose()?.is_some();
        let end_line = start_line + selected.len().saturating_sub(1);
        let text = selected.join("\n");
        Ok(serde_json::json!({
            "callId": artifact.call_id,
            "artifactId": artifact.id,
            "name": artifact.name,
            "range": "lines",
            "startLine": start_line,
            "endLine": end_line,
            "nextStartLine": has_more.then_some(end_line + 1),
            "contentHash": pl_core::context::content_hash(text.as_bytes()),
            "text": text,
        }))
    })
    .await
    .map_err(|error| RuntimeError::InvalidInput(format!("artifact reader task failed: {error}")))?
}

async fn read_bytes(
    artifact: ToolOutputArtifactInfo,
    bytes: Arc<[u8]>,
    input: ReadToolArtifactInput,
) -> Result<serde_json::Value> {
    tokio::task::spawn_blocking(move || {
        let start_byte = input.offset.unwrap_or(0);
        let max_bytes = input.limit.unwrap_or(DEFAULT_MAX_BYTES);
        let total_bytes = bytes.len() as u64;
        let start = start_byte.min(total_bytes) as usize;
        let end = start.saturating_add(max_bytes).min(bytes.len());
        let selected = &bytes[start..end];
        let end_byte = start_byte.saturating_add(selected.len() as u64);
        Ok(serde_json::json!({
            "callId": artifact.call_id,
            "artifactId": artifact.id,
            "name": artifact.name,
            "range": "bytes",
            "startByte": start_byte,
            "endByteExclusive": end_byte,
            "nextStartByte": (end_byte < total_bytes).then_some(end_byte),
            "totalBytes": total_bytes,
            "contentHash": pl_core::context::content_hash(selected),
            "base64": base64::engine::general_purpose::STANDARD.encode(selected),
        }))
    })
    .await
    .map_err(|error| RuntimeError::InvalidInput(format!("artifact reader task failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use pretty_assertions::assert_eq;
    use uuid::Uuid;

    use super::*;

    fn artifact(size_bytes: u64) -> ToolOutputArtifactInfo {
        ToolOutputArtifactInfo {
            id: "artifact-1".to_string(),
            call_id: "call-1".to_string(),
            agent_id: Uuid::nil(),
            name: "stdout".to_string(),
            stream: "stdout".to_string(),
            size_bytes,
            created_at: Utc::now(),
        }
    }

    fn input() -> ReadToolArtifactInput {
        ReadToolArtifactInput {
            call_id: "call-1".to_string(),
            artifact_id: "artifact-1".to_string(),
            range: ToolArtifactRange::Lines,
            offset: None,
            limit: None,
        }
    }

    #[tokio::test]
    async fn line_ranges_return_a_stable_continuation() {
        let bytes: Arc<[u8]> = Arc::from(&b"one\ntwo\nthree\n"[..]);
        let mut request = input();
        request.offset = Some(2);
        request.limit = Some(1);

        let value = read_lines(artifact(bytes.len() as u64), bytes, request)
            .await
            .expect("read line range");

        assert_eq!(value["text"], "two");
        assert_eq!(value["startLine"], 2);
        assert_eq!(value["endLine"], 2);
        assert_eq!(value["nextStartLine"], 3);
    }

    #[tokio::test]
    async fn byte_ranges_are_bounded_and_base64_encoded() {
        let bytes: Arc<[u8]> = Arc::from(&b"abcdef"[..]);
        let mut request = input();
        request.range = ToolArtifactRange::Bytes;
        request.offset = Some(1);
        request.limit = Some(2);

        let value = read_bytes(artifact(bytes.len() as u64), bytes, request)
            .await
            .expect("read byte range");

        assert_eq!(value["base64"], "YmM=");
        assert_eq!(value["startByte"], 1);
        assert_eq!(value["endByteExclusive"], 3);
        assert_eq!(value["nextStartByte"], 3);
    }

    #[test]
    fn legacy_ambiguous_range_fields_are_rejected_at_the_protocol_boundary() {
        let error = serde_json::from_value::<ReadToolArtifactInput>(serde_json::json!({
            "callId": "call-1",
            "artifactId": "artifact-1",
            "startLine": 1,
            "maxLines": 300,
            "startByte": 0,
            "maxBytes": 30000
        }))
        .expect_err("旧的歧义范围协议必须被删除");

        assert!(error.to_string().contains("unknown field"), "{error}");
    }

    #[test]
    fn line_range_limit_is_validated_by_the_selected_range() {
        let mut request = input();
        request.limit = Some(MAX_LINES + 1);
        let RuntimeError::InvalidInput(message) = validate_range(&request).expect_err("line limit")
        else {
            panic!("line limit must be an invalid-input error");
        };

        assert_eq!(
            message,
            format!("read_tool_artifact line limit must be between 1 and {MAX_LINES}")
        );
    }
}
