//! 为 Mai 的业务用途选择 SDK 控制工具。

use any_agent::{
    control::{
        discover_tools, finish_turn, request_user_input,
        task_control::{ListTasksTool, TaskControlKind},
    },
    tool::opaque::Registration,
};
use mai_protocol::AgentSummary;
use pl_tool_session_note::SessionNoteToolKind;

use crate::{Result, RuntimeError};

pub(crate) fn control_registrations(summary: &AgentSummary) -> Result<Vec<Registration>> {
    let registrations = || {
        let mut tools = vec![
            finish_turn::register()?,
            discover_tools::register()?,
            ListTasksTool::register()?,
            TaskControlKind::Wait.register()?,
            TaskControlKind::Query.register()?,
            TaskControlKind::Cancel.register()?,
        ];
        if summary.review_run_id.is_some() {
            for kind in SessionNoteToolKind::all() {
                tools.push(pl_tool_session_note::registration(*kind)?);
            }
        } else {
            tools.push(request_user_input::register()?);
        }
        Ok::<_, any_agent::binding::BindingError>(tools)
    };
    registrations().map_err(|error| RuntimeError::InvalidInput(format!("工具注册失败：{error}")))
}
