//! 将 Mai 的指令、模型路由和冻结工作区工具接入 Anywork SDK。
//!
//! `runtime_sdk` 装配和恢复 Agent。此处按产品角色准备输入，不管理 SDK 的执行或持久状态。

mod fatal;
mod instructions;
mod route;
mod tools;
pub(crate) use tools::CommandWorkspaceGeneration;

pub(crate) use fatal::wait_for_fatal;
pub(crate) use instructions::with_initial_instructions;
pub(crate) use route::resolve_agent_route;
pub(crate) use tools::{
    ThreadToolAssembly, ThreadToolRequest, ToolProjection, assemble_thread_tools,
};
