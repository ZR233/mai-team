//! Lua 进程操作交给原 Thread 的控制句柄，确认观察后才返回可靠结果。
use super::{MaiDockerBackend, host::Host};
use any_agent::{context::ContextContent, thread::ProcessWait, tool::opaque::ToolAuthorization};
use pl_tool::{
    command::{
        CommandProcessManager, ProcessEncoding, ProcessError as BackendError, ProcessReadOptions,
        ProcessStatus, ProcessWaitTimeout,
    },
    exec::{ThreadProcessControl, saved_command_resources, saved_process_result},
    execution_domain::ThreadExecutionDomains,
};
use pl_tool_command::list_commands::ListCommandsArgs;
use pl_tool_lua::{ProcessCall, ProcessError, ProcessOutput, ReadEncoding};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub(super) struct ProcessBackend {
    manager: Arc<CommandProcessManager<MaiDockerBackend>>,
    domains: Arc<ThreadExecutionDomains<MaiDockerBackend>>,
    resources: any_agent::context::ResourceAccess,
    authorization: ToolAuthorization,
}

impl ProcessBackend {
    pub(super) fn new(
        manager: Arc<CommandProcessManager<MaiDockerBackend>>,
        domains: Arc<ThreadExecutionDomains<MaiDockerBackend>>,
        resources: any_agent::context::ResourceAccess,
        authorization: ToolAuthorization,
    ) -> Self {
        Self {
            manager,
            domains,
            resources,
            authorization,
        }
    }

    pub(super) async fn execute<'a>(
        &self,
        host: &'a Host,
        call: ProcessCall,
    ) -> Result<ProcessOutput<'a>, ProcessError> {
        let processes = ThreadProcessControl::new(
            self.manager.clone(),
            self.domains.clone(),
            host.tasks.clone(),
        )
        .with_resources(self.resources.clone());
        let wait_lifetime = call.wait_lifetime();
        let value = match call {
            ProcessCall::Ps {
                pid,
                domain,
                active_only,
            } => {
                let domain = domain.as_deref();
                let result = processes
                    .ps(&ListCommandsArgs {
                        pid: pid.clone(),
                        domain: domain.map(str::to_owned),
                        active_only,
                    })
                    .await
                    .map_err(backend_error)?;
                if pid.is_some() {
                    let info = result.into_iter().next().ok_or_else(|| {
                        ProcessError::new("not_found", "process information is unavailable")
                    })?;
                    encode(info)?
                } else {
                    encode(result)?
                }
            }
            ProcessCall::Wait {
                pid,
                domain,
                timeout,
            } => {
                let domain = domain.as_deref();
                // ps 检查目录和原进程的双重授权，精确等候令牌归调用的 Lua frame。
                processes
                    .ps(&authorize_args(&pid, domain))
                    .await
                    .map_err(backend_error)?;
                let deadline = timeout
                    .map(|timeout| {
                        tokio::time::Instant::now()
                            .checked_add(timeout)
                            .ok_or_else(|| {
                                ProcessError::new("invalid_argument", "等待时限超出平台范围")
                            })
                    })
                    .transpose()?;
                match host
                    .tasks
                    .wait_terminal_with_lifetime(
                        &pid,
                        domain,
                        deadline,
                        wait_lifetime.unwrap_or_default(),
                    )
                    .await
                    .map_err(thread_error)?
                {
                    ProcessWait::Terminal(mut observation) => {
                        processes
                            .ps(&authorize_args(&pid, domain))
                            .await
                            .map_err(backend_error)?;
                        observation.bind_domain_authorization(self.authorization.clone());
                        let result =
                            saved_process_result(observation.task(), observation.delivery())
                                .map_err(backend_error)?;
                        let value = encode(result)?;
                        let output = &observation.delivery().output;
                        let captures =
                            saved_command_resources(output.details()).map_err(|error| {
                                ProcessError::new("not_available", error.to_string())
                            })?;
                        let captures = captures
                            .into_iter()
                            .map(|reference| ContextContent::Resource { reference })
                            .collect::<Vec<_>>();
                        let content = output.content().to_vec();
                        return Ok(ProcessOutput::new(value).with_frame_observation(
                            observation.wait_lifetime(),
                            move |handoffs, running| async move {
                                observation
                                    .observed_in_frame(&handoffs, &running)
                                    .await
                                    .map_err(thread_error)?;
                                host.retain_resources(content.iter().chain(&captures));
                                Ok(())
                            },
                        ));
                    }
                    ProcessWait::TimedOut(record) => {
                        let info = processes
                            .ps(&authorize_args(&pid, domain))
                            .await
                            .map_err(backend_error)?
                            .into_iter()
                            .next();
                        encode(ProcessWaitTimeout {
                            pid,
                            domain: record
                                .process_domain
                                .clone()
                                .unwrap_or_else(|| "workspace".into()),
                            status: if info
                                .is_some_and(|info| info.process.status == ProcessStatus::Starting)
                            {
                                ProcessStatus::Starting
                            } else {
                                ProcessStatus::Running
                            },
                            timed_out: true,
                        })?
                    }
                }
            }
            ProcessCall::Kill { pid, domain } => {
                let domain = domain.as_deref();
                processes
                    .ps(&authorize_args(&pid, domain))
                    .await
                    .map_err(backend_error)?;
                let cancellation = host
                    .tasks
                    .cancel_process(&pid, domain)
                    .await
                    .map_err(thread_error)?;
                json!({"id": pid, "cancellation": cancellation})
            }
            ProcessCall::Read {
                pid,
                domain,
                fd,
                cursor,
                limit,
                encoding,
            } => {
                let encoding = match encoding {
                    ReadEncoding::Utf8 => ProcessEncoding::Utf8,
                    ReadEncoding::Base64 => ProcessEncoding::Base64,
                };
                let options = ProcessReadOptions {
                    domain,
                    cursor: Some(cursor),
                    limit: Some(limit),
                    encoding: Some(encoding),
                };
                encode(
                    processes
                        .read(&pid, fd, options)
                        .await
                        .map_err(backend_error)?,
                )?
            }
            ProcessCall::Write { pid, domain, data } => encode(
                processes
                    .write(&pid, 0, &data, domain.as_deref(), host.cancellation.clone())
                    .await
                    .map_err(backend_error)?,
            )?,
            ProcessCall::Close { pid, domain } => {
                let closed = processes
                    .close(&pid, 0, domain.as_deref(), host.cancellation.clone())
                    .await
                    .map_err(backend_error)?;
                host.resources
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .open_inputs
                    .remove(&pid);
                encode(closed)?
            }
        };
        Ok(ProcessOutput::new(value))
    }
}

/// 单进程授权检查：只关心该 pid 是否存在且可访问，不受活跃集合过滤影响。
fn authorize_args(pid: &str, domain: Option<&str>) -> ListCommandsArgs {
    ListCommandsArgs {
        pid: Some(pid.to_owned()),
        domain: domain.map(str::to_owned),
        active_only: false,
    }
}

fn encode(value: impl Serialize) -> Result<Value, ProcessError> {
    serde_json::to_value(value)
        .map_err(|error| ProcessError::new("execution_failed", error.to_string()))
}

fn thread_error(error: any_agent::thread::ThreadError) -> ProcessError {
    ProcessError {
        diagnostic: error.tool_diagnostic(),
    }
}

fn backend_error(error: BackendError) -> ProcessError {
    let Value::String(code) = encode(error.code).expect("process error code serializes") else {
        unreachable!("process error code is a string");
    };
    ProcessError::new(code, error.message)
}
