//! 已注册输出生产者的结构化附件收据。

use std::collections::BTreeMap;

use any_agent::thread::ToolDelivery;
use mai_protocol::{AgentId, ToolOutputArtifactInfo};
use serde::Deserialize;

use crate::{Result, RuntimeError};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactManifest {
    output_artifacts: Vec<ToolOutputArtifactInfo>,
    target_task_id: Option<String>,
}

pub(crate) struct ArtifactReceipt {
    pub(crate) target_task: Option<String>,
    delivery_call: String,
    delivery_tool: String,
    pub(crate) artifacts: Vec<ToolOutputArtifactInfo>,
}

impl ArtifactReceipt {
    /// 前台调用直接以 call ID 归属。后台 exec 的文件也可能以 SDK 原任务 ID 归属。
    pub(crate) fn authorizes(
        &self,
        request: &str,
        artifact: &ToolOutputArtifactInfo,
        exec_tasks: Option<&BTreeMap<String, String>>,
    ) -> bool {
        let covers = |call: &str, task: &str| {
            (request == call || request == task)
                && (artifact.call_id == call || artifact.call_id == task)
        };
        match self.delivery_tool.as_str() {
            "write_stdin" => self.target_task.as_ref().is_some_and(|target| {
                exec_tasks.is_some_and(|tasks| {
                    tasks.iter().any(|(task, call)| {
                        (target == task || target == call) && covers(call, task)
                    })
                })
            }),
            "exec_command" => {
                covers(&self.delivery_call, &self.delivery_call)
                    || exec_tasks.is_some_and(|tasks| {
                        tasks
                            .iter()
                            .any(|(task, call)| *call == self.delivery_call && covers(call, task))
                    })
            }
            "github_api_request" => covers(&self.delivery_call, &self.delivery_call),
            _ => false,
        }
    }

    pub(crate) fn find(
        &self,
        agent_id: AgentId,
        call_id: &str,
        artifact_id: &str,
        exec_tasks: Option<&BTreeMap<String, String>>,
    ) -> Result<Option<ToolOutputArtifactInfo>> {
        let artifact = self.artifacts.iter().find(|artifact| {
            artifact.id == artifact_id && self.authorizes(call_id, artifact, exec_tasks)
        });
        if artifact.is_some_and(|artifact| artifact.agent_id != agent_id) {
            return Err(RuntimeError::InvalidInput(
                "工具附件的 Agent 身份不一致".into(),
            ));
        }
        Ok(artifact.cloned())
    }
}

/// 从原 exec 终态读取真正归档的流。ID 在调用内区分两个流，不是 PID 或 CAS 路径。
pub(crate) fn command_artifacts(
    delivery: &ToolDelivery,
    agent_id: AgentId,
    created_at: chrono::DateTime<chrono::Utc>,
) -> impl Iterator<
    Item = (
        ToolOutputArtifactInfo,
        any_agent::context::ResourceReference,
    ),
> + '_ {
    [("stdout", "stdoutResource"), ("stderr", "stderrResource")]
        .into_iter()
        .filter_map(move |(stream, key)| {
            if delivery.tool_id != "exec" {
                return None;
            }
            let resource = delivery.output.details()?.get("command")?.get(key)?;
            let reference: any_agent::context::ResourceReference =
                serde_json::from_value(resource.clone()).ok()?;
            reference.validate().ok()?;
            if reference.byte_len() == 0 {
                return None;
            }
            Some((
                ToolOutputArtifactInfo {
                    id: stream.to_owned(),
                    agent_id,
                    call_id: delivery.call_id.clone(),
                    name: format!("{stream}.log"),
                    stream: stream.to_owned(),
                    size_bytes: reference.byte_len(),
                    created_at,
                },
                reference,
            ))
        })
}

pub(crate) fn artifact_receipt(delivery: &ToolDelivery) -> Result<Option<ArtifactReceipt>> {
    let via_stdin = match delivery.tool_id.as_str() {
        "github_api_request" | "exec_command" => false,
        "write_stdin" => true,
        _ => return Ok(None),
    };
    let Some(data) = delivery
        .output
        .data()
        .filter(|data| data.get("outputArtifacts").is_some())
    else {
        return Ok(None);
    };
    let manifest: ArtifactManifest = serde_json::from_value(data.clone())
        .map_err(|error| RuntimeError::InvalidInput(format!("工具附件收据损坏：{error}")))?;
    let target_task = if via_stdin {
        let target = manifest
            .target_task_id
            .filter(|target| !target.is_empty())
            .ok_or_else(|| RuntimeError::InvalidInput("stdin 附件收据缺少原 exec 任务".into()))?;
        Some(target)
    } else {
        None
    };
    Ok(Some(ArtifactReceipt {
        target_task,
        delivery_call: delivery.call_id.clone(),
        delivery_tool: delivery.tool_id.clone(),
        artifacts: manifest.output_artifacts,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use any_agent::{
        thread::{ToolDeliveryTarget, ToolOutcome},
        tool::ToolOutput,
    };
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn only_registered_producers_can_authorize_original_call_artifacts() {
        let agent = AgentId::new_v4();
        let artifact = ToolOutputArtifactInfo {
            id: "full-log".into(),
            agent_id: agent,
            call_id: "exec-call".into(),
            name: "stdout".into(),
            stream: "stdout".into(),
            size_bytes: 5,
            created_at: mai_protocol::now(),
        };
        let delivery = |tool: &str, call: &str, target: Option<&str>| ToolDelivery {
            target: ToolDeliveryTarget::CallResult,
            call_id: call.into(),
            tool_id: tool.into(),
            output: ToolOutput::from_data(
                json!({"outputArtifacts":[&artifact], "targetTaskId": target}),
                vec![],
            ),
            delivered_context: vec![],
            outcome: ToolOutcome::Succeeded,
            cancellation_cause: None,
        };
        let untrusted = delivery("arbitrary", "exec-call", None);
        assert!(artifact_receipt(&untrusted).unwrap().is_none());
        let exec_tasks = BTreeMap::from([("sdk-task".to_owned(), "exec-call".to_owned())]);
        let mismatched = delivery("github_api_request", "other-call", None);
        assert!(
            artifact_receipt(&mismatched)
                .unwrap()
                .unwrap()
                .find(agent, "exec-call", "full-log", Some(&exec_tasks))
                .unwrap()
                .is_none()
        );
        let stdin = delivery("write_stdin", "poll-call", Some("sdk-task"));
        let receipt = artifact_receipt(&stdin).unwrap().unwrap();
        assert_eq!(receipt.target_task.as_deref(), Some("sdk-task"));
        assert_eq!(
            receipt
                .find(agent, "exec-call", "full-log", Some(&exec_tasks))
                .unwrap()
                .unwrap()
                .id,
            artifact.id
        );
        let receipt = artifact_receipt(&stdin).unwrap().unwrap();
        assert!(
            receipt
                .find(
                    AgentId::new_v4(),
                    "exec-call",
                    "full-log",
                    Some(&exec_tasks)
                )
                .is_err()
        );
        assert!(artifact_receipt(&delivery("write_stdin", "poll-call", None)).is_err());
    }
}
