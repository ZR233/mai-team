//! Mai 冻结的工作区授权与 Program 文件补丁。

#[path = "workspace_access.rs"]
mod access;
#[path = "workspace_registrations_files.rs"]
mod file_tools;

pub(crate) use access::{MaiWorkspaceAccess, WorkspaceReadScope};

use any_agent::{
    binding::{BindingError, ToolCallPolicy, prepare_registration},
    model::ToolPresentationContract,
    tool::opaque::{Registration, RuntimeTool, ToolExposure},
};
use pl_tool_filesystem::apply_patch::PatchExecutor;
use std::sync::Arc;

pub(crate) fn workspace_file_registrations<B: PatchExecutor + 'static>(
    backend: Arc<B>,
    workspace: MaiWorkspaceAccess,
) -> Result<Vec<Registration>, BindingError> {
    if workspace.is_readonly() {
        return Ok(Vec::new());
    }
    let tool = RuntimeTool::new(file_tools::PatchBinding::new(backend, workspace.clone()));
    let prepared =
        prepare_registration("apply_patch", tool.definition(), ToolCallPolicy::DirectOnly)?;
    Ok(vec![
        prepared
            .attach(tool)
            .with_exposure(ToolExposure::Program { parallel: false })
            .with_authorization(workspace.authorization())
            .with_presentation_contract(ToolPresentationContract::new("builtin.apply_patch@1")),
    ])
}
