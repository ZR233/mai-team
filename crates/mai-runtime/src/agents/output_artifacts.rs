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

/// 仅允许持有同一 Agent 会话并提供原调用 ID 的读取者访问新版命令附件。
pub(crate) async fn find_command(
    reader: &SessionReadLease,
    call_id: &str,
    selection: ArtifactSelection<'_>,
) -> Result<
    Option<(
        ToolOutputArtifactInfo,
        any_agent::context::ResourceReference,
    )>,
> {
    let ArtifactSelection::ById(id @ ("stdout" | "stderr")) = selection else {
        return Ok(None);
    };
    let Some(record) = reader.tool_task(call_id).await? else {
        return Ok(None);
    };
    if record.task.call_id != call_id || record.task.tool_id != "exec" {
        return Ok(None);
    }
    let Some(delivery) = record.delivery else {
        return Ok(None);
    };
    let created_at = record
        .task
        .finished_at_ms
        .and_then(|value| i64::try_from(value).ok())
        .and_then(chrono::DateTime::from_timestamp_millis)
        .unwrap_or_default();
    let result =
        crate::thread_projection::command_artifacts(&delivery, reader.agent_id(), created_at)
            .find(|(artifact, _)| artifact.call_id == call_id && artifact.id == id);
    Ok(result)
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
        thread::{
            ThreadEffectBatch, ThreadSnapshot, ToolDelivery, ToolDeliveryTarget, ToolOutcome,
            current::RuntimeEpoch, task::TaskRecord,
        },
        tool::ToolOutput,
    };
    use rusqlite::params;
    use serde_json::json;
    use std::sync::Arc;

    async fn fixture_archive(
        directory: &std::path::Path,
        agent: AgentId,
        task: TaskRecord,
        deliveries: Vec<ToolDelivery>,
    ) -> mai_sessions::SessionStores {
        let stores = mai_sessions::SessionStores::new(directory.to_owned());
        stores.open(agent).await.unwrap().close().await.unwrap();
        let db = rusqlite::Connection::open(
            directory
                .join("any-agent-v1/agents")
                .join(agent.to_string())
                .join("archive-v1.sqlite3"),
        )
        .unwrap();
        let effect = ThreadEffectBatch {
            thread_id: agent.to_string(),
            sequence: 1,
            committed_at: 1_760_000_000,
            deliveries: deliveries.clone().into(),
            tasks: Arc::from([task.clone()]),
            ..Default::default()
        };
        let state = ThreadSnapshot {
            commit_sequence: 1,
            ..Default::default()
        };
        db.execute(
            "INSERT INTO events VALUES (1,?1,1,?2,?3)",
            params![
                RuntimeEpoch::new().to_string(),
                serde_json::to_vec(&effect).unwrap(),
                serde_json::to_vec(&state).unwrap(),
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO terminal_tasks VALUES (?1,?2,?3)",
            params![task.id, task.call_id, serde_json::to_vec(&task).unwrap(),],
        )
        .unwrap();
        for delivery in deliveries {
            db.execute(
                "INSERT INTO tool_deliveries VALUES (?1,?2)",
                params![delivery.call_id, serde_json::to_vec(&delivery).unwrap(),],
            )
            .unwrap();
        }
        stores
    }

    fn completed_task(call: &str, tool: &str) -> TaskRecord {
        serde_json::from_value(json!({
            "id": format!("task:{call}"), "callId": call, "toolId": tool,
            "turnId":"review-turn", "revision":1, "status":"succeeded",
            "kind":"process", "finishedAtMs":1760000000000_u64,
        }))
        .unwrap()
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
        let deliveries = [
            ("origin", "exec_command", json!({"stdout":"start"})),
            (
                "poll",
                "write_stdin",
                json!({"targetTaskId":"task:origin","outputArtifacts":[&stdout]}),
            ),
            (
                "github",
                "github_api_request",
                json!({"outputArtifacts":[&github]}),
            ),
        ]
        .into_iter()
        .map(|(call, tool, data)| ToolDelivery {
            target: ToolDeliveryTarget::CallResult,
            call_id: call.into(),
            tool_id: tool.into(),
            output: ToolOutput::from_data(data, vec![]),
            delivered_context: vec![],
            outcome: ToolOutcome::Succeeded,
            cancellation_cause: None,
        })
        .collect();
        let store = fixture_archive(
            directory.path(),
            agent,
            completed_task("origin", "exec_command"),
            deliveries,
        )
        .await;
        let reader = store.read(agent).await.unwrap();
        let value = find(&reader, agent, "github", ArtifactSelection::OnlyGithub)
            .await
            .unwrap();
        pretty_assertions::assert_eq!(
            serde_json::to_value(value).unwrap(),
            serde_json::to_value(&github).unwrap()
        );
        drop(reader);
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

    #[tokio::test]
    async fn archived_exec_download_needs_the_original_call_and_agent() {
        let directory = tempfile::tempdir().unwrap();
        let agent = AgentId::new_v4();
        let store = crate::thread_resources::MaiResourceStore::new(directory.path().join("cas"));
        let reference = store
            .retain_bytes(Arc::from(&b"output"[..]), "application/octet-stream")
            .await
            .unwrap();
        let delivery = ToolDelivery {
            target: ToolDeliveryTarget::CallResult,
            call_id: "nested-exec".into(),
            tool_id: "exec".into(),
            output: ToolOutput::text(String::new())
                .with_details(json!({"command":{"stdoutResource": reference}})),
            delivered_context: vec![],
            outcome: ToolOutcome::Succeeded,
            cancellation_cause: None,
        };
        let stores = fixture_archive(
            directory.path(),
            agent,
            completed_task("nested-exec", "exec"),
            vec![delivery],
        )
        .await;
        let reader = stores.read(agent).await.unwrap();
        let selection = ArtifactSelection::ById("stdout");
        let (artifact, authorized) = find_command(&reader, "nested-exec", selection)
            .await
            .unwrap()
            .unwrap();
        let (path, _) = store
            .verified_resource(authorized, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        pretty_assertions::assert_eq!(
            (
                artifact.agent_id,
                artifact.call_id.as_str(),
                tokio::fs::read(path).await.unwrap()
            ),
            (agent, "nested-exec", b"output".to_vec())
        );
        assert!(
            find_command(&reader, "task:nested-exec", selection)
                .await
                .unwrap()
                .is_none()
        );
        let other_agent = stores.read(AgentId::new_v4()).await.unwrap();
        assert!(
            find_command(&other_agent, "nested-exec", selection)
                .await
                .unwrap()
                .is_none()
        );
    }
}
