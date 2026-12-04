//! 只重存原捕获前缀；恢复存储不能重跑命令或补造未知字节。

use super::CommandCaptureArchive;
use any_agent::{
    thread::cold::{
        ColdStoreError, OutputRepair, OutputRetryFuture, OutputRetryObligation, OutputRetryOutcome,
        OutputStorageFault, StorageFaultKind,
    },
    tool::opaque::{CallContext, ToolError},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) fn attach<A: CommandCaptureArchive>(
    error: ToolError,
    archive: Arc<A>,
    context: &CallContext,
    source: &Path,
    bytes: u64,
) -> ToolError {
    let Some(fault) = error.source.downcast_ref::<OutputStorageFault>() else {
        return error;
    };
    let kind = fault.kind;
    ToolError::new(
        OutputStorageFault::new(
            kind,
            Arc::new(ColdStoreError {
                source: Box::new(error),
            }),
        )
        .with_obligation(Arc::new(Retry {
            archive,
            source: source.to_owned(),
            bytes,
            kind,
            thread_id: context.thread_id.clone(),
            call_id: context.call_id.clone(),
        })),
    )
}

#[derive(Debug)]
struct Retry<A> {
    archive: Arc<A>,
    source: PathBuf,
    bytes: u64,
    kind: StorageFaultKind,
    thread_id: String,
    call_id: String,
}

impl<A: CommandCaptureArchive> OutputRetryObligation for Retry<A> {
    fn identity(&self) -> String {
        serde_json::json!([self.thread_id, self.call_id, self.source, self.bytes]).to_string()
    }
    fn retry(&self) -> OutputRetryFuture<'_> {
        Box::pin(async move {
            let reference = self
                .archive
                .retain(&self.source, self.bytes)
                .await
                .map_err(|error| ColdStoreError {
                    source: Box::new(error),
                })?;
            Ok(OutputRetryOutcome::StoredWithRepair(OutputRepair {
                call_id: self.call_id.clone(),
                reference,
            }))
        })
    }
    fn received_bytes(&self) -> u64 {
        self.bytes
    }
    fn location(&self) -> String {
        self.source.display().to_string()
    }
    fn kind(&self) -> StorageFaultKind {
        self.kind
    }
}
