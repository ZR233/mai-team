//! stdin 的串行受理、部分写入和 EOF 回执；取消本次输入不会取消目标进程。

use pl_tool_command::process::{
    CommandInputOutcome, CommandInputReceipt, CommandOutputSnapshot, InputRequest, StdinCloseState,
};
use tokio::io::AsyncWriteExt;

use super::{DockerInputTarget, observation};
use crate::Result;

pub(super) async fn write(
    request: InputRequest<DockerInputTarget>,
) -> Result<CommandOutputSnapshot> {
    let entry = &request.target.0;
    let mut accepted = 0;
    let mut outcome = CommandInputOutcome::Complete;
    let mut detail = None;
    tokio::select! {
        _ = entry.stdin_ready.cancelled() => {},
        _ = entry.finished.cancelled() => {},
        _ = request.cancellation.cancelled() => {},
    }
    // 等待另一条输入完成也可取消；不能在排队期间丢失调用方的取消。
    let mut stdin = tokio::select! {
        biased;
        _ = request.cancellation.cancelled() => None,
        stdin = entry.stdin.lock() => Some(stdin),
    };
    let close_state = match stdin.as_mut() {
        None => {
            outcome = CommandInputOutcome::Cancelled;
            None
        }
        Some(stdin) => match stdin.as_mut() {
            None => {
                if !request.chars.is_empty() {
                    outcome = CommandInputOutcome::Failed;
                    detail = Some("stdin 未打开或已关闭；没有发送输入".into());
                }
                Some(StdinCloseState::Closed)
            }
            Some(pipe) => {
                let bytes = request.chars.as_bytes();
                while accepted < bytes.len() {
                    let written = tokio::select! {
                        biased;
                        _ = request.cancellation.cancelled() => {
                            outcome = CommandInputOutcome::Cancelled;
                            break;
                        }
                        written = pipe.write(&bytes[accepted..]) => written,
                    };
                    match written {
                        Ok(0) => {
                            outcome = CommandInputOutcome::Partial;
                            detail = Some("stdin 没有继续接纳字节".into());
                            break;
                        }
                        Ok(written) => accepted += written,
                        Err(error) => {
                            outcome = CommandInputOutcome::Failed;
                            detail = Some(error.to_string());
                            break;
                        }
                    }
                }
                if request.close_stdin
                    && accepted == bytes.len()
                    && matches!(outcome, CommandInputOutcome::Complete)
                {
                    // ChildStdin 没有用户态缓冲；所有受理字节写入后 drop 管道就是 EOF。
                    stdin.take();
                    Some(StdinCloseState::Closed)
                } else {
                    Some(StdinCloseState::Open)
                }
            }
        },
    };
    let mut snapshot = entry
        .result
        .borrow()
        .as_ref()
        .and_then(|result| result.as_ref().ok())
        .cloned()
        .unwrap_or_else(|| observation::running(entry));
    snapshot.input_receipt = Some(CommandInputReceipt {
        accepted_bytes: accepted as u64,
        close_state,
        outcome,
        detail,
    });
    Ok(snapshot)
}
