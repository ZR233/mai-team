//! 使用真实 Registration、RuntimeTool、CallContext 与 SDK 工具；仅物理 Docker CLI 使用测试替身。

use super::*;
use any_agent::{
    context::{OpaquePayload, ResourceReference, content_hash},
    thread::cold::{ColdStoreError, OutputRetryOutcome, OutputStorageFault, StorageFaultKind},
    tool::opaque::{CallContext, RuntimeTool, ToolError},
};
use mai_docker::{DockerClient, DockerProcessInvocation, DockerProcessOwner, ProcessCapturePaths};
use pl_tool_command::process::{InputTarget, ProcessInput};
use pl_tool_filesystem::{FileStat, StatBackend, StatRequest};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
struct Processes {
    owner: DockerProcessOwner,
    files: Arc<tempfile::TempDir>,
}

impl Processes {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let files = Arc::new(tempfile::tempdir().unwrap());
        let binary = files.path().join("docker");
        std::fs::write(
            &binary,
            r#"#!/bin/sh
test "$1" = exec || exit 91
shift
while test "$#" -gt 0; do
  case "$1" in
    -i) shift ;;
    -w) cd "$2" || exit 92; shift 2 ;;
    container) shift; break ;;
    *) exit 93 ;;
  esac
done
exec "$@"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            owner: DockerProcessOwner::new(
                DockerClient::new_with_binary("unused", binary.to_string_lossy()),
                "container",
            ),
            files,
        }
    }
}

impl CommandCapabilities for Processes {
    type Executor = DockerProcessInvocation;
    type Input = DockerProcessOwner;
    fn invocation(&self, receipt: String) -> Self::Executor {
        let root = self.files.path().join(&receipt);
        self.owner
            .invocation(
                receipt,
                ProcessCapturePaths {
                    stdout: root.join("stdout"),
                    stderr: root.join("stderr"),
                    model_stdout: root.join("model-stdout"),
                    model_stderr: root.join("model-stderr"),
                },
            )
            .unwrap()
    }
    fn input(&self) -> Self::Input {
        self.owner.clone()
    }
}

#[derive(Debug)]
struct Archive {
    root: tempfile::TempDir,
    fail_once: AtomicBool,
}

impl Archive {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            root: tempfile::tempdir().unwrap(),
            fail_once: AtomicBool::new(false),
        })
    }
}

impl CommandCaptureArchive for Archive {
    async fn retain(
        &self,
        source: &Path,
        confirmed_bytes: u64,
    ) -> Result<ResourceReference, ToolError> {
        if self.fail_once.swap(false, Ordering::AcqRel) {
            return Err(ToolError::new(OutputStorageFault::new(
                StorageFaultKind::BlobFailed,
                Arc::new(ColdStoreError {
                    source: Box::new(std::io::Error::other("受控归档失败")),
                }),
            )));
        }
        let bytes = tokio::fs::read(source).await.map_err(ToolError::new)?;
        assert_eq!(bytes.len() as u64, confirmed_bytes);
        let digest = content_hash(&bytes);
        tokio::fs::write(self.root.path().join(digest.replace(':', "-")), &bytes)
            .await
            .map_err(ToolError::new)?;
        ResourceReference::new(
            format!("proof:{digest}"),
            digest,
            confirmed_bytes,
            "application/octet-stream".into(),
        )
        .map_err(ToolError::new)
    }
}

fn context(call: &str) -> CallContext {
    CallContext {
        grant: Default::default(),
        context: Default::default(),
        history_fence: 0,
        model_projection: None,
        tasks: None,
        thread_id: "thread".into(),
        turn_id: format!("turn-{call}"),
        call_id: call.into(),
        cancellation: CancellationToken::new(),
        extensions: Arc::new(BTreeMap::new()),
        catalog: Arc::from([]),
        extension_sequence: 0,
    }
}

fn json_input(value: Value) -> OpaquePayload {
    OpaquePayload::new("application/json", 1, value.to_string()).unwrap()
}

#[tokio::test]
async fn real_registration_and_runtime_tool_use_each_calls_identity_and_cancellation() {
    let processes = Processes::new();
    let archive = Archive::new();
    let workspace = MaiWorkspaceAccess::confined(processes.files.path().to_owned());
    let registrations: Vec<Registration> =
        command_registrations(processes.clone(), archive.clone(), workspace.clone()).unwrap();
    assert_eq!(
        registrations
            .iter()
            .map(Registration::tool_id)
            .collect::<Vec<_>>(),
        ["exec_command", "write_stdin"]
    );
    assert!(
        registrations[0]
            .declaration()
            .definition
            .output_schema()
            .is_some()
    );
    let tool: RuntimeTool =
        RuntimeTool::new(command::ExecBinding::new(processes, archive, workspace));
    for (call_id, text) in [("first", "alpha"), ("second", "beta")] {
        let output = tool
            .execute(
                json_input(json!({"command": format!("printf {text}")})),
                context(call_id),
            )
            .await
            .unwrap();
        assert_eq!(output.data().unwrap()["taskId"], call_id);
        assert_eq!(output.data().unwrap()["stdout"], text);
        assert_eq!(output.data().unwrap()["outputArtifacts"], json!([]));
        assert!(output.details().unwrap()["command"]["stdoutResource"].is_object());
    }
    let cancelled = context("cancelled");
    cancelled.cancellation.cancel();
    assert!(
        tool.execute(json_input(json!({"command":"printf forbidden"})), cancelled)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn stdin_uses_the_original_exec_receipt_and_its_own_call_context() {
    let processes = Processes::new();
    let workspace = MaiWorkspaceAccess::confined(processes.files.path().to_owned());
    let exec: RuntimeTool = RuntimeTool::new(command::ExecBinding::new(
        processes.clone(),
        Archive::new(),
        workspace.clone(),
    ));
    let stdin: RuntimeTool =
        RuntimeTool::new(command::StdinBinding::new(processes.clone(), workspace));
    let running = tokio::spawn(async move {
        exec.execute(
            json_input(json!({"command":"cat","interactive":true})),
            context("exec-receipt"),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if matches!(
                processes.owner.resolve("exec-receipt", false),
                Ok(InputTarget::Live(_))
            ) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let output = stdin
        .execute(
            json_input(json!({
                "taskId":"exec-receipt", "chars":"共享进程", "closeStdin":true,
            })),
            context("input-receipt"),
        )
        .await
        .unwrap();
    assert_eq!(
        output.data().unwrap(),
        &json!({
            "taskId":"input-receipt", "targetTaskId":"exec-receipt",
            "inputReceipt":{"acceptedBytes":12,"closeState":"closed","outcome":"complete","detail":null},
        })
    );
    assert_eq!(
        running.await.unwrap().unwrap().data().unwrap()["stdout"],
        "共享进程"
    );
}

#[tokio::test]
async fn archive_fault_keeps_observed_output_and_retries_original_bytes_without_reexecution() {
    let processes = Processes::new();
    let archive = Archive::new();
    archive.fail_once.store(true, Ordering::Release);
    let workspace = MaiWorkspaceAccess::confined(processes.files.path().to_owned());
    let marker = processes.files.path().join("runs");
    let exec: RuntimeTool =
        RuntimeTool::new(command::ExecBinding::new(processes, archive, workspace));
    let command = format!(
        "printf x >> {}; printf retained",
        mai_docker::shell_quote_word(marker.to_str().unwrap())
    );
    let error = exec
        .execute(json_input(json!({"command":command})), context("original"))
        .await
        .unwrap_err();
    assert_eq!(
        error.observed_output().unwrap().data().unwrap()["stdout"],
        "retained"
    );
    let fault = error.source.downcast_ref::<OutputStorageFault>().unwrap();
    assert_eq!(fault.kind, StorageFaultKind::BlobFailed);
    let obligation = fault.obligation.as_ref().unwrap();
    assert_eq!(obligation.received_bytes(), 8);
    assert!(matches!(
        obligation.retry().await.unwrap(),
        OutputRetryOutcome::StoredWithRepair(_)
    ));
    assert_eq!(std::fs::read(marker).unwrap(), b"x");
}

#[derive(Debug, Clone)]
struct Files(Arc<Mutex<BTreeMap<String, String>>>);
impl Files {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(BTreeMap::from([
            ("a".into(), "甲\n乙\n丙\n".into()),
            ("b".into(), "other".into()),
            ("c".into(), "last".into()),
        ]))))
    }
}
impl StatBackend for Files {
    type Error = std::io::Error;
    async fn stat_optional(&self, request: StatRequest) -> Result<Option<FileStat>, Self::Error> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&request.path)
            .map(|content| FileStat {
                path: request.path,
                is_file: true,
                is_dir: false,
                len: Some(content.len() as u64),
                readonly: None,
                modified_at: None,
            }))
    }
}
impl files::WorkspaceFileReader for Files {
    fn default_cwd(&self) -> &str {
        "/workspace"
    }
    async fn read_text(
        &self,
        request: files::WorkspaceFileReadRequest,
    ) -> Result<String, Self::Error> {
        self.0
            .lock()
            .unwrap()
            .get(&request.path)
            .cloned()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }
    async fn list(
        &self,
        request: files::WorkspaceFileListRequest,
    ) -> Result<files::WorkspaceFileListResult, Self::Error> {
        let files = self
            .0
            .lock()
            .unwrap()
            .keys()
            .take(request.max_files)
            .cloned()
            .collect::<Vec<_>>();
        Ok(files::WorkspaceFileListResult {
            truncated: self.0.lock().unwrap().len() > files.len(),
            files,
        })
    }
}
impl pl_patch::PatchPathDisplay for Files {
    fn display_path(&self, path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }
}
impl pl_patch::PatchBackend for Files {
    async fn resolve_existing<'a>(
        &'a self,
        path: &'a str,
    ) -> pl_patch::PatchResult<std::path::PathBuf> {
        if self.0.lock().unwrap().contains_key(path) {
            Ok(path.into())
        } else {
            Err(pl_patch::PatchError::new("文件不存在"))
        }
    }
    async fn resolve_for_write<'a>(
        &'a self,
        path: &'a str,
    ) -> pl_patch::PatchResult<std::path::PathBuf> {
        if path.starts_with('/') || path.split('/').any(|part| part == "..") {
            Err(pl_patch::PatchError::new("路径超出测试工作区"))
        } else {
            Ok(path.into())
        }
    }
    async fn reject_symlink_write<'a>(&'a self, _path: &'a Path) -> pl_patch::PatchResult<()> {
        Ok(())
    }
    async fn ensure_file<'a>(&'a self, path: &'a Path) -> pl_patch::PatchResult<()> {
        self.resolve_existing(path.to_str().unwrap())
            .await
            .map(|_| ())
    }
    async fn read_to_string<'a>(&'a self, path: &'a Path) -> pl_patch::PatchResult<String> {
        self.0
            .lock()
            .unwrap()
            .get(path.to_str().unwrap())
            .cloned()
            .ok_or_else(|| pl_patch::PatchError::new("文件不存在"))
    }
    async fn read_optional_text<'a>(
        &'a self,
        path: &'a Path,
    ) -> pl_patch::PatchResult<Option<String>> {
        Ok(self.0.lock().unwrap().get(path.to_str().unwrap()).cloned())
    }
    async fn create_parent_dirs<'a>(&'a self, _path: &'a Path) -> pl_patch::PatchResult<()> {
        Ok(())
    }
    async fn write_text<'a>(
        &'a self,
        path: &'a Path,
        content: &'a str,
    ) -> pl_patch::PatchResult<()> {
        self.0
            .lock()
            .unwrap()
            .insert(path.to_str().unwrap().into(), content.into());
        Ok(())
    }
    async fn remove_file<'a>(&'a self, path: &'a Path) -> pl_patch::PatchResult<()> {
        self.0.lock().unwrap().remove(path.to_str().unwrap());
        Ok(())
    }
}

fn read_tool(files: Arc<Files>, workspace: MaiWorkspaceAccess) -> RuntimeTool {
    RuntimeTool::new(
        any_agent::binding::prepare_native_tool::<file_tools::ReadBinding<Files>>()
            .unwrap()
            .attach(file_tools::ReadBinding::new(files, workspace)),
    )
}

#[tokio::test]
async fn typed_read_preserves_source_lines_full_content_hash_and_schema_errors() {
    let files = Arc::new(Files::new());
    let workspace = MaiWorkspaceAccess::confined("/workspace".into());
    let tool = read_tool(files, workspace);
    let first = tool
        .execute(
            json_input(json!({"path":"a","maxLines":2})),
            context("page-a"),
        )
        .await
        .unwrap();
    assert_eq!(
        first.data().unwrap(),
        &json!({
            "path":"a","startLine":1,"endLine":2,"nextStartLine":3,
            "contentHash":content_hash("甲\n乙\n丙\n".as_bytes()),"text":"甲\n乙\n",
        })
    );
    let second = tool
        .execute(
            json_input(json!({"path":"a","startLine":3,"maxLines":2})),
            context("page-b"),
        )
        .await
        .unwrap();
    assert_eq!(second.data().unwrap()["text"], "丙\n");
    assert_eq!(second.data().unwrap()["nextStartLine"], Value::Null);
    let after_end = tool
        .execute(
            json_input(json!({"path":"a","startLine":220,"maxLines":140})),
            context("after-end"),
        )
        .await
        .unwrap();
    assert_eq!(
        after_end.data().unwrap(),
        &json!({
            "path":"a","startLine":220,"endLine":3,"nextStartLine":null,
            "contentHash":content_hash("甲\n乙\n丙\n".as_bytes()),"text":"",
        })
    );
    assert!(
        tool.execute(
            json_input(json!({"path":"a","startLine":0})),
            context("invalid")
        )
        .await
        .is_err()
    );
    assert!(
        tool.execute(
            json_input(json!({"path":"a","maxLines":0})),
            context("zero-lines")
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn typed_read_limits_preview_bytes_instead_of_line_count() {
    let compact = "短行\n".repeat(750);
    let escaped_line = format!("{}\n", "\\é\" \u{001b}".repeat(8));
    let large = escaped_line.repeat(750);
    let files = Arc::new(Files::new());
    files.0.lock().unwrap().extend([
        ("compact".into(), compact.clone()),
        ("large".into(), large.clone()),
    ]);
    let tool = read_tool(files, MaiWorkspaceAccess::confined("/workspace".into()));
    let all = tool
        .execute(
            json_input(json!({"path":"compact","maxLines":1000})),
            context("over-500-lines"),
        )
        .await
        .unwrap();
    assert_eq!(
        all.data().unwrap(),
        &json!({
            "path":"compact","startLine":1,"endLine":750,"nextStartLine":null,
            "contentHash":content_hash(compact.as_bytes()),"text":compact,
        })
    );

    let first = tool
        .execute(
            json_input(json!({"path":"large","maxLines":1000})),
            context("byte-page-one"),
        )
        .await
        .unwrap();
    let first = first.data().unwrap();
    let next = first["nextStartLine"].as_u64().unwrap();
    let second = tool
        .execute(
            json_input(json!({"path":"large","startLine":next,"maxLines":1000})),
            context("byte-page-two"),
        )
        .await
        .unwrap();
    let second = second.data().unwrap();
    let merged = format!(
        "{}{}",
        first["text"].as_str().unwrap(),
        second["text"].as_str().unwrap()
    );
    assert_eq!(merged, large);
    assert_eq!(
        (
            first["endLine"].as_u64().unwrap() + 1,
            &first["contentHash"],
            &second["nextStartLine"],
        ),
        (next, &second["contentHash"], &Value::Null)
    );
    assert!(first.to_string().len() <= 64 * 1024);
    assert!(second.to_string().len() <= 64 * 1024);
}

#[tokio::test]
async fn list_cursor_pages_keep_hashes_and_invalidate_on_mutation() {
    let files = Arc::new(Files::new());
    let workspace = MaiWorkspaceAccess::confined("/workspace".into());
    let registrations: Vec<Registration> =
        workspace_file_registrations(files.clone(), workspace.clone()).unwrap();
    assert_eq!(
        registrations
            .iter()
            .map(Registration::tool_id)
            .collect::<Vec<_>>(),
        ["read_file", "list_files", "apply_patch"]
    );
    let tool: RuntimeTool = RuntimeTool::new(
        any_agent::binding::prepare_native_tool::<file_tools::ListBinding<Files>>()
            .unwrap()
            .attach(file_tools::ListBinding::new(files, workspace.clone())),
    );
    let first = tool
        .execute(json_input(json!({"limit":1})), context("list-a"))
        .await
        .unwrap();
    let cursor = first.data().unwrap()["nextCursor"].clone();
    let second = tool
        .execute(
            json_input(json!({"limit":2,"cursor":cursor})),
            context("list-b"),
        )
        .await
        .unwrap();
    assert_eq!(second.data().unwrap()["files"], json!(["b", "c"]));
    assert_eq!(
        second.data().unwrap()["resultHash"],
        content_hash(br#"["b","c"]"#)
    );
    workspace.invalidate_cursors();
    assert!(
        tool.execute(
            json_input(json!({"limit":1,"cursor":cursor})),
            context("stale")
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn readonly_and_revoked_shared_authorization_prevent_patch_and_new_calls() {
    let files = Arc::new(Files::new());
    let workspace = MaiWorkspaceAccess::readonly("/workspace".into());
    let git_authority = workspace.authorization();
    assert!(git_authority.same_instance(&workspace.clone().authorization()));
    let patch: RuntimeTool = RuntimeTool::new(file_tools::PatchBinding::new(
        files.clone(),
        workspace.clone(),
    ));
    let input = OpaquePayload::new(
        "text/plain",
        1,
        "*** Begin Patch\n*** Add File: a\n+x\n*** End Patch",
    )
    .unwrap();
    assert!(patch.execute(input, context("readonly")).await.is_err());
    assert_eq!(files.0.lock().unwrap().get("a").unwrap(), "甲\n乙\n丙\n");
    let read = read_tool(files, workspace);
    assert!(
        read.execute(json_input(json!({"path":"a"})), context("allowed"))
            .await
            .is_ok()
    );
    git_authority.revoke();
    assert!(
        read.execute(json_input(json!({"path":"a"})), context("revoked"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn grammar_patch_uses_real_sdk_and_shared_patch_algorithm() {
    let files = Arc::new(Files::new());
    let workspace = MaiWorkspaceAccess::confined("/workspace".into());
    let tool: RuntimeTool =
        RuntimeTool::new(file_tools::PatchBinding::new(files.clone(), workspace));
    let raw =
        "*** Begin Patch\n*** Domain: workspace\n*** Add File: d\n+created by SDK\n*** End Patch";
    let output = tool
        .execute(
            OpaquePayload::new("text/plain", 1, raw).unwrap(),
            context("patch"),
        )
        .await
        .unwrap();
    assert_eq!(output.data().unwrap()["added"], json!(["d"]));
    assert_eq!(files.0.lock().unwrap()["d"], "created by SDK\n");
    let foreign = "*** Begin Patch\n*** Domain: host\n*** Add File: forbidden\n+x\n*** End Patch";
    let error = tool
        .execute(
            OpaquePayload::new("text/plain", 1, foreign).unwrap(),
            context("foreign"),
        )
        .await
        .unwrap_err();
    assert!(
        error.observed_output().unwrap().data().unwrap()["applied_changes"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(!files.0.lock().unwrap().contains_key("forbidden"));
}
