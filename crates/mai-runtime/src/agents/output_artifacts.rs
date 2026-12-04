//! 从 SDK 已提交的工具结果校验附件下载授权。

use mai_protocol::{AgentId, ToolOutputArtifactInfo};
use mai_sessions::SessionReadLease;

use crate::{
    Result, RuntimeError,
    session_history::{EffectWindow, effects_before},
    thread_projection::artifact_receipt,
};

#[derive(Clone, Copy)]
pub(crate) enum ArtifactSelection<'a> {
    ById(&'a str),
    OnlyGithub,
}

/// `write_stdin` 的附件可由原 exec 的调用 ID 读取。目标任务必须在同一份历史中确认为该 exec 的 SDK 任务。
pub(crate) async fn find(
    reader: &SessionReadLease,
    agent_id: AgentId,
    call_id: &str,
    selection: ArtifactSelection<'_>,
) -> Result<Option<ToolOutputArtifactInfo>> {
    if reader.agent_id() != agent_id {
        return Err(RuntimeError::InvalidInput(
            "附件读取租约属于另一个 Agent".into(),
        ));
    }
    if let Some(delivery) = reader.tool_delivery(call_id).await?
        && let Some(receipt) = artifact_receipt(&delivery)?
        && receipt.target_task.is_none()
    {
        let selected_id = match selection {
            ArtifactSelection::ById(id) => Some(id),
            ArtifactSelection::OnlyGithub => match receipt.artifacts.as_slice() {
                [artifact] if delivery.tool_id == "github_api_request" => {
                    Some(artifact.id.as_str())
                }
                _ => None,
            },
        };
        if let Some(id) = selected_id
            && let Some(artifact) = receipt.find(agent_id, call_id, id, None)?
        {
            return Ok(Some(artifact));
        }
    }

    let ArtifactSelection::ById(artifact_id) = selection else {
        return Ok(None);
    };
    let mut before_sequence = None;
    let mut targets = std::collections::BTreeMap::new();
    let mut candidates = Vec::new();
    loop {
        let page = effects_before(
            reader,
            EffectWindow {
                before_sequence,
                limit: 64,
            },
        )
        .await?;
        for event in &page.effects {
            let effect = &event.effect;
            for task in effect.tasks.iter().filter(|task| {
                task.tool_id == "exec_command" && (task.call_id == call_id || task.id == call_id)
            }) {
                targets
                    .entry(event.runtime_epoch)
                    .or_insert_with(std::collections::BTreeMap::new)
                    .insert(task.id.clone(), task.call_id.clone());
            }
            for delivery in effect.deliveries.iter() {
                if delivery.tool_id == "github_api_request" && delivery.call_id != call_id {
                    continue;
                }
                if let Some(receipt) = artifact_receipt(delivery)?
                    && receipt
                        .artifacts
                        .iter()
                        .any(|artifact| artifact.id == artifact_id)
                {
                    candidates.push((event.runtime_epoch, receipt));
                }
            }
        }
        for (epoch, receipt) in &candidates {
            if let Some(artifact) =
                receipt.find(agent_id, call_id, artifact_id, targets.get(epoch))?
            {
                return Ok(Some(artifact));
            }
        }
        match page.next_before_sequence {
            Some(next) => before_sequence = Some(next),
            None => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use any_agent::{
        AgentHost, ModelStepLimit, Tool, ToolDefinition,
        context::OpaquePayload,
        model::{
            DynModelSession, ModelError, ModelRequest, ModelSession, ModelStepOutput,
            ModelToolCall, PreparedModelCall,
        },
        thread::TurnInput,
        tool::{
            ToolOutput,
            opaque::{CallContext, Registration, RuntimeTool, ToolError},
        },
    };
    use serde_json::{Value, json};
    use tokio_util::sync::CancellationToken;

    struct FixturePlan(Vec<ModelToolCall>);
    impl ModelSession for FixturePlan {
        async fn prepare(
            &mut self,
            request: ModelRequest,
        ) -> std::result::Result<PreparedModelCall, ModelError> {
            let tool_calls = std::mem::take(&mut self.0);
            Ok(PreparedModelCall::new(async move {
                Ok(ModelStepOutput {
                    attempt_id: request.attempt_id,
                    base_context_revision: request.context.revision,
                    content: vec![],
                    tool_calls,
                    turn_action: Default::default(),
                    private_context: None,
                    usage: Default::default(),
                })
            }))
        }
        async fn close(&mut self) -> std::result::Result<(), ModelError> {
            Ok(())
        }
    }

    struct FixtureOutput(ToolDefinition, Value);
    impl Tool for FixtureOutput {
        type Input = OpaquePayload;
        type Context = CallContext;
        type Output = ToolOutput;
        type Error = ToolError;
        fn definition(&self) -> &ToolDefinition {
            &self.0
        }
        async fn execute(
            &self,
            _: Self::Input,
            _: Self::Context,
        ) -> std::result::Result<ToolOutput, ToolError> {
            Ok(ToolOutput::from_data(self.1.clone(), vec![]))
        }
    }

    #[tokio::test]
    async fn committed_actions_and_stdin_downloads_keep_the_original_call_after_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let agent = AgentId::new_v4();
        let artifact = |call: &str, id: &str| ToolOutputArtifactInfo {
            id: id.into(),
            call_id: call.into(),
            agent_id: agent,
            name: "log.txt".into(),
            stream: "stdout".into(),
            size_bytes: 23,
            created_at: mai_protocol::now(),
        };
        let github = artifact("github", "actions-log");
        let stdout = artifact("task:origin", "exec-log");
        let mut calls = Vec::new();
        let mut registrations = Vec::new();
        for (call, tool, result) in [
            ("origin", "exec_command", json!({"stdout":"start"})),
            (
                "poll",
                "write_stdin",
                json!({"targetTaskId":"task:origin", "outputArtifacts":[&stdout]}),
            ),
            (
                "github",
                "github_api_request",
                json!({"outputArtifacts":[&github]}),
            ),
        ] {
            calls.push(ModelToolCall {
                call_id: call.into(),
                tool_id: tool.into(),
                arguments: OpaquePayload::new("application/json", 1, "{}").unwrap(),
                presentation_contract: None,
                rejection: None,
            });
            let definition =
                ToolDefinition::json(tool, "测试固定的输出收据", json!({"type":"object"})).unwrap();
            registrations.push(
                Registration::prepare(tool.into(), definition.clone(), false)
                    .unwrap()
                    .attach(RuntimeTool::new(FixtureOutput(definition, result)))
                    .foreground_coexisting(),
            );
        }
        let store = mai_sessions::SessionStores::new(directory.path().to_owned());
        let lease = store.open(agent).await.unwrap();
        let host = AgentHost::start_current(
            agent.to_string(),
            Some(DynModelSession::new(FixturePlan(calls))),
        )
        .unwrap();
        lease.attach(&host).await.unwrap();
        host.register_tools(registrations).await.unwrap();
        host.run_turn(TurnInput {
            turn_id: "review-turn".into(),
            attempt_prefix: "review".into(),
            content: vec![],
            max_model_steps: ModelStepLimit::Limited(1.try_into().unwrap()),
            cancellation: CancellationToken::new(),
        })
        .await
        .unwrap();
        lease.flush_history().await.unwrap();
        let reader = store.read(agent).await.unwrap();
        let value = find(&reader, agent, "github", ArtifactSelection::OnlyGithub)
            .await
            .unwrap();
        pretty_assertions::assert_eq!(
            serde_json::to_value(value).unwrap(),
            serde_json::to_value(&github).unwrap()
        );
        drop(reader);
        lease.close().await.unwrap();
        let reopened = mai_sessions::SessionStores::new(directory.path().to_owned());
        let reader = reopened.read(agent).await.unwrap();
        let value = find(&reader, agent, "github", ArtifactSelection::OnlyGithub)
            .await
            .unwrap();
        pretty_assertions::assert_eq!(
            serde_json::to_value(value).unwrap(),
            serde_json::to_value(&github).unwrap()
        );
        for (call, selection) in [
            ("origin", ArtifactSelection::OnlyGithub),
            ("poll", ArtifactSelection::OnlyGithub),
            ("github", ArtifactSelection::ById("exec-log")),
        ] {
            assert!(
                find(&reader, agent, call, selection)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        for expected in [github, stdout] {
            let value = find(
                &reader,
                agent,
                &expected.call_id,
                ArtifactSelection::ById(&expected.id),
            )
            .await
            .unwrap();
            pretty_assertions::assert_eq!(
                serde_json::to_value(value).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
        assert!(
            find(
                &reader,
                agent,
                "origin",
                ArtifactSelection::ById("exec-log")
            )
            .await
            .unwrap()
            .is_some()
        );
        assert!(
            find(&reader, agent, "poll", ArtifactSelection::ById("exec-log"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            find(
                &reader,
                AgentId::new_v4(),
                "github",
                ArtifactSelection::OnlyGithub
            )
            .await
            .is_err()
        );
    }
}
