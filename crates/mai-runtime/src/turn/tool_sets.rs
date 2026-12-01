//! 产品 Thread 的工具声明与注册装配；声明、输入解码与调用生命周期由 PL 提供。

use std::sync::Arc;

use pl_agent_tool::{Tool, ToolDefinition, ToolHandle};
use pl_core::tool::opaque::{CallContext, PreparedRegistration, Registration, ToolError};
use pl_model::runtime::HostedTool;
use pl_tool::binding::{
    NativeWorkspaceTool, ToolCallPolicy, prepare_native_tool, prepare_registration,
};
use pl_tool::collaboration::thread::{
    AgentControlHost, AgentControlKind, AgentSpawnProfile, ThreadAgentControl,
};
use pl_tool::skill::{SkillDiscoverySources, ThreadSkillKind, ThreadSkillTool};
use pl_tool::thread_catalog::ThreadBuiltin;
use pl_tool::workspace::ToolWorkspace;

use crate::{Result, RuntimeError};

/// 一次装配产生的独占执行器与 provider 托管声明。
#[derive(Debug, Default)]
pub(crate) struct ThreadToolCatalog {
    hosted_tools: Vec<HostedTool>,
    registrations: Vec<Registration>,
}

impl ThreadToolCatalog {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn push_hosted(&mut self, tool: HostedTool) {
        self.hosted_tools.push(tool);
    }
    pub(crate) fn extend(&mut self, tools: impl IntoIterator<Item = Registration>) {
        self.registrations.extend(tools);
    }
    pub(crate) fn into_parts(self) -> (Vec<HostedTool>, Vec<Registration>) {
        (self.hosted_tools, self.registrations)
    }
}

/// 产品模型配置已经规划完成的搜索绑定。
#[derive(Debug, Default)]
pub(crate) struct MaiSearchBinding {
    pub(crate) hosted_tools: Vec<HostedTool>,
    pub(crate) registrations: Vec<Registration>,
}

/// 同一工作区租约派生的命令、文件与 Git 授权；实现方不得另建路径策略。
pub(crate) trait ThreadWorkspaceTools: Send + Sync + std::fmt::Debug + 'static {
    fn tool_workspace(&self) -> &ToolWorkspace;
    fn command_registrations(&self) -> Result<Vec<Registration>>;
    fn workspace_file_registrations(&self) -> Result<Vec<Registration>>;
}

/// 产品协作 host 提供的真实工具集合；Review 不安装此集合。
pub(crate) trait ThreadCollaborationTools: Send + Sync + std::fmt::Debug + 'static {
    fn registrations(&self) -> Result<Vec<Registration>>;
}

/// 准备声明身份；不经过模型 provider 编码。
pub(crate) fn prepare(definition: &ToolDefinition) -> Result<PreparedRegistration> {
    prepare_registration(definition.name(), definition, ToolCallPolicy::DirectOnly)
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))
}

/// 从同一个 PL 进程管理器派生 exec 与 stdin，exec 负责关闭该管理器。
pub(crate) fn command_registrations<B, A>(
    backend: Arc<B>,
    archive: Arc<A>,
    access: pl_tool::exec::CommandAccess,
) -> Result<Vec<Registration>>
where
    B: pl_tool::command::CommandBackend + 'static,
    A: pl_tool::exec::CommandOutputArchive + 'static,
{
    let exec = ThreadBuiltin::Exec.declaration();
    let stdin = ThreadBuiltin::WriteStdin.declaration();
    let prepared_exec = prepare(&exec)?;
    let prepared_stdin = prepare(&stdin)?;
    let processes = Arc::new(pl_tool::command::CommandProcessManager::new(backend));
    let author = pl_tool::exec::ThreadExecTool::from_process_manager(
        processes.clone(),
        archive,
        access,
        exec,
    );
    let owner = CommandOwner {
        author,
        processes: processes.clone(),
    };
    Ok(vec![
        prepared_exec
            .attach(ToolHandle::new(NativeWorkspaceTool::new(owner)))
            .with_presentation_contract(pl_core::model::ToolPresentationContract::new(
                "builtin.exec@2",
            ))
            .with_background_request(pl_tool::exec::requests_background),
        prepared_stdin
            .attach(ToolHandle::new(NativeWorkspaceTool::new(
                pl_tool::exec::ThreadWriteStdinTool::new(processes, stdin),
            )))
            .with_presentation_contract(pl_core::model::ToolPresentationContract::new(
                "builtin.write_stdin@1",
            ))
            .with_background_request(|_| true),
    ])
}

struct CommandOwner<B: pl_tool::command::CommandBackend, A: pl_tool::exec::CommandOutputArchive> {
    author: pl_tool::exec::ThreadExecTool<B, A>,
    processes: Arc<pl_tool::command::CommandProcessManager<B>>,
}

impl<B, A> Tool for CommandOwner<B, A>
where
    B: pl_tool::command::CommandBackend + 'static,
    A: pl_tool::exec::CommandOutputArchive + 'static,
{
    type Input = pl_core::context::OpaquePayload;
    type Context = pl_tool::invocation::WorkspaceInvocation;
    type Output = pl_core::tool::ToolOutput;
    type Error = ToolError;
    fn definition(&self) -> &ToolDefinition {
        self.author.definition()
    }
    async fn execute(
        &self,
        input: Self::Input,
        context: Self::Context,
    ) -> std::result::Result<Self::Output, ToolError> {
        self.author.execute(input, context).await
    }
    async fn close(&self) -> std::result::Result<(), ToolError> {
        self.processes.close().await;
        Ok(())
    }
}

/// 读取始终按冻结域装配；patch 直接使用 PL 作者，只读工作区不安装写工具。
pub(crate) fn workspace_file_registrations(
    backend: Arc<super::workspace_file::MaiWorkspaceFileBackend>,
    workspace: ToolWorkspace,
) -> Result<Vec<Registration>> {
    let mut registrations =
        super::workspace_file::read_registrations(backend.clone(), workspace.authorization())?;
    if workspace.ensure_workspace_writable().is_err() {
        return Ok(registrations);
    }
    let patches = pl_tool::workspace_file::WorkspaceFileToolKind::all()
        .iter()
        .copied()
        .map(|kind| {
            let definition = kind.definition();
            let prepared = prepare(&definition)?;
            Ok(prepared
                .attach(ToolHandle::new(NativeWorkspaceTool::new(
                    pl_tool::workspace_file::ThreadWorkspaceFileTool::new(
                        kind,
                        backend.clone(),
                        workspace.clone(),
                        definition,
                    ),
                )))
                .with_authorization(workspace.authorization())
                .with_presentation_contract(pl_core::model::ToolPresentationContract::new(
                    "builtin.apply_patch@1",
                )))
        })
        .collect::<Result<Vec<_>>>()?;
    registrations.extend(patches);
    Ok(registrations)
}

/// 固定来源和授权身份，调用时发现目录；正文激活由 PL native effect 提交。
pub(crate) fn skill_registrations(sources: &SkillDiscoverySources) -> Result<Vec<Registration>> {
    [ThreadSkillKind::List, ThreadSkillKind::View]
        .into_iter()
        .map(|kind| {
            let definition = kind.declaration();
            let prepared = prepare(&definition)?;
            let author =
                NativeWorkspaceTool::new(ThreadSkillTool::new(sources.clone(), kind, definition));
            let author = match kind {
                ThreadSkillKind::List => author,
                ThreadSkillKind::View => author.with_skill_view_effect(),
            };
            let registration = prepared
                .attach(ToolHandle::new(author))
                .with_authorization(sources.authorization());
            Ok(match kind {
                ThreadSkillKind::List => registration,
                ThreadSkillKind::View => registration.with_extension_updates(),
            })
        })
        .collect()
}

/// 声明使用产品已冻结的 Profile 集与真实调用方身份。
pub(crate) fn collaboration_registrations<H>(
    host: Arc<H>,
    profiles: &[AgentSpawnProfile],
    caller: pl_protocol::AgentThreadIdentity,
) -> Result<Vec<Registration>>
where
    H: AgentControlHost + 'static,
{
    let mut registrations = Vec::new();
    for kind in [
        AgentControlKind::Spawn,
        AgentControlKind::Send,
        AgentControlKind::List,
        AgentControlKind::Interrupt,
        AgentControlKind::Close,
    ] {
        let Some(definition) = kind
            .declaration(profiles, pl_protocol::DelegationMode::Profile)
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
        else {
            continue;
        };
        let prepared = prepare(&definition)?;
        registrations.push(
            ThreadAgentControl::new(host.clone(), kind, definition, caller.clone(), || Ok(()))
                .registration(prepared),
        );
    }
    Ok(registrations)
}

/// PL 作者需要的调用能力在注册时显式授予。
pub(crate) fn standard_registrations() -> Result<Vec<Registration>> {
    let ask = native(
        pl_tool::ask_user::AskUserTool,
        ThreadBuiltin::AskUser.declaration(),
    )?
    .with_interactions();
    let todo = native(
        pl_tool::todo::TodoUpdateTool,
        ThreadBuiltin::Todo.declaration(),
    )?
    .with_extension_updates();
    let discover = native(
        pl_tool::discovery::DiscoverTools,
        ThreadBuiltin::Discover.declaration(),
    )?
    .with_tool_discovery();
    let sleep = native(
        pl_tool::session::SleepTool,
        ThreadBuiltin::Sleep.declaration(),
    )?
    .with_background_request(pl_tool::session::SleepTool::requests_background);
    let finish = ThreadBuiltin::FinishTurn.declaration();
    let mut registrations = vec![
        ask,
        todo,
        discover,
        sleep,
        native(
            pl_tool::task_control::ListTasksTool,
            ThreadBuiltin::ListTasks.declaration(),
        )?,
        pl_tool::finish_turn::registration(prepare(&finish)?, finish),
    ];
    for kind in [
        pl_tool::task_control::TaskControlKind::Wait,
        pl_tool::task_control::TaskControlKind::Query,
        pl_tool::task_control::TaskControlKind::Cancel,
    ] {
        let definition = ThreadBuiltin::Task(kind).declaration();
        let prepared = prepare(&definition)?;
        registrations.push(kind.registration(definition, prepared));
    }
    for kind in pl_tool::session_note::SessionNoteToolKind::all() {
        let definition = ThreadBuiltin::Note(*kind).declaration();
        let prepared = prepare(&definition)?;
        registrations.push(pl_tool::session_note::registration(
            *kind, prepared, definition,
        ));
    }
    Ok(registrations)
}

fn native<T>(author: T, definition: ToolDefinition) -> Result<Registration>
where
    T: pl_agent_tool::typed::TypedTool<
            Context = CallContext,
            Output = pl_core::tool::ToolOutput,
            Error = ToolError,
        >,
{
    let adapter = prepare_native_tool::<T>()
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    let adapter = match definition.output_schema() {
        Some(schema) => adapter
            .with_output_schema(schema.clone())
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?,
        None => adapter,
    };
    let prepared = prepare(adapter.definition())?;
    Ok(prepared.attach(ToolHandle::new(adapter.attach(author))))
}
