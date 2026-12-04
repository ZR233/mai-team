//! 基于同版本 pl-tool Lua 接线，使用 Mai 冻结的 Docker 执行域。
mod host;
mod process;
mod progress;
use host::{Binding, Host, HostResources};

use any_agent::{
    binding::{BindingError, ToolCallPolicy, prepare_registration},
    context::{ContextContent, OpaquePayload, ResourceAccess},
    control::ProgramTiming,
    model::ToolPresentationContract,
    tool::{
        ToolOutput,
        opaque::{CallContext, Registration, ToolError},
    },
};
use pl_agent_tool::{InputFormat, Tool, ToolDefinition};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

use super::command::MaiDockerBackend;
use any_agent::control::discover_tools::EXTERNAL_MCP_PREFIX;
use pl_tool::{command::CommandProcessManager, execution_domain::ThreadExecutionDomains};
use pl_tool_lua::{BindingKind, TOOL_RUN_CODE, ValidatedRunCodeInput};

pub const PRESENTATION_CONTRACT: &str = "builtin.run_code@3";

/// The same binding classification drives execution and discovery guidance.
fn binding_kind(definition: &ToolDefinition) -> BindingKind {
    match definition.input() {
        InputFormat::JsonSchema(_) if definition.name().starts_with(EXTERNAL_MCP_PREFIX) => {
            BindingKind::McpJson
        }
        InputFormat::JsonSchema(_) => BindingKind::JsonValue,
        InputFormat::Text | InputFormat::Grammar { .. } => BindingKind::Text,
    }
}

#[derive(Debug)]
pub(crate) struct MaiLuaTool {
    definition: ToolDefinition,
    processes: process::ProcessBackend,
}
impl MaiLuaTool {
    /// Pure pre-registration validation for the Thread Owner.
    pub fn validate_input(input: &OpaquePayload) -> Result<ProgramTiming, ToolError> {
        let validated = validated_input(input)?;
        Ok(ProgramTiming {
            wake_interval: validated.wake_interval(),
            timeout: validated.timeout(),
        })
    }

    pub(crate) fn new(
        processes: Arc<CommandProcessManager<MaiDockerBackend>>,
        domains: Arc<ThreadExecutionDomains<MaiDockerBackend>>,
        resources: ResourceAccess,
        authorization: any_agent::tool::opaque::ToolAuthorization,
    ) -> Self {
        Self {
            definition: pl_tool_lua::run_code_definition(),
            processes: process::ProcessBackend::new(processes, domains, resources, authorization),
        }
    }

    /// Prepares the framework control from this Lua author and its frozen process capability.
    pub fn registration(self) -> Result<Registration, BindingError> {
        let prepared =
            prepare_registration(TOOL_RUN_CODE, self.definition(), ToolCallPolicy::DirectOnly)?;
        Ok(any_agent::control::register_run_code(
            prepared
                .attach(pl_agent_tool::ToolHandle::new(self))
                .with_presentation_contract(ToolPresentationContract::new(PRESENTATION_CONTRACT)),
            Self::validate_input,
        )?)
    }
}

fn selected_text(result: &pl_tool_lua::ExecOutput, task_id: &str) -> (String, bool) {
    let maximum = result.model_output_bytes;
    let mut text = result.output.clone();
    if let Some(error) = &result.error {
        text.push_str(&format!("\nLua execution failed: {error}"));
    }
    if text.is_empty() {
        return (
            pl_output::bounded_text("Lua execution completed with no output.", maximum, 0).text,
            false,
        );
    }
    if text.len() <= maximum {
        return (text, false);
    }
    let status = if result.error.is_some() {
        "Lua execution failed; "
    } else {
        ""
    };
    let original_lines = text.lines().count();
    let notice = format!(
        "[{status}Output truncated; originalBytes={}; originalLines={original_lines}; use task with op=read, id={}, cursor=0]\n",
        text.len(),
        serde_json::to_string(task_id).expect("task identity encodes as JSON")
    );
    // The completion event carries the task ID even when the preview has room only for output.
    let mut selected = if notice.len() <= maximum {
        notice
    } else {
        String::new()
    };
    let preview = pl_output::OutputExcerpt::from_parts(text.into_bytes(), Vec::new(), 0)
        .project(maximum.saturating_sub(selected.len()));
    selected.push_str(&preview.content);
    (selected, true)
}

fn validated_input(input: &OpaquePayload) -> Result<ValidatedRunCodeInput, ToolError> {
    if input.format() != "text/plain" || input.version() != 1 {
        return Err(ToolError::new(
            pl_agent_tool::typed::ArgumentError::UnsupportedPayload {
                format: input.format().into(),
                version: input.version(),
            },
        ));
    }
    ValidatedRunCodeInput::parse_source(input.content())
        .map_err(|error| ToolError::new(<serde_json::Error as serde::de::Error>::custom(error)))
}

impl Tool for MaiLuaTool {
    type Input = OpaquePayload;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;
    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }
    async fn execute(
        &self,
        input: OpaquePayload,
        context: CallContext,
    ) -> Result<ToolOutput, ToolError> {
        let input = validated_input(&input)?;
        let tasks = context
            .tasks
            .ok_or_else(|| ToolError::new(std::io::Error::other("missing Lua task scope")))?;
        let mut bindings = BTreeMap::new();
        for tool in tasks.nested_tools() {
            let definition = &tool.declaration.definition;
            bindings.insert(
                definition.name().to_owned(),
                Binding {
                    id: tool.declaration.tool_id,
                    kind: binding_kind(definition),
                    parallel: tool.parallel,
                    execution: tool.execution,
                },
            );
        }
        let scope = context.cancellation.child_token();
        let resources = Arc::new(Mutex::new(HostResources::default()));
        let (preview, previews) = watch::channel(Arc::from(""));
        let program = pl_tool_lua::execute_admitted(
            input,
            Host {
                tasks: tasks.clone(),
                bindings,
                cancellation: scope.clone(),
                resources: resources.clone(),
                processes: self.processes.clone(),
                preview,
            },
            scope.clone(),
        );
        let result = progress::drive(program, previews, &tasks).await;
        scope.cancel();
        tasks.drain_nested().await.map_err(ToolError::new)?;
        let result = result.map_err(ToolError::new)?;
        let (text, truncated) = selected_text(&result, tasks.current_task_id());
        let nested_call_ids = tasks.nested_call_ids();
        let resources = resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut details = serde_json::json!({
            "nestedCallIds": nested_call_ids,
            "modelOutputBytes": result.model_output_bytes,
        });
        if result.error.is_none()
            && !resources.has_non_text
            && !resources.has_spawned_process
            && !truncated
            && result.forwarded_nested_count != 0
            && result.forwarded_nested_count == nested_call_ids.len()
        {
            details["forwardsNestedResults"] = serde_json::Value::Bool(true);
        }
        let selected_resources: Vec<_> = resources
            .content
            .iter()
            .filter(|part| match part {
                ContextContent::Resource { reference } => {
                    result.output.contains(reference.id()) && text.contains(reference.id())
                }
                ContextContent::Media { .. } => true,
                _ => false,
            })
            .cloned()
            .collect();
        let mut content = vec![ContextContent::Text { text: text.into() }];
        content.extend(selected_resources);
        let output = ToolOutput::from_data(
            serde_json::json!({"output": result.output, "error": result.error}),
            content,
        )
        .with_details(details);
        match result.error {
            Some(_) => Err(ToolError::new(std::io::Error::other(
                "Lua execution failed; original diagnostic retained in task result",
            ))
            .with_output(output)),
            None => Ok(output),
        }
    }
}
