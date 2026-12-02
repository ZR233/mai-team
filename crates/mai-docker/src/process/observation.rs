//! 将 Docker 的捕获事实投影为 SDK 观察值；不创建第二份合并输出。

use pl_tool_command::process::{
    CommandCaptureFailure, CommandCaptureResult, CommandCaptureState, CommandCapturedStream,
    CommandOutputSnapshot, CommandProcessFailure, CommandProcessFinalResult,
    CommandProcessLifecycle, CommandTerminationReason, FinalCommandProcess, RunningCommandProcess,
    TruncatedOutput,
};

use super::{ProcessEntry, driver::Completion};
use crate::capture::{ExecCaptureFailure, MAX_EXEC_CAPTURE_BYTES};

pub(super) fn running(entry: &ProcessEntry) -> CommandOutputSnapshot {
    CommandOutputSnapshot {
        state: CommandProcessLifecycle::Running(RunningCommandProcess::healthy()),
        process_id: Some(entry.process_id.clone()),
        stdout: TruncatedOutput::empty(),
        stderr: TruncatedOutput::empty(),
        stdout_omission_marker: None,
        stderr_omission_marker: None,
        output_file: entry.paths.model_stdout.clone(),
        stderr_output_file: entry.paths.model_stderr.clone(),
        capture_file: entry.paths.stdout.clone(),
        stderr_capture_file: entry.paths.stderr.clone(),
        message: String::new(),
        output_revision: 0,
        exit_code: None,
        signal: None,
        input_receipt: None,
        stdout_text_lossy: false,
        stderr_text_lossy: false,
        output_artifacts: Vec::new(),
        output_failure: None,
        capture: None,
        capture_limit_bytes: MAX_EXEC_CAPTURE_BYTES,
        model_output_bytes_cap: Some(32 * 1024),
    }
}

pub(super) fn completed(
    entry: &ProcessEntry,
    completion: Completion,
    limit: usize,
) -> CommandOutputSnapshot {
    let mut snapshot = running(entry);
    let output_failure = completion.failure.as_ref().map(|failure| match failure {
        ExecCaptureFailure::OutputLimitExceeded(limit) => {
            CommandCaptureFailure::OutputLimitExceeded {
                limit_bytes: limit.limit_bytes,
                charged_bytes: Some(limit.charged_bytes),
                refused_bytes: Some(limit.refused_bytes),
            }
        }
        ExecCaptureFailure::Write { message, .. } => CommandCaptureFailure::Write {
            message: message.clone(),
        },
        ExecCaptureFailure::Read { message, .. } => CommandCaptureFailure::Read {
            message: message.clone(),
        },
    });
    let code = completion.status.code();
    let result = if let Some(failure) = &output_failure {
        CommandProcessFinalResult::Failed {
            failure: CommandProcessFailure::Output {
                message: failure.message(),
                exit_code: code,
            },
        }
    } else {
        match completion.reason {
            Some(CommandTerminationReason::Cancelled) => CommandProcessFinalResult::Cancelled,
            Some(CommandTerminationReason::TimedOut) => CommandProcessFinalResult::TimedOut,
            Some(CommandTerminationReason::OutputFailed) => CommandProcessFinalResult::Failed {
                failure: CommandProcessFailure::Output {
                    message: "命令输出捕获提前结束".into(),
                    exit_code: code,
                },
            },
            None => match code {
                Some(0) => CommandProcessFinalResult::Succeeded { exit_code: 0 },
                Some(_) | None => CommandProcessFinalResult::Failed {
                    failure: CommandProcessFailure::Exited { exit_code: code },
                },
            },
        }
    };
    let limit = limit.min(32 * 1024);
    let stdout_budget = if completion.stderr.total_bytes == 0 {
        limit
    } else {
        limit / 2
    };
    snapshot.stdout = truncate(
        &completion.stdout.text,
        completion.stdout.total_bytes,
        stdout_budget,
    );
    let stderr_budget = limit.saturating_sub(snapshot.stdout.content.len());
    snapshot.stderr = truncate(
        &completion.stderr.text,
        completion.stderr.total_bytes,
        stderr_budget,
    );
    let state = match output_failure {
        Some(CommandCaptureFailure::OutputLimitExceeded { .. }) => {
            CommandCaptureState::LimitExceeded
        }
        Some(
            CommandCaptureFailure::Write { .. }
            | CommandCaptureFailure::Flush { .. }
            | CommandCaptureFailure::Read { .. },
        ) => CommandCaptureState::IoFailed,
        None => CommandCaptureState::Complete,
    };
    snapshot.capture = Some(CommandCaptureResult {
        stdout: CommandCapturedStream {
            state,
            confirmed_bytes: Some(completion.stdout.total_bytes),
            error: None,
        },
        stderr: CommandCapturedStream {
            state,
            confirmed_bytes: Some(completion.stderr.total_bytes),
            error: None,
        },
    });
    snapshot.message = output_failure
        .as_ref()
        .map(CommandCaptureFailure::message)
        .unwrap_or_else(|| {
            completion
                .reason
                .map(|reason| reason.message_fragment().to_owned())
                .unwrap_or_default()
        });
    snapshot.output_failure = output_failure;
    snapshot.stdout_text_lossy = completion.stdout.text_lossy;
    snapshot.stderr_text_lossy = completion.stderr.text_lossy;
    snapshot.state = CommandProcessLifecycle::Final(FinalCommandProcess::new(result));
    snapshot.exit_code = code;
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        snapshot.signal = completion.status.signal();
    }
    snapshot.output_revision = 1;
    snapshot
}

fn truncate(text: &str, total_bytes: u64, budget: usize) -> TruncatedOutput {
    let mut end = text.len().min(budget);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    TruncatedOutput {
        content: text[..end].to_owned(),
        original_length: usize::try_from(total_bytes).unwrap_or(usize::MAX),
        was_truncated: total_bytes > end as u64 || text.len() > end,
    }
}
