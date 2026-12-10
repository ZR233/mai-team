//! 通过公开工具边界验证 Mai 依赖的 SDK 笔记契约，不复制笔记实现。

use std::{collections::BTreeMap, sync::Arc};

use any_agent::{
    binding::{ToolError, ToolOutput},
    context::OpaquePayload,
    thread::extensions::ExtensionRecord,
    tool::opaque::CallContext,
};
use pl_agent_tool::Tool;
use pl_tool_session_note::{NoteTool, SessionNoteToolKind};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

async fn execute(
    kind: SessionNoteToolKind,
    args: Value,
    saved: (u64, &str),
) -> Result<ToolOutput, ToolError> {
    let (revision, content) = saved;
    // 与升级前相同的 Markdown 扩展格式和版本，不能靠重新初始化绕过兼容性。
    let records = BTreeMap::from([(
        "pl.tool.session-note".to_owned(),
        ExtensionRecord {
            revision,
            payload: OpaquePayload::new("pl.tool.session-note", 1, content).unwrap(),
        },
    )]);
    let context = CallContext {
        thread_id: "mai-review-note-contract".into(),
        turn_id: "turn-1".into(),
        call_id: "call-1".into(),
        cancellation: Default::default(),
        grant: Default::default(),
        context: Default::default(),
        history_fence: 0,
        model_projection: None,
        extensions: Arc::new(records),
        extension_sequence: revision,
        tasks: None,
        catalog: Arc::from([]),
    };
    NoteTool::new(kind, kind.declaration())
        .execute(
            OpaquePayload::new("application/json", 1, args.to_string()).unwrap(),
            context,
        )
        .await
}

#[tokio::test]
async fn legacy_note_reads_completely_at_fixed_revision_without_null_eof() {
    for (content, page_size, expected_pages) in [
        ("审查台账\nhead: abc\n", 500, 1),
        ("甲\n乙\n丙\n丁\n戊\n", 2, 3),
    ] {
        let mut args = json!({"maxLines": page_size, "expectedRevision": 7});
        let mut text = String::new();
        let mut revisions = Vec::new();
        loop {
            assert!(revisions.len() < 10, "分页必须有界且前进");
            let output = execute(SessionNoteToolKind::Read, args.clone(), (7, content))
                .await
                .unwrap();
            let page = output.data().unwrap();
            text.push_str(page["text"].as_str().unwrap());
            revisions.push(page["revision"].clone());
            let Some(next) = page.get("nextStartLine") else {
                break;
            };
            let next = next.as_u64().expect("非末页必须给出数字游标，不能给 null");
            assert!(next > args["startLine"].as_u64().unwrap_or(1));
            args["startLine"] = json!(next);
        }
        assert_eq!(
            json!({"text": text, "revisions": revisions}),
            json!({"text": content, "revisions": vec![7; expected_pages]}),
        );
    }
}

#[tokio::test]
async fn search_omits_final_cursor_and_reports_stale_cursor_structurally() {
    let content = "hit 1\nmiss\nhit 2\nhit 3\n";
    let first = execute(
        SessionNoteToolKind::Search,
        json!({"query": "hit", "limit": 2}),
        (7, content),
    )
    .await
    .unwrap();
    let cursor = first.data().unwrap()["nextCursor"].as_str().unwrap();
    let args = json!({"query": "hit", "limit": 2, "cursor": cursor});
    let second = execute(SessionNoteToolKind::Search, args.clone(), (7, content))
        .await
        .unwrap();
    assert_eq!(
        json!({
            "counts": [first.data().unwrap()["count"], second.data().unwrap()["count"]],
            "hasFinalCursor": second.data().unwrap().get("nextCursor").is_some()
        }),
        json!({"counts": [2, 1], "hasFinalCursor": false}),
    );
    let error = execute(SessionNoteToolKind::Search, args, (8, content))
        .await
        .unwrap_err();
    let diagnostic = error.diagnostic();
    assert_eq!(
        json!({"code": diagnostic.code, "path": diagnostic.path}),
        json!({"code": "stale_cursor", "path": "cursor"}),
    );
}

#[tokio::test]
async fn deterministic_rejections_use_codes_and_paths_not_english_messages() {
    let missing_context =
        "*** Begin Patch\n*** Update File: session-note.md\n@@\n-absent\n+changed\n*** End Patch";
    for (kind, args, code, path) in [
        (
            SessionNoteToolKind::Read,
            json!({"startLine": null}),
            "invalid_argument",
            "startLine",
        ),
        (
            SessionNoteToolKind::Search,
            json!({"query": "hit", "cursor": null}),
            "invalid_argument",
            "cursor",
        ),
        (
            SessionNoteToolKind::ApplyPatch,
            json!({"expectedRevision": 6, "patch": missing_context}),
            "revision_mismatch",
            "expectedRevision",
        ),
        (
            SessionNoteToolKind::ApplyPatch,
            json!({"expectedRevision": 7, "patch": missing_context}),
            "patch_failed",
            "patch",
        ),
    ] {
        let error = execute(kind, args, (7, "existing\n")).await.unwrap_err();
        let diagnostic = error.diagnostic();
        assert_eq!(
            json!({"code": diagnostic.code, "path": diagnostic.path}),
            json!({"code": code, "path": path}),
        );
    }
}

#[tokio::test]
async fn unchanged_write_and_patch_are_success_without_extension_mutations() {
    for (kind, args) in [
        (
            SessionNoteToolKind::Write,
            json!({"expectedRevision": 7, "content": "same\n"}),
        ),
        (
            SessionNoteToolKind::ApplyPatch,
            json!({
                "expectedRevision": 7,
                "patch": "*** Begin Patch\n*** Update File: session-note.md\n@@\n-same\n+same\n*** End Patch"
            }),
        ),
    ] {
        let output = execute(kind, args, (7, "same\n")).await.unwrap();
        assert_eq!(
            json!({
                "status": output.data().unwrap()["status"],
                "revision": output.data().unwrap()["revision"],
                "mutations": output.extension_mutations().len()
            }),
            json!({"status": "unchanged", "revision": 7, "mutations": 0}),
        );
    }
}
