//! 授权工具注册到 Lua 调用的映射，不直接接触容器。
use super::process::ProcessBackend;
use any_agent::{
    context::{ContextContent, OpaquePayload},
    thread::{TaskAccess, ThreadError, ToolOutcome},
    tool::{
        ToolOutput,
        opaque::{ExecutionMode, ToolFailureKind},
    },
};
use pl_tool_lua::{BindingKind, ProcessCall, ProcessError, ProcessOutput};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
pub(super) struct Binding {
    pub(super) id: String,
    pub(super) kind: BindingKind,
    pub(super) parallel: bool,
    pub(super) execution: ExecutionMode,
}
pub(super) struct Host {
    pub(super) tasks: TaskAccess,
    pub(super) bindings: BTreeMap<String, Binding>,
    pub(super) cancellation: CancellationToken,
    pub(super) resources: Arc<Mutex<HostResources>>,
    pub(super) processes: ProcessBackend,
    pub(super) preview: watch::Sender<Arc<str>>,
}

#[derive(Default)]
pub(super) struct HostResources {
    pub(super) content: Vec<ContextContent>,
    pub(super) has_non_text: bool,
    pub(super) has_spawned_process: bool,
    pub(super) open_inputs: BTreeMap<String, Option<String>>,
}

impl Host {
    pub(super) fn retain_resources<'a>(
        &self,
        content: impl IntoIterator<Item = &'a ContextContent>,
    ) {
        let mut saved = self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for part in content {
            saved.has_non_text |= !matches!(part, ContextContent::Text { .. });
            if matches!(
                part,
                ContextContent::Resource { .. } | ContextContent::Media { .. }
            ) && !saved.content.contains(part)
            {
                saved.content.push(part.clone());
            }
        }
    }
}

impl pl_tool_lua::ToolHost for Host {
    fn bindings(&self) -> Vec<pl_tool_lua::Binding> {
        self.bindings
            .iter()
            .map(|(name, binding)| pl_tool_lua::Binding {
                name: name.clone(),
                parallel: binding.parallel,
                kind: binding.kind,
            })
            .collect()
    }
    fn output_preview(&self) -> Option<watch::Sender<Arc<str>>> {
        Some(self.preview.clone())
    }

    async fn call(
        &self,
        name: String,
        arguments: String,
    ) -> Result<Option<pl_tool_lua::HostValue>, pl_tool_lua::CallFailure> {
        let binding = self.bindings.get(&name).ok_or("unknown program tool")?;
        // 进程只有在 Program 正常交付句柄后才可跨调用保留输入管道。
        let interactive = if name == "exec" && matches!(binding.execution, ExecutionMode::Spawned) {
            let input = pl_tool_command::exec::parse_and_validate_exec_input(&arguments)
                .map_err(|e| e.to_string())?;
            input
                .as_input()
                .interactive
                .then(|| input.as_input().domain.clone())
        } else {
            None
        };
        let arguments = match binding.kind {
            BindingKind::Text => OpaquePayload::text(arguments),
            BindingKind::JsonValue | BindingKind::McpJson => {
                OpaquePayload::new("application/json", 1, arguments).map_err(|e| e.to_string())?
            }
        };
        match binding.execution {
            ExecutionMode::Spawned => {
                let receipt = self
                    .tasks
                    .spawn_nested(binding.id.clone(), arguments)
                    .await
                    .map_err(thread_failure)?;
                let mut resources = self
                    .resources
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                resources.has_spawned_process = true;
                if let Some(domain) = interactive {
                    resources.open_inputs.insert(receipt.id.clone(), domain);
                }
                return Ok(Some(pl_tool_lua::HostValue::Json(
                    serde_json::Value::String(receipt.id),
                )));
            }
            ExecutionMode::Awaited => {}
            ExecutionMode::Inline => {
                return Err("inline controls are unavailable in Lua".into());
            }
        }
        let completion = self
            .tasks
            .call_nested(binding.id.clone(), arguments, self.cancellation.clone())
            .await
            .map_err(thread_failure)?;
        let observed = completion.output();
        let output = observed.and_then(ToolOutput::data).cloned();
        let outcome = completion.outcome();
        let operation_failed = matches!(
            outcome,
            ToolOutcome::Failed(error) if error.kind() == ToolFailureKind::Operation
        );
        let Some(mut diagnostic) = outcome.diagnostic().filter(|_| !operation_failed) else {
            if let Some(observed) = observed {
                self.retain_resources(observed.content());
            }
            return Ok(match output {
                Some(value) => Some(pl_tool_lua::HostValue::Json(value)),
                None if binding.kind == BindingKind::McpJson => {
                    let text = observed
                        .and_then(ToolOutput::details)
                        .and_then(|details| details.get("content"))
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter(|block| block["type"] == "text")
                        .filter_map(|block| block["text"].as_str())
                        .collect::<Vec<_>>();
                    (!text.is_empty()).then(|| pl_tool_lua::HostValue::McpText(text.join("\n")))
                }
                None => None,
            });
        };
        if matches!(
            outcome,
            ToolOutcome::Cancelled | ToolOutcome::TimedOut | ToolOutcome::Interrupted
        ) && let Some(cause) = completion.error()
        {
            diagnostic
                .message
                .push_str(&format!(": {}", cause.diagnostic().message));
        }
        if let Some(observed) = observed {
            append_invocation_diagnostic(&mut diagnostic.message, observed);
        }
        Err(pl_tool_lua::CallFailure { diagnostic, output })
    }

    async fn process(&self, call: ProcessCall) -> Result<ProcessOutput<'_>, ProcessError> {
        self.processes.execute(self, call).await
    }
}

fn thread_failure(error: ThreadError) -> pl_tool_lua::CallFailure {
    pl_tool_lua::CallFailure {
        diagnostic: error.tool_diagnostic(),
        output: None,
    }
}

/// Authors can select explicit text blocks for failed invocations, without exposing unselected content.
fn append_invocation_diagnostic(message: &mut String, output: &ToolOutput) {
    let Some(selection) = output
        .details()
        .and_then(|details| details.get("invocationDiagnosticContent"))
        .and_then(serde_json::Value::as_array)
    else {
        return;
    };
    for index in selection {
        if let Some(index) = index.as_u64().and_then(|index| usize::try_from(index).ok())
            && let Some(ContextContent::Text { text }) = output.content().get(index)
        {
            message.push('\n');
            message.push_str(text);
        }
    }
}
