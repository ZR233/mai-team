//! 每个 Thread 的命令、stdin 与产品文件工具注册；只在此处擦除为 RuntimeTool。

#[path = "workspace_access.rs"]
mod access;
#[path = "workspace_registrations_command.rs"]
mod command;
#[path = "workspace_registrations_files.rs"]
mod file_tools;
#[path = "workspace_file_contract.rs"]
pub(crate) mod files;
#[path = "workspace_file_read.rs"]
mod read;
#[cfg(test)]
#[path = "workspace_registrations_tests.rs"]
mod tests;

pub(crate) use access::{MaiWorkspaceAccess, WorkspaceReadScope};
pub(crate) use command::{CommandCapabilities, CommandCaptureArchive};

use any_agent::{
    binding::{BindingError, ToolCallPolicy, prepare_registration, program_schema},
    tool::opaque::{Registration, RuntimeTool},
};
use std::sync::Arc;

/// 绑定同一个进程所有者与资源归档；每次调用的身份和取消令牌均从 CallContext 获取。
pub(crate) fn command_registrations<B, A>(
    backend: B,
    archive: Arc<A>,
    workspace: MaiWorkspaceAccess,
) -> Result<Vec<Registration>, BindingError>
where
    B: CommandCapabilities,
    A: CommandCaptureArchive,
{
    let exec = RuntimeTool::new(command::ExecBinding::new(
        backend.clone(),
        archive,
        workspace.clone(),
    ));
    let stdin = RuntimeTool::new(command::StdinBinding::new(backend, workspace.clone()));
    Ok(vec![
        registration(exec, &workspace)?.with_background_request(command::requests_background),
        registration(stdin, &workspace)?,
    ])
}

/// 只注册产品已有的 read_file、list_files 和 apply_patch，不扩大工具集合。
pub(crate) fn workspace_file_registrations<B>(
    backend: Arc<B>,
    workspace: MaiWorkspaceAccess,
) -> Result<Vec<Registration>, BindingError>
where
    B: files::WorkspaceFileReader + pl_tool_filesystem::apply_patch::PatchExecutor,
{
    let read = any_agent::binding::prepare_native_tool::<file_tools::ReadBinding<B>>()?
        .with_output_schema(program_schema::<read::ReadFileOutput>())?;
    let read = RuntimeTool::new(read.attach(file_tools::ReadBinding::new(
        backend.clone(),
        workspace.clone(),
    )));
    let list = any_agent::binding::prepare_native_tool::<file_tools::ListBinding<B>>()?
        .with_output_schema(program_schema::<read::ListFilesOutput>())?;
    let list = RuntimeTool::new(list.attach(file_tools::ListBinding::new(
        backend.clone(),
        workspace.clone(),
    )));
    let mut tools = vec![
        registration(read, &workspace)?,
        registration(list, &workspace)?,
    ];
    if !workspace.is_readonly() {
        let patch = RuntimeTool::new(file_tools::PatchBinding::new(backend, workspace.clone()));
        tools.push(registration(patch, &workspace)?.foreground_coexisting());
    }
    Ok(tools)
}

fn registration(
    tool: RuntimeTool,
    workspace: &MaiWorkspaceAccess,
) -> Result<Registration, BindingError> {
    let prepared = prepare_registration(
        tool.definition().name(),
        tool.definition(),
        ToolCallPolicy::DirectAndProgrammatic,
    )?;
    Ok(prepared
        .attach(tool)
        .with_authorization(workspace.authorization()))
}
