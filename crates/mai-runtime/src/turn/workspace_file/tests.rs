use std::sync::Arc;

use mai_protocol::{AppliedReference, AppliedReferenceSnapshot, ReferenceAccess, SourceProvenance};
use pl_agent_tool::typed::TypedTool;
use pl_tool::{invocation::WorkspaceInvocation, workspace::ToolWorkspace};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    read_tools::{ListFiles, ReadFile},
    *,
};

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    reference: PathBuf,
    project: PathBuf,
    outside: PathBuf,
    executor: Executor,
    lease: Arc<AgentEnvironmentLease>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("workspace");
        let reference = directory.path().join("references/source");
        let project = directory.path().join("project/repo");
        let outside = directory.path().join("private");
        for path in [&root, &reference, &project, &outside] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::create_dir_all(root.join("docs")).unwrap();
        for (name, content) in [
            ("a.rs", "one\n二\r\nthree\n"),
            ("b.rs", "b"),
            ("c.txt", "c"),
            ("empty", ""),
        ] {
            std::fs::write(root.join("docs").join(name), content).unwrap();
        }
        for path in [&reference, &project, &outside] {
            std::fs::write(path.join("data.txt"), "source\n").unwrap();
        }
        let lease = Arc::new(AgentEnvironmentLease::new(
            Uuid::new_v4(),
            "local-file-fixture",
            Uuid::new_v4(),
            Arc::new(AppliedReferenceSnapshot {
                project_id: Uuid::new_v4(),
                configuration_revision: 1,
                fingerprint: "frozen-source".into(),
                observed_at: mai_protocol::now(),
                references: vec![AppliedReference {
                    binding_id: Uuid::new_v4(),
                    source_id: Uuid::new_v4(),
                    name: "测试参考".into(),
                    revision_label: "fixed".into(),
                    version: "fixed".into(),
                    alias: "source".into(),
                    container_path: reference.to_str().unwrap().into(),
                    host_path: reference.to_str().unwrap().into(),
                    tree_digest: "fixed".into(),
                    provenance: SourceProvenance::directory_snapshot(),
                    source_device: 0,
                    source_inode: 0,
                    description: "冻结读取根".into(),
                    access: ReferenceAccess::ReadOnly,
                }],
            }),
        ));
        Self {
            _directory: directory,
            root,
            reference,
            project,
            outside,
            lease,
            executor: Executor::local().unwrap(),
        }
    }

    fn backend(&self, workspace: &AgentWorkspace) -> Arc<MaiWorkspaceFileBackend> {
        Arc::new(
            MaiWorkspaceFileBackend::new(
                self.executor.clone(),
                self.lease.clone(),
                workspace,
                Some(&self.project),
            )
            .unwrap(),
        )
    }
}

fn context() -> WorkspaceInvocation {
    WorkspaceInvocation {
        owner_id: "file-test".into(),
        call_id: "file-call".into(),
        cancellation: CancellationToken::new(),
        grant: Default::default(),
        tasks: None,
    }
}

use tokio_util::sync::CancellationToken;

async fn read(backend: &Arc<MaiWorkspaceFileBackend>, input: Value) -> pl_protocol::Result<Value> {
    let result = ReadFile(backend.clone())
        .execute(serde_json::from_value(input)?, context())
        .await?;
    Ok(serde_json::to_value(result)?)
}

async fn list(backend: &Arc<MaiWorkspaceFileBackend>, input: Value) -> pl_protocol::Result<Value> {
    let result = ListFiles(backend.clone())
        .execute(serde_json::from_value(input)?, context())
        .await?;
    Ok(serde_json::to_value(result)?)
}

#[tokio::test]
async fn read_file_preserves_source_lines_hash_and_range_validation() {
    let fixture = Fixture::new();
    let backend = fixture.backend(&AgentWorkspace::confined(
        fixture.root.clone(),
        WorkspaceMutability::ReadWrite,
    ));
    assert_eq!(
        read(
            &backend,
            json!({"path":"a.rs","cwd":"docs","startLine":2,"maxLines":1})
        )
        .await
        .unwrap(),
        json!({
            "path":"a.rs","startLine":2,"endLine":2,"nextStartLine":3,
            "contentHash":pl_core::context::content_hash("one\n二\r\nthree\n".as_bytes()),"text":"二\r\n"
        })
    );
    assert_eq!(
        read(&backend, json!({"path":"docs/empty"})).await.unwrap(),
        json!({
            "path":"docs/empty","startLine":1,"endLine":0,"nextStartLine":null,
            "contentHash":pl_core::context::content_hash(b""),"text":""
        })
    );
    assert!(
        read(&backend, json!({"path":"docs/a.rs","startLine":0}))
            .await
            .is_err()
    );
    assert!(
        read(&backend, json!({"path":"docs/a.rs","startLine":6}))
            .await
            .is_err()
    );
    assert!(
        read(&backend, json!({"path":"docs/a.rs","maxLines":501}))
            .await
            .is_err()
    );
    assert!(read(&backend, json!({"path":"docs"})).await.is_err());
    fixture.executor.close().await.unwrap();
}

#[tokio::test]
async fn list_files_preserves_filtering_pagination_and_missing_directory_behavior() {
    let fixture = Fixture::new();
    for hidden in [".git", "target", "node_modules"] {
        std::fs::create_dir(fixture.root.join(hidden)).unwrap();
        std::fs::write(fixture.root.join(hidden).join("hidden.rs"), "hidden").unwrap();
    }
    let backend = fixture.backend(&AgentWorkspace::confined(
        fixture.root.clone(),
        WorkspaceMutability::ReadWrite,
    ));
    let first = list(&backend, json!({"path":"docs","glob":"**/*.rs","limit":1}))
        .await
        .unwrap();
    assert_eq!(first["files"], json!(["docs/a.rs"]));
    let next = first["nextCursor"].as_str().unwrap();
    let second = list(
        &backend,
        json!({"path":"docs","glob":"**/*.rs","limit":2,"cursor":next}),
    )
    .await
    .unwrap();
    assert_eq!(second["files"], json!(["docs/b.rs"]));
    assert_eq!(second["nextCursor"], Value::Null);
    assert!(
        list(
            &backend,
            json!({"path":"docs","glob":"*.txt","cursor":next})
        )
        .await
        .is_err()
    );
    std::fs::write(fixture.root.join("docs/aa.rs"), "new").unwrap();
    let reset = list(
        &backend,
        json!({"path":"docs","glob":"**/*.rs","limit":1,"cursor":next}),
    )
    .await
    .unwrap();
    assert_eq!(
        (reset["cursorReset"].clone(), reset["files"].clone()),
        (json!(true), json!(["docs/a.rs"]))
    );
    assert_eq!(
        list(&backend, json!({"path":"absent"})).await.unwrap()["files"],
        json!([])
    );
    let all = list(&backend, json!({"glob":"**/*.rs","includeDirs":true}))
        .await
        .unwrap();
    assert_eq!(
        all["files"],
        json!(["docs/a.rs", "docs/aa.rs", "docs/b.rs"])
    );
    fixture.executor.close().await.unwrap();
}

#[tokio::test]
async fn read_domains_are_independent_of_write_policy_and_reject_unrelated_roots() {
    let fixture = Fixture::new();
    for workspace in [
        AgentWorkspace::confined(fixture.root.clone(), WorkspaceMutability::ReadOnly),
        AgentWorkspace::directory(
            fixture.root.clone(),
            Some(vec![fixture.root.join("writable")]),
        ),
        AgentWorkspace::local(fixture.root.clone()),
    ] {
        let backend = fixture.backend(&workspace);
        assert_eq!(
            read(&backend, json!({"path":"docs/b.rs"})).await.unwrap()["text"],
            json!("b")
        );
        for root in [&fixture.reference, &fixture.project] {
            assert_eq!(
                read(&backend, json!({"path":root.join("data.txt")}))
                    .await
                    .unwrap()["text"],
                json!("source\n")
            );
            assert_eq!(
                list(&backend, json!({"path":root})).await.unwrap()["files"],
                json!([root.join("data.txt")])
            );
        }
        assert!(
            read(&backend, json!({"path":fixture.outside.join("data.txt")}))
                .await
                .is_err()
        );
        assert!(
            list(&backend, json!({"path":fixture.outside}))
                .await
                .is_err()
        );
        assert!(
            read(&backend, json!({"path":"../private/data.txt"}))
                .await
                .is_err()
        );
        assert!(list(&backend, json!({"path":"../private"})).await.is_err());
        let read_only = workspace.mutability() == WorkspaceMutability::ReadOnly;
        let registrations = crate::turn::tool_sets::workspace_file_registrations(
            backend,
            ToolWorkspace::new(workspace),
        )
        .unwrap();
        assert_eq!(
            registrations
                .iter()
                .map(pl_core::tool::opaque::Registration::tool_id)
                .collect::<Vec<_>>(),
            if read_only {
                vec!["read_file", "list_files"]
            } else {
                vec!["read_file", "list_files", "apply_patch"]
            }
        );
    }
    let no_project = Arc::new(
        MaiWorkspaceFileBackend::new(
            fixture.executor.clone(),
            fixture.lease.clone(),
            &AgentWorkspace::confined(fixture.root.clone(), WorkspaceMutability::ReadOnly),
            None,
        )
        .unwrap(),
    );
    assert!(
        read(
            &no_project,
            json!({"path":fixture.project.join("data.txt")})
        )
        .await
        .is_err()
    );
    assert!(
        list(&no_project, json!({"path":fixture.project}))
            .await
            .is_err()
    );
    fixture.executor.close().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn read_and_list_reject_symlink_paths_and_revoked_generations() {
    let fixture = Fixture::new();
    let backend = fixture.backend(&AgentWorkspace::confined(
        fixture.root.clone(),
        WorkspaceMutability::ReadOnly,
    ));
    for (target, name) in [
        (&fixture.outside, "outside-link"),
        (&fixture.reference, "reference-link"),
        (&fixture.root.join("docs"), "inside-link"),
    ] {
        std::os::unix::fs::symlink(target, fixture.root.join(name)).unwrap();
        assert!(list(&backend, json!({"path":name})).await.is_err());
        assert!(
            read(&backend, json!({"path":format!("{name}/{}", if name == "inside-link" { "b.rs" } else { "data.txt" })}))
                .await
                .is_err()
        );
    }
    std::os::unix::fs::symlink(
        fixture.root.join("docs/b.rs"),
        fixture.root.join("file-link"),
    )
    .unwrap();
    assert!(read(&backend, json!({"path":"file-link"})).await.is_err());
    let visible = list(&backend, json!({"includeDirs":true})).await.unwrap();
    assert_eq!(
        visible["files"],
        json!([
            "docs/",
            "docs/a.rs",
            "docs/b.rs",
            "docs/c.txt",
            "docs/empty"
        ])
    );
    assert!(
        backend
            .write_text(WorkspaceFileWriteRequest {
                mode: pl_tool::workspace::WriteMode::Create,
                path: "new".into(),
                cwd: None,
                content: "no".into()
            })
            .await
            .is_err()
    );
    fixture.lease.revoke();
    assert!(read(&backend, json!({"path":"docs/a.rs"})).await.is_err());
    assert!(list(&backend, json!({})).await.is_err());
    fixture.executor.close().await.unwrap();
}
