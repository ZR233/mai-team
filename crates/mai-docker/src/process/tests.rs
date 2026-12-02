use super::*;
use pl_agent_tool::Tool;
use pl_tool_command::process::{
    CommandCaptureStream, CommandInputOutcome, CommandProcessFinalResult, StdinCloseState,
};
use pretty_assertions::assert_eq;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

fn fixture(directory: &std::path::Path) -> DockerProcessOwner {
    let script = directory.join("docker");
    std::fs::write(
        &script,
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
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    DockerProcessOwner::new(
        DockerClient::new_with_binary("unused", script.to_string_lossy()),
        "container",
    )
}

fn paths(directory: &std::path::Path) -> ProcessCapturePaths {
    ProcessCapturePaths {
        stdout: directory.join("stdout"),
        stderr: directory.join("stderr"),
        model_stdout: "/workspace/stdout".into(),
        model_stderr: "/workspace/stderr".into(),
    }
}

fn request(command: &str) -> ProcessRequest {
    ProcessRequest {
        command: command.into(),
        interactive: false,
        cwd: None,
        domain: None,
        timeout: Duration::from_secs(3),
        max_output_bytes: 128,
        cancellation: CancellationToken::new(),
    }
}

#[tokio::test]
async fn null_stdin_and_raw_binary_captures_use_the_sdk_observation() {
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let invocation = owner
        .invocation("receipt".into(), paths(directory.path()))
        .unwrap();
    let snapshot = invocation
        .run(request("cat; printf '\\377abc'; printf err >&2"))
        .await
        .unwrap();
    assert_eq!(
        (
            snapshot.exit_code,
            snapshot.confirmed_bytes(CommandCaptureStream::Stdout),
            snapshot.confirmed_bytes(CommandCaptureStream::Stderr),
            snapshot.stdout_text_lossy
        ),
        (Some(0), Some(4), Some(3), true)
    );
    assert_eq!(std::fs::read(&snapshot.capture_file).unwrap(), b"\xffabc");
    assert_eq!(
        std::fs::read(&snapshot.stderr_capture_file).unwrap(),
        b"err"
    );
    assert!(snapshot.capture.unwrap().complete());
    assert!(invocation.run(request("touch forbidden")).await.is_err());
    assert!(
        owner
            .invocation("receipt".into(), paths(directory.path()))
            .is_err()
    );
    assert!(owner.resolve("unknown", false).is_err());
}

#[tokio::test]
async fn interactive_write_reports_accepted_bytes_and_eof_to_the_same_process() {
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let invocation = owner
        .invocation("receipt".into(), paths(directory.path()))
        .unwrap();
    let mut operation = request("cat");
    operation.interactive = true;
    let task = tokio::spawn(async move { invocation.run(operation).await });
    let entry = loop {
        let entry = owner.inner.entries.lock().unwrap()["receipt"].clone();
        if entry.stdin.lock().await.is_some() {
            break entry;
        }
        tokio::task::yield_now().await;
    };
    let InputTarget::Live(target) = owner.resolve("receipt", false).unwrap() else {
        panic!("live")
    };
    let snapshot = owner
        .write(InputRequest {
            target,
            chars: "中文\n".into(),
            close_stdin: true,
            max_output_bytes: 128,
            cancellation: CancellationToken::new(),
        })
        .await
        .unwrap();
    let receipt = snapshot.input_receipt.unwrap();
    assert_eq!(
        (
            receipt.accepted_bytes,
            receipt.close_state,
            matches!(receipt.outcome, CommandInputOutcome::Complete)
        ),
        (7, Some(StdinCloseState::Closed), true)
    );
    let completed = task.await.unwrap().unwrap();
    assert_eq!(completed.stdout.content, "中文\n");
    assert!(entry.finished.is_cancelled());
    assert!(matches!(
        owner.resolve("receipt", true).unwrap(),
        InputTarget::Terminal { .. }
    ));
}

#[tokio::test]
async fn cancellation_waits_for_the_original_process_and_retains_its_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let invocation = owner
        .invocation("receipt".into(), paths(directory.path()))
        .unwrap();
    let pid_file = directory.path().join("pid");
    let mut operation = request(&format!(
        "printf '%s' $$ > {}; printf retained; exec sleep 30",
        crate::shell_quote_word(pid_file.to_str().unwrap())
    ));
    let cancellation = operation.cancellation.clone();
    operation.timeout = Duration::from_secs(10);
    let task = tokio::spawn(async move { invocation.run(operation).await });
    while !pid_file.exists() {
        tokio::task::yield_now().await;
    }
    cancellation.cancel();
    let snapshot = task.await.unwrap().unwrap();
    let pid = std::fs::read_to_string(pid_file).unwrap();
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success();
    assert_eq!(
        (alive, snapshot.state.final_result()),
        (false, Some(&CommandProcessFinalResult::Cancelled))
    );
    assert_eq!(std::fs::read(snapshot.capture_file).unwrap(), b"retained");
}

#[tokio::test]
async fn dropping_the_waiter_still_cleans_up_before_the_entry_becomes_terminal() {
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let invocation = owner
        .invocation("receipt".into(), paths(directory.path()))
        .unwrap();
    let pid_file = directory.path().join("pid");
    let operation = request(&format!(
        "printf '%s' $$ > {}; exec sleep 30",
        crate::shell_quote_word(pid_file.to_str().unwrap())
    ));
    let task = tokio::spawn(async move { invocation.run(operation).await });
    while !pid_file.exists() {
        tokio::task::yield_now().await;
    }
    task.abort();
    let _ = task.await;
    let entry = owner.inner.entries.lock().unwrap()["receipt"].clone();
    tokio::time::timeout(Duration::from_secs(5), entry.finished.cancelled())
        .await
        .unwrap();
    let pid = std::fs::read_to_string(pid_file).unwrap();
    assert!(
        !std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn model_body_budget_is_shared_without_limiting_durable_output() {
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let invocation = owner
        .invocation("receipt".into(), paths(directory.path()))
        .unwrap();
    let mut operation = request("printf 1234567890; printf abcdefghij >&2");
    operation.max_output_bytes = 7;
    let snapshot = invocation.run(operation).await.unwrap();
    assert!(snapshot.stdout.content.len() + snapshot.stderr.content.len() <= 7);
    assert_eq!(
        (
            std::fs::read(snapshot.capture_file).unwrap(),
            std::fs::read(snapshot.stderr_capture_file).unwrap()
        ),
        (b"1234567890".to_vec(), b"abcdefghij".to_vec())
    );
}

#[tokio::test]
async fn sdk_exec_and_stdin_tools_share_the_host_owned_capability() {
    use pl_tool_command::exec::{ExecContext, ExecTool, exec_definition};
    use pl_tool_command::write_stdin::{StdinContext, WriteStdinTool, write_stdin_definition};
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let invocation = owner
        .invocation("receipt".into(), paths(directory.path()))
        .unwrap();
    let task = tokio::spawn(async move {
        ExecTool::new(exec_definition())
            .execute(
                r#"{"command":"cat","interactive":true,"timeoutSeconds":3}"#.into(),
                ExecContext {
                    process: invocation,
                    cancellation: CancellationToken::new(),
                },
            )
            .await
    });
    while !owner.inner.entries.lock().unwrap()["receipt"]
        .started
        .load(Ordering::Acquire)
    {
        tokio::task::yield_now().await;
    }
    let result = WriteStdinTool::new(write_stdin_definition())
        .execute(
            r#"{"taskId":"receipt","chars":"from SDK","closeStdin":true}"#.into(),
            StdinContext {
                processes: owner.clone(),
                cancellation: CancellationToken::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.result(Some("stdin-receipt")).data().unwrap()["inputReceipt"]["acceptedBytes"],
        8
    );
    let output = task.await.unwrap().unwrap();
    assert_eq!(
        (output.snapshot.exit_code, output.snapshot.stdout.content),
        (Some(0), "from SDK".into())
    );
}

#[tokio::test]
async fn cancelling_input_sends_no_eof_and_does_not_cancel_the_process() {
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let invocation = owner
        .invocation("receipt".into(), paths(directory.path()))
        .unwrap();
    let mut operation = request("cat");
    operation.interactive = true;
    let task = tokio::spawn(async move { invocation.run(operation).await });
    while !owner.inner.entries.lock().unwrap()["receipt"]
        .started
        .load(Ordering::Acquire)
    {
        tokio::task::yield_now().await;
    }
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let InputTarget::Live(target) = owner.resolve("receipt", false).unwrap() else {
        panic!("live")
    };
    let snapshot = owner
        .write(InputRequest {
            target,
            chars: "cancelled".into(),
            close_stdin: true,
            max_output_bytes: 128,
            cancellation,
        })
        .await
        .unwrap();
    let receipt = snapshot.input_receipt.unwrap();
    assert_eq!(
        (
            receipt.accepted_bytes,
            matches!(receipt.outcome, CommandInputOutcome::Cancelled)
        ),
        (0, true)
    );
    let InputTarget::Live(target) = owner.resolve("receipt", false).unwrap() else {
        panic!("live")
    };
    owner
        .write(InputRequest {
            target,
            chars: "after cancellation".into(),
            close_stdin: true,
            max_output_bytes: 128,
            cancellation: CancellationToken::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        task.await.unwrap().unwrap().stdout.content,
        "after cancellation"
    );
}

#[tokio::test]
async fn output_limit_reserves_the_published_copy_and_waits_for_exit() {
    use super::driver::{CaptureRequest, CaptureStorage, ShellMode, capture_command};
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let paths = paths(directory.path());
    let cancellation = CancellationToken::new();
    let completion = capture_command(
        &owner.inner.docker,
        "container",
        CaptureRequest {
            process_id: &uuid::Uuid::new_v4().to_string(),
            command: "while :; do printf 1234567890; done",
            cwd: None,
            env: &[],
            timeout: Some(Duration::from_secs(3)),
            cancellation: &cancellation,
            owner_cancellation: &cancellation,
            stdout: &paths.stdout,
            stderr: &paths.stderr,
            model_limit: 128,
            capture_limit: 128,
            shell: ShellMode::Plain,
            storage: CaptureStorage::Published,
        },
        None,
    )
    .await
    .unwrap();
    let Some(crate::ExecCaptureFailure::OutputLimitExceeded(limit)) = completion.failure else {
        panic!("必须报告 typed 容量终止");
    };
    let stored = std::fs::metadata(paths.stdout).unwrap().len()
        + std::fs::metadata(paths.stderr).unwrap().len();
    assert_eq!((limit.limit_bytes, limit.charged_bytes), (128, stored * 2));
    assert!(stored * 2 <= 128 && limit.refused_bytes > 0);
    assert!(!completion.status.success());
}

#[tokio::test]
async fn unrepresentable_deadline_is_terminal_without_starting_a_process() {
    let directory = tempfile::tempdir().unwrap();
    let owner = fixture(directory.path());
    let invocation = owner
        .invocation("receipt".into(), paths(directory.path()))
        .unwrap();
    let mut operation = request("touch forbidden");
    operation.timeout = Duration::MAX;
    let result = tokio::time::timeout(Duration::from_secs(1), invocation.run(operation)).await;
    assert!(result.unwrap().is_err());
    assert!(matches!(
        owner.resolve("receipt", true).unwrap(),
        InputTarget::Terminal { .. }
    ));
    assert!(!directory.path().join("stdout").exists());
}
