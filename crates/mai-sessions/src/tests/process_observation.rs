use std::{path::PathBuf, sync::Arc, time::Duration};

use any_agent::{
    AgentHost,
    context::{
        OpaquePayload, ResourceAccess, ResourceReadError, ResourceReader, ResourceReference,
    },
    thread::{ToolOutcome, external::ExternalProgram},
    tool::opaque::ToolError,
};
use pl_tool::{
    binding::{ToolCallPolicy, prepare_registration},
    command::{
        CommandCaptureStream, CommandOutputSnapshot, CommandProcessManager, ExecutorCommandBackend,
    },
    exec::{CommandOutputArchive, ThreadExecTool},
    execution_domain::{ExecutionDomainLease, ThreadExecutionDomains},
    lua::LuaTool,
    workspace::{AgentWorkspace, ToolWorkspace},
};
use pretty_assertions::assert_eq;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::SessionStores;

#[derive(Clone, Debug)]
struct Archive(PathBuf);

impl CommandOutputArchive for Archive {
    async fn retain(
        &self,
        _: &str,
        snapshot: &CommandOutputSnapshot,
        stream: CommandCaptureStream,
    ) -> Result<ResourceReference, ToolError> {
        let path = match stream {
            CommandCaptureStream::Stdout => &snapshot.capture_file,
            CommandCaptureStream::Stderr => &snapshot.stderr_capture_file,
        };
        let bytes = tokio::fs::read(path).await.map_err(ToolError::new)?;
        assert_eq!(Some(bytes.len() as u64), snapshot.confirmed_bytes(stream));
        let digest = format!("{:x}", Sha256::digest(&bytes));
        tokio::fs::write(self.0.join(&digest), &bytes)
            .await
            .map_err(ToolError::new)?;
        ResourceReference::new(
            digest.clone(),
            format!("sha256:{digest}"),
            bytes.len() as u64,
            "text/plain".into(),
        )
        .map_err(ToolError::new)
    }
}

impl ResourceReader for Archive {
    async fn read(
        &self,
        reference: ResourceReference,
        cancellation: CancellationToken,
    ) -> Result<Arc<[u8]>, ResourceReadError> {
        tokio::select! {
            () = cancellation.cancelled() => Err(ResourceReadError::Cancelled),
            bytes = tokio::fs::read(self.0.join(reference.id())) => bytes.map(Arc::from)
                .map_err(|source| ResourceReadError::Unavailable { source: Box::new(source) }),
        }
    }
}

#[tokio::test]
async fn live_process_result_is_saved_and_survives_session_reopen() {
    exercise_observation(Replacement::Ready).await;
}

#[tokio::test]
async fn failed_current_replacement_does_not_acknowledge_the_process() {
    exercise_observation(Replacement::Blocked).await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Replacement {
    Ready,
    Blocked,
}

async fn exercise_observation(replacement: Replacement) {
    let root = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let host = AgentHost::start_external(id.to_string()).unwrap();
    let stores = SessionStores::new(root.path().to_owned());
    let lease = stores.open(id).await.unwrap();
    lease.attach(&host).await.unwrap();

    let backend = ExecutorCommandBackend::local(root.path()).unwrap();
    let workspace = ToolWorkspace::new(AgentWorkspace::local(backend.binding().root()));
    let archive = Archive(root.path().join("captures"));
    std::fs::create_dir(&archive.0).unwrap();
    let resources = ResourceAccess::new(archive.clone());
    let shell = backend.environment().shell;
    let domains = Arc::new(ThreadExecutionDomains::single(
        workspace,
        ExecutionDomainLease::new(backend.binding(), "local", None).with_commands(
            Arc::new(backend),
            shell,
            Arc::new(archive),
        ),
        "Workspace",
        Some("local".into()),
    ));
    let manager = Arc::new(CommandProcessManager::unbound());
    let lua = LuaTool::new().with_processes(manager.clone(), domains.clone(), resources.clone());
    let definition = domains.exec_definition();
    let prepared = prepare_registration("exec", &definition, ToolCallPolicy::DirectOnly).unwrap();
    let exec =
        ThreadExecTool::from_process_manager(manager, domains, definition).registration(prepared);
    host.set_resources(resources).await.unwrap();
    host.register_tools(vec![lua.registration().unwrap(), exec])
        .await
        .unwrap();

    let current_path = super::paths(root.path(), id).current();
    if replacement == Replacement::Blocked {
        std::fs::remove_file(&current_path).unwrap();
        std::fs::create_dir(&current_path).unwrap();
    }
    let receipt = host
        .submit_external(
            ExternalProgram {
                input: OpaquePayload::text(
                    r#"
                local pid = tools.exec({command = "cat; printf err >&2", interactive = true})
                assert(type(pid) == "string" and proc.ps({pid=pid}).pid == pid)
                assert(proc.write(pid, 0, "hello").writtenBytes == 5)
                proc.close(pid, 0)
                local result = proc.wait(pid)
                assert(result.code == 0 and result.stdout == "hello" and result.stderr == "err")
                assert(proc.read(pid, 1).data == "hello")
                assert(proc.read(pid, 2).data == "err")
                print(result.stdout .. "/" .. result.stderr)
            "#,
                ),
                client_request_id: Some("observation".into()),
                prompt_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let result = tokio::time::timeout(Duration::from_secs(15), {
        host.wait_task(&receipt.id, CancellationToken::new())
    })
    .await
    .unwrap()
    .unwrap();
    match replacement {
        Replacement::Ready => {
            assert!(
                matches!(result.outcome, ToolOutcome::Succeeded),
                "{result:?}"
            );
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&current_path).unwrap()).unwrap();
            // 成功的 Lua wait 已经过写入屏障；无需额外 save_current。
            assert!(
                saved["state"]["lastProcessObservationRevision"]
                    .as_u64()
                    .is_some()
                    || saved["state"]["pendingProcessNotices"]
                        .as_array()
                        .is_some_and(|notices| notices
                            .iter()
                            .any(|notice| notice["receivedBy"].is_object()))
            );
        }
        Replacement::Blocked => {
            assert!(
                matches!(result.outcome, ToolOutcome::Failed(_)),
                "{result:?}"
            );
            std::fs::remove_dir(&current_path).unwrap();
            lease.save_current().await.unwrap();
            let current = lease.load_state().await.unwrap().unwrap().into_current();
            assert_eq!(current.last_process_observation_revision(), None);
        }
    }
    let view = host.snapshot();
    let pid = view
        .tasks
        .values()
        .chain(view.terminal_tasks.iter())
        .find(|task| task.kind == any_agent::thread::task::TaskKind::Process)
        .expect("进程保留可查询的终态")
        .id
        .clone();
    lease.close().await.unwrap();
    let reopened = stores.open(id).await.unwrap();
    let saved = reopened.load_state().await.unwrap().unwrap().into_current();
    let restored = saved.activate_paused(&id.to_string()).unwrap();
    if replacement == Replacement::Ready {
        assert!(
            restored
                .state
                .inbox
                .iter()
                .all(|report| report.message.source_id != pid)
        );
    }
    reopened.close().await.unwrap();
}
