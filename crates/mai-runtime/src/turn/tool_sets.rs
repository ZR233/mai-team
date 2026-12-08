//! 注册 Native 控制；交互、笔记和结果报告作为角色授权的 Program 工具。

use any_agent::{
    TypedTool,
    binding::{
        CallContext, Registration, ToolCallPolicy, ToolError, ToolOutput, prepare_native_tool,
        prepare_registration,
    },
    control::{discover_tools, end_turn, request_user_input, task_control, wait},
    model::ToolPresentationContract,
    tool::opaque::{RuntimeTool, ToolExposure},
};
use mai_protocol::{AgentRole, AgentSummary};
use pl_tool_session_note::SessionNoteToolKind;

use crate::{Result, RuntimeError};

pub(crate) const TOOL_FINISH_TURN: &str = "finish_turn";

pub(crate) fn control_registrations(summary: &AgentSummary) -> Result<Vec<Registration>> {
    let registrations = || {
        let mut tools = vec![
            discover_tools::register()?.with_presentation_contract(ToolPresentationContract::new(
                "builtin.discover_tools@1",
            )),
            task_control::register()?
                .with_presentation_contract(ToolPresentationContract::new("builtin.task@1")),
            direct_control(
                wait::WaitControl::prepare()?,
                wait::WaitControl,
                wait::TOOL_WAIT,
                "builtin.wait@1",
            )?,
            direct_control(
                end_turn::EndTurnControl::prepare()?,
                end_turn::EndTurnControl,
                end_turn::TOOL_END_TURN,
                "builtin.end_turn@1",
            )?,
        ];
        if summary.review_run_id.is_some() {
            for kind in SessionNoteToolKind::all() {
                tools.push(program(
                    pl_tool_session_note::registration(*kind)?,
                    "mai.session_note@1",
                ));
            }
        } else {
            tools.push(program(
                request_user_input::register()?,
                "builtin.request_user_input@1",
            ));
        }
        match summary.role {
            Some(AgentRole::Planner | AgentRole::Executor | AgentRole::Reviewer) => {
                let author = prepare_native_tool::<FinishTurn>()?;
                let prepared = prepare_registration(
                    TOOL_FINISH_TURN,
                    author.definition(),
                    ToolCallPolicy::DirectOnly,
                )?;
                tools.push(program(
                    prepared.attach(RuntimeTool::new(author.attach(FinishTurn))),
                    "mai.finish_turn@1",
                ));
            }
            None | Some(AgentRole::Explorer) => {}
        }
        Ok::<_, any_agent::binding::BindingError>(tools)
    };
    registrations().map_err(|error| RuntimeError::InvalidInput(format!("工具注册失败：{error}")))
}

/// 顶层 Native 控制：直接调用、非 Program 暴露。
///
/// 定义与执行体都来自 SDK 的控制实现，这里只负责把它装配成顶层注册，
/// 不复制 schema、不另写占位实现。
fn direct_control<T>(
    prepared: any_agent::binding::PreparedNativeTool<T>,
    tool: T,
    tool_id: &str,
    contract: &str,
) -> std::result::Result<Registration, any_agent::binding::BindingError>
where
    T: TypedTool<Output = ToolOutput, Error = ToolError, Context = CallContext>,
{
    let registration =
        prepare_registration(tool_id, prepared.definition(), ToolCallPolicy::DirectOnly)?;
    Ok(registration
        .attach(RuntimeTool::new(prepared.attach(tool)))
        .with_presentation_contract(ToolPresentationContract::new(contract)))
}

fn program(tool: Registration, contract: &str) -> Registration {
    tool.with_exposure(ToolExposure::Program { parallel: false })
        .with_presentation_contract(ToolPresentationContract::new(contract))
}

struct FinishTurn;

impl TypedTool for FinishTurn {
    const NAME: &'static str = TOOL_FINISH_TURN;
    const DESCRIPTION: &'static str =
        "记录本轮最终报告；完成 Lua 程序后仍须按角色要求输出最终正文。";
    type Args = any_agent::control::submit_report::SubmitReportInput;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;
    async fn execute(
        &self,
        input: Self::Args,
        _: CallContext,
    ) -> std::result::Result<ToolOutput, ToolError> {
        any_agent::control::submit_report::report_output(input.message)
    }
}

#[cfg(test)]
pub(crate) fn fixture_controls() -> Vec<Registration> {
    vec![
        discover_tools::register().unwrap(),
        task_control::register().unwrap(),
        pl_tool::lua::LuaTool::new().registration().unwrap(),
    ]
}
