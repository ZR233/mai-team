//! Mai 交给 SDK 的新会话指令。

use any_agent::AgentBuilder;
use mai_protocol::AgentSummary;

use crate::config::MaiInstructionsConfig;

/// 在创建时固定通用和业务指令。恢复路径沿用 AgentState 中的指令。
pub(crate) fn with_initial_instructions(
    mut builder: AgentBuilder,
    summary: &AgentSummary,
    system_prompt: Option<&str>,
    instructions: &MaiInstructionsConfig,
) -> AgentBuilder {
    let runtime = crate::instructions::build_instructions(system_prompt, &[]);
    let runtime = runtime
        .split_once("\n\n## MCP Tools")
        .map_or(runtime.as_str(), |(prompt, _)| prompt);
    builder = builder.system_prompt(runtime);
    if summary.review_run_id.is_some() {
        builder = builder.instruction_block(crate::skills::REVIEW_MODE_CONTENT);
    }
    if !instructions.base.trim().is_empty() {
        builder = builder.instruction_block(instructions.base.clone());
    }
    if !instructions.developer.trim().is_empty() {
        builder = builder.instruction_block(instructions.developer.clone());
    }
    if !instructions.user.trim().is_empty() {
        builder = builder.runtime_fact("mai.config.user", instructions.user.clone());
    }
    builder
}
