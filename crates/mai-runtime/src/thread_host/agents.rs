//! 产品协作 host：冻结声明与 Profile，执行时核对真实调用方及产品父子关系。
//!
//! PL 作者负责参数解码、消息身份和 native 收据编码。产品仅提供创建、投递、中断和关闭语义；
//! host 持有 Runtime 的弱引用，避免工具目录与驻留 Thread 形成所有权环。

use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
};

use mai_protocol::{AgentProfile, AgentRole, AgentSummary};
use pl_core::{
    context::{AgentMessageKind, ContextContent, OpaquePayload},
    thread::inbox::ThreadMessage,
    tool::opaque::Registration,
};
use pl_protocol::{AgentThreadIdentity, AgentWorkspaceMode, NewThreadModelRoute};
use pl_tool::collaboration::{
    control::{
        AgentCallContext, AgentCloseOutcome, AgentInterruptResult, AgentSendResult,
        AgentSpawnResult, ControlError, SpawnReceipt,
    },
    thread::{AgentCloseOptions, AgentControlHost, AgentMessage, AgentSpawn, AgentSpawnProfile},
};
use uuid::Uuid;

use crate::{
    AgentRuntime, Result, RuntimeError,
    runtime_agent_collaboration::SpawnChildRequest,
    turn::tool_sets::{ThreadCollaborationTools, collaboration_registrations},
};

use super::child_workspace_assignment;

#[derive(Debug)]
struct FrozenChildProfile {
    profile: AgentProfile,
    role: AgentRole,
}

/// 一个 Thread 独占的产品协作 host；调用方与可派发 Profile 都来自装配时的产品事实。
pub(crate) struct MaiAgentControlHost {
    runtime: Weak<AgentRuntime>,
    caller: Uuid,
    container_id: String,
    profile: AgentProfile,
    children: BTreeMap<String, FrozenChildProfile>,
}

impl std::fmt::Debug for MaiAgentControlHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MaiAgentControlHost")
            .field("caller", &self.caller)
            .field("profile", &self.profile.id)
            .finish_non_exhaustive()
    }
}

impl MaiAgentControlHost {
    async fn caller(
        &self,
        context: &AgentCallContext,
    ) -> std::result::Result<Arc<AgentRuntime>, ControlError> {
        if context.caller.as_str() != self.caller.to_string() {
            return Err(ControlError::Missing(context.caller.to_string()));
        }
        if context.cancellation.is_cancelled() {
            return Err(ControlError::service(
                pl_core::thread::ThreadError::Cancelled,
            ));
        }
        let runtime = self.runtime.upgrade().ok_or(ControlError::Closed)?;
        let agent = runtime
            .agent(self.caller)
            .await
            .map_err(ControlError::service)?;
        let summary = agent.summary.read().await;
        if summary.review_run_id.is_some()
            || summary.profile_id.as_deref() != Some(self.profile.id.as_str())
        {
            return Err(invalid("协作调用方的产品身份已改变"));
        }
        drop(summary);
        let profile = runtime
            .collaboration_caller_profile(self.caller)
            .await
            .map_err(ControlError::service)?;
        if profile.hash != self.profile.hash {
            return Err(invalid("协作 Profile 已改变，需要重新装配工具"));
        }
        Ok(runtime)
    }
}

/// 按真实产品能力裁剪的注册集合；Review 不会构造此集合。
pub(crate) struct MaiThreadCollaboration {
    host: Arc<MaiAgentControlHost>,
    caller: AgentThreadIdentity,
    profiles: Vec<AgentSpawnProfile>,
}

impl MaiThreadCollaboration {
    pub(crate) async fn new(
        runtime: &Arc<AgentRuntime>,
        summary: &AgentSummary,
        thread_id: &str,
        container_id: String,
    ) -> Result<Self> {
        if summary.review_run_id.is_some() || summary.id.to_string() != thread_id {
            return Err(RuntimeError::InvalidInput(
                "协作装配与产品 Thread 身份不匹配".into(),
            ));
        }
        let profile = runtime.collaboration_caller_profile(summary.id).await?;
        let view = runtime.deps.agent_profiles.list();
        if !view.errors.is_empty() {
            return Err(RuntimeError::InvalidInput(
                "产品 Profile 目录包含无效条目".into(),
            ));
        }
        if !view
            .profiles
            .iter()
            .any(|row| row.id == profile.id && row.enabled && row.hash == profile.hash)
        {
            return Err(RuntimeError::InvalidInput(
                "调用方 Profile 在冻结期间发生变化".into(),
            ));
        }
        let mut children = BTreeMap::new();
        let mut profiles = Vec::new();
        if profile.capabilities.spawn_agents {
            for listed in view.profiles.into_iter().filter(|row| row.enabled) {
                let (selected, role) = runtime.resolve_collaboration_profile(&listed.id)?;
                if selected.hash != listed.hash {
                    return Err(RuntimeError::InvalidInput(
                        "子代理 Profile 在冻结期间发生变化".into(),
                    ));
                }
                profiles.push(AgentSpawnProfile {
                    profile_id: selected.id.clone(),
                    workspace_mode: match role {
                        AgentRole::Executor => AgentWorkspaceMode::Directory,
                        AgentRole::Planner | AgentRole::Explorer | AgentRole::Reviewer => {
                            AgentWorkspaceMode::Unrestricted
                        }
                    },
                    backend: pl_protocol::AgentBackendKind::Native,
                });
                children.insert(
                    selected.id.clone(),
                    FrozenChildProfile {
                        profile: selected,
                        role,
                    },
                );
            }
        }
        let ancestry = runtime.collaboration_ancestry(summary.id).await?;
        let root = ancestry
            .last()
            .ok_or_else(|| RuntimeError::InvalidInput("协作调用方没有产品祖先链".into()))?;
        let identity_error =
            |error: pl_protocol::PureError| RuntimeError::InvalidInput(error.to_string());
        let caller = AgentThreadIdentity {
            session_id: pl_protocol::SessionId::new(root.to_string()).map_err(identity_error)?,
            agent_id: pl_protocol::AgentId::new(summary.id.to_string()).map_err(identity_error)?,
            parent_agent_id: summary
                .parent_id
                .map(|id| pl_protocol::AgentId::new(id.to_string()))
                .transpose()
                .map_err(identity_error)?,
            thread_id: pl_protocol::ThreadId::new(thread_id.to_owned()).map_err(identity_error)?,
        };
        Ok(Self {
            host: Arc::new(MaiAgentControlHost {
                runtime: Arc::downgrade(runtime),
                caller: summary.id,
                container_id,
                profile,
                children,
            }),
            caller,
            profiles,
        })
    }
}

impl std::fmt::Debug for MaiThreadCollaboration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MaiThreadCollaboration")
            .field("caller", &self.caller)
            .finish_non_exhaustive()
    }
}

impl ThreadCollaborationTools for MaiThreadCollaboration {
    fn registrations(&self) -> Result<Vec<Registration>> {
        let mut registrations =
            collaboration_registrations(self.host.clone(), &self.profiles, self.caller.clone())?;
        registrations.retain(|tool| match tool.tool_id() {
            "spawn_agent" => self.host.profile.capabilities.spawn_agents,
            "send_message" => {
                self.host.profile.capabilities.communication.as_deref() == Some("all")
            }
            "close_agent" => self.host.profile.capabilities.close_agents,
            "list_agents" | "interrupt_agent" => true,
            _ => false,
        });
        Ok(registrations)
    }
}

impl AgentControlHost for MaiAgentControlHost {
    async fn spawn(
        &self,
        context: AgentCallContext,
        request: AgentSpawn,
    ) -> std::result::Result<AgentSpawnResult, ControlError> {
        let runtime = self.caller(&context).await?;
        runtime
            .ensure_spawn_capability(self.caller)
            .await
            .map_err(ControlError::service)?;
        if !request.acp_config.is_empty()
            || request.model_selection.is_some()
            || request.review_target_agent_id.is_some()
            || request.review_feedback.is_some()
        {
            return Err(invalid(
                "Mai 当前只支持由产品 Profile 固定路由的 directory/unrestricted 原生子代理",
            ));
        }
        let frozen = self
            .children
            .get(&request.profile_id)
            .ok_or_else(|| invalid("Profile 不在本 Thread 冻结的可派发目录中"))?;
        let parent = runtime
            .agent(self.caller)
            .await
            .map_err(ControlError::service)?;
        let parent_summary = parent.summary.read().await.clone();
        let workspace = child_workspace_assignment(
            &parent_summary,
            frozen.role,
            request.writable_paths.as_deref(),
        )
        .map_err(ControlError::service)?;
        if let Some(resident) = runtime.resident_thread(self.caller) {
            resident
                .session
                .flush_history()
                .await
                .map_err(RuntimeError::SessionStore)
                .map_err(ControlError::service)?;
        } else {
            return Err(ControlError::Missing(self.caller.to_string()));
        }
        let child = runtime
            .spawn_child_agent(SpawnChildRequest {
                caller: self.caller,
                parent_container_id: self.container_id.clone(),
                call_id: context.call_id,
                profile_id: frozen.profile.id.clone(),
                role: frozen.role,
                system_prompt: frozen.profile.prompt.clone(),
                task_summary: request.task_summary.as_str().to_owned(),
                message: request.message,
                workspace,
            })
            .await
            .map_err(ControlError::service)?;
        let record = runtime
            .agent(child.agent_id)
            .await
            .map_err(ControlError::service)?;
        let summary = record.summary.read().await;
        Ok(AgentSpawnResult {
            receipt: SpawnReceipt {
                agent_id: child.agent_id.to_string(),
                profile_id: frozen.profile.id.clone(),
                model: Some(NewThreadModelRoute {
                    account_id: summary.provider_id.clone(),
                    model_id: summary.model.clone(),
                    effort: summary.reasoning_effort.clone(),
                }),
                delegation: Default::default(),
                workspace: Some(child.workspace),
                message_accepted: child.message_sequence.is_some(),
                message_sequence: child.message_sequence,
            },
            message_error: child.message_error.map(ControlError::service),
        })
    }

    async fn send(
        &self,
        context: AgentCallContext,
        message: AgentMessage,
    ) -> std::result::Result<AgentSendResult, ControlError> {
        let runtime = self.caller(&context).await?;
        let target = parse_agent_id(&message.target)?;
        runtime
            .ensure_send_capability(self.caller)
            .await
            .map_err(ControlError::service)?;
        runtime
            .ensure_direct_child(self.caller, target)
            .await
            .map_err(ControlError::service)?;
        let resident = runtime
            .ensure_thread(target)
            .await
            .map_err(ControlError::service)?;
        let delivery = ThreadMessage {
            id: message.id.clone(),
            source_id: format!("agent:{}", self.caller),
            kind: AgentMessageKind::Task,
            payload: OpaquePayload::text(message.message.clone()),
            context: vec![ContextContent::Text {
                text: message.message.into(),
            }],
        };
        // 同步父任务沿现有 native 路由执行；后台报告恢复另等 reference hold，不在这里建立旁路。
        let sequence = resident
            .handle
            .send_message_and_continue(delivery, resident.input_driver)
            .await
            .map_err(ControlError::service)?;
        resident
            .session
            .flush_history()
            .await
            .map_err(RuntimeError::SessionStore)
            .map_err(ControlError::service)?;
        Ok(AgentSendResult {
            target: message.target,
            message_id: message.id,
            sequence: Some(sequence),
        })
    }

    async fn list(
        &self,
        context: AgentCallContext,
    ) -> std::result::Result<Vec<serde_json::Value>, ControlError> {
        let runtime = self.caller(&context).await?;
        runtime
            .collaboration_list(self.caller)
            .await
            .map_err(ControlError::service)?
            .into_iter()
            .map(|row| serde_json::to_value(row).map_err(ControlError::service))
            .collect()
    }

    async fn interrupt(
        &self,
        context: AgentCallContext,
        target: &str,
    ) -> std::result::Result<AgentInterruptResult, ControlError> {
        let runtime = self.caller(&context).await?;
        let target_id = parse_agent_id(target)?;
        runtime
            .ensure_descendant(self.caller, target_id)
            .await
            .map_err(ControlError::service)?;
        let resident = runtime
            .resident_thread(target_id)
            .ok_or_else(|| ControlError::StaleExecution(target.into()))?;
        let execution = resident
            .handle
            .snapshot()
            .execution
            .as_ref()
            .ok_or_else(|| ControlError::StaleExecution(target.into()))?
            .id
            .clone();
        let interrupted = resident
            .handle
            .interrupt_execution(execution.clone())
            .await
            .map_err(ControlError::service)?;
        Ok(AgentInterruptResult {
            target: target.into(),
            execution_id: execution,
            interrupted,
        })
    }

    async fn close(
        &self,
        context: AgentCallContext,
        target: &str,
        options: AgentCloseOptions,
    ) -> std::result::Result<AgentCloseOutcome, ControlError> {
        let runtime = self.caller(&context).await?;
        let target_id = parse_agent_id(target)?;
        runtime
            .ensure_close_capability(self.caller)
            .await
            .map_err(ControlError::service)?;
        runtime
            .ensure_descendant(self.caller, target_id)
            .await
            .map_err(ControlError::service)?;
        let caller = runtime
            .resident_thread(self.caller)
            .ok_or_else(|| ControlError::Missing(self.caller.to_string()))?;
        caller
            .session
            .flush_history()
            .await
            .map_err(RuntimeError::SessionStore)
            .map_err(ControlError::service)?;
        runtime
            .close_agent_tree(target_id, options)
            .await
            .map_err(ControlError::service)
    }
}

fn parse_agent_id(value: &str) -> std::result::Result<Uuid, ControlError> {
    Uuid::parse_str(value).map_err(|error| ControlError::service(error))
}

fn invalid(message: &str) -> ControlError {
    ControlError::service(RuntimeError::InvalidInput(message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mai_protocol::{AgentCapabilities, AgentProfileScope};
    use pretty_assertions::assert_eq;

    fn catalog(capabilities: AgentCapabilities) -> MaiThreadCollaboration {
        let id = Uuid::nil();
        let profile = AgentProfile {
            id: "planner".into(),
            name: "规划".into(),
            description: "测试 Profile".into(),
            slot: "planner".into(),
            version: 1,
            path: "/profiles/planner/AGENT.md".into(),
            source_path: None,
            scope: AgentProfileScope::System,
            enabled: true,
            prompt: "规划任务".into(),
            default_model_role: Some("planner".into()),
            default_skills: vec![],
            mcp_servers: vec![],
            capabilities,
            hash: "frozen".into(),
        };
        MaiThreadCollaboration {
            host: Arc::new(MaiAgentControlHost {
                runtime: Weak::new(),
                caller: id,
                container_id: "test-container".into(),
                profile,
                children: BTreeMap::new(),
            }),
            caller: AgentThreadIdentity {
                session_id: pl_protocol::SessionId::new(id.to_string()).unwrap(),
                agent_id: pl_protocol::AgentId::new(id.to_string()).unwrap(),
                parent_agent_id: None,
                thread_id: pl_protocol::ThreadId::new(id.to_string()).unwrap(),
            },
            profiles: vec![AgentSpawnProfile {
                profile_id: "executor".into(),
                workspace_mode: AgentWorkspaceMode::Directory,
                backend: pl_protocol::AgentBackendKind::Native,
            }],
        }
    }

    #[test]
    fn actual_registration_set_excludes_capabilities_the_profile_does_not_own() {
        let restricted = catalog(AgentCapabilities {
            spawn_agents: false,
            close_agents: false,
            communication: Some("parent_and_maintainer".into()),
        });
        let unrestricted = catalog(AgentCapabilities {
            spawn_agents: true,
            close_agents: true,
            communication: Some("all".into()),
        });
        let restricted = restricted.registrations().unwrap();
        let unrestricted = unrestricted.registrations().unwrap();

        assert_eq!(
            restricted
                .iter()
                .map(Registration::tool_id)
                .collect::<Vec<_>>(),
            vec!["list_agents", "interrupt_agent"]
        );
        assert_eq!(
            unrestricted
                .iter()
                .map(Registration::tool_id)
                .collect::<Vec<_>>(),
            vec![
                "spawn_agent",
                "send_message",
                "list_agents",
                "interrupt_agent",
                "close_agent"
            ]
        );
    }

    #[test]
    fn empty_frozen_profile_view_does_not_install_a_generic_spawn() {
        let mut tools = catalog(AgentCapabilities {
            spawn_agents: true,
            close_agents: false,
            communication: None,
        });
        tools.profiles.clear();
        let registrations = tools.registrations().unwrap();

        assert_eq!(
            registrations
                .iter()
                .map(Registration::tool_id)
                .collect::<Vec<_>>(),
            vec!["list_agents", "interrupt_agent"]
        );
    }
}
