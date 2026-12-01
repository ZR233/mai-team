//! 从 PL 的正式工具结果读取附件收据；不写入或回退到旧产品 trace 表。

use mai_protocol::{AgentId, ToolOutputArtifactInfo};
use pl_core::{
    persistence::{SqliteSessionStore, ThreadEffectQuery},
    thread::ToolDelivery,
};
use serde::Deserialize;

use crate::{Result, RuntimeError};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactManifest {
    output_artifacts: Vec<ToolOutputArtifactInfo>,
}

/// 逐页查询不可变历史；只接受受信任工具的正式 payload，并校验 Agent、调用和附件身份。
pub(crate) async fn find(
    store: &SqliteSessionStore,
    agent_id: AgentId,
    call_id: &str,
    artifact_id: &str,
) -> Result<Option<ToolOutputArtifactInfo>> {
    let mut before_sequence = None;
    loop {
        let page = store
            .query_thread_effects(
                &agent_id.to_string(),
                ThreadEffectQuery {
                    before_sequence,
                    limit: 64,
                },
            )
            .await?;
        for effect in page.effects {
            for delivery in effect.deliveries.iter().rev() {
                if let Some(artifact) = receipt(delivery, agent_id, call_id, artifact_id)? {
                    return Ok(Some(artifact));
                }
            }
        }
        match page.next_before_sequence {
            Some(next) => before_sequence = Some(next),
            None => return Ok(None),
        }
    }
}

fn receipt(
    delivery: &ToolDelivery,
    agent_id: AgentId,
    call_id: &str,
    artifact_id: &str,
) -> Result<Option<ToolOutputArtifactInfo>> {
    let payload = delivery.output.payload();
    match (
        delivery.tool_id.as_str(),
        payload.format(),
        payload.version(),
    ) {
        ("github_api_request", "mai.github-api-result", 1) if delivery.call_id == call_id => {}
        // 后台命令的 write_stdin 结果仍以原始 exec call_id 标识输出文件。
        ("exec" | "write_stdin", "pl.tool.exec", 1) => {}
        _ => return Ok(None),
    }
    let manifest: ArtifactManifest = serde_json::from_str(payload.content())
        .map_err(|error| RuntimeError::InvalidInput(format!("工具附件收据损坏: {error}")))?;
    for artifact in manifest.output_artifacts {
        if artifact.id == artifact_id && artifact.call_id == call_id {
            if artifact.agent_id != agent_id {
                return Err(RuntimeError::InvalidInput(
                    "工具附件的 Agent 身份不一致".to_owned(),
                ));
            }
            return Ok(Some(artifact));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pl_core::{
        context::OpaquePayload,
        persistence::SqliteSessionOptions,
        thread::{ThreadEffectBatch, ToolDeliveryTarget, ToolOutcome},
        tool::ToolOutput,
    };
    use pretty_assertions::assert_eq;
    use std::sync::Arc;

    #[tokio::test]
    async fn native_github_and_background_command_receipts_survive_reopen_without_legacy_traces() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("history.sqlite");
        let agent = AgentId::new_v4();
        let other = AgentId::new_v4();
        let github = artifact(agent, "github-call", "github-log");
        let command = artifact(agent, "exec-call", "stdout");
        let store = SqliteSessionStore::open(SqliteSessionOptions { path: path.clone() })
            .await
            .unwrap();
        let effect = ThreadEffectBatch {
            thread_id: agent.to_string(),
            sequence: 1,
            deliveries: Arc::from([
                delivery(
                    "github_api_request",
                    "github-call",
                    "mai.github-api-result",
                    &github,
                ),
                delivery("write_stdin", "poll-call", "pl.tool.exec", &command),
            ]),
            ..Default::default()
        };
        store
            .register_resource(
                &agent.to_string(),
                "thread-commit.00000000000000000001",
                effect.encode().unwrap(),
            )
            .unwrap();
        store.flush().await.unwrap();
        store.shutdown().await.unwrap();
        let store = SqliteSessionStore::open(SqliteSessionOptions { path })
            .await
            .unwrap();
        for expected in [github, command] {
            let actual = find(&store, agent, &expected.call_id, &expected.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
        assert!(
            find(&store, other, "github-call", "github-log")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            find(&store, agent, "wrong-call", "github-log")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            find(&store, agent, "github-call", "wrong-id")
                .await
                .unwrap()
                .is_none()
        );
        store.shutdown().await.unwrap();
    }

    #[test]
    fn untrusted_outputs_and_wrong_agent_receipts_cannot_authorize_file_reads() {
        let agent = AgentId::new_v4();
        let artifact = artifact(AgentId::new_v4(), "call", "artifact");
        let untrusted = delivery("save_task_plan", "call", "application/json", &artifact);
        assert!(
            receipt(&untrusted, agent, "call", "artifact")
                .unwrap()
                .is_none()
        );
        let corrupt = delivery(
            "github_api_request",
            "call",
            "mai.github-api-result",
            &artifact,
        );
        assert!(receipt(&corrupt, agent, "call", "artifact").is_err());
    }

    fn artifact(agent_id: AgentId, call_id: &str, id: &str) -> ToolOutputArtifactInfo {
        ToolOutputArtifactInfo {
            id: id.to_owned(),
            call_id: call_id.to_owned(),
            agent_id,
            name: "evidence.txt".to_owned(),
            stream: "response".to_owned(),
            size_bytes: 100,
            created_at: mai_protocol::now(),
        }
    }

    fn delivery(
        tool: &str,
        call: &str,
        format: &str,
        artifact: &ToolOutputArtifactInfo,
    ) -> ToolDelivery {
        ToolDelivery {
            target: ToolDeliveryTarget::CallResult,
            call_id: call.to_owned(),
            tool_id: tool.to_owned(),
            output: ToolOutput::new(
                OpaquePayload::new(
                    format,
                    1,
                    serde_json::json!({"outputArtifacts": [artifact]}).to_string(),
                )
                .unwrap(),
                vec![],
            ),
            delivered_context: vec![],
            outcome: ToolOutcome::Succeeded,
        }
    }
}
