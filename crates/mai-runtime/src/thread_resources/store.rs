use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use pl_core::{
    context::{ResourceError, ResourceReadError, ResourceReader, ResourceReference},
    thread::cold::{ColdStoreError, OutputStorageFault, StorageFaultKind},
    tool::opaque::ToolError,
};
use pl_studio_runtime::resource_store::{
    FileResourceStore, RESOURCE_ID_PREFIX as PL_PREFIX, ResourceStoreError,
};
use tokio_util::sync::CancellationToken;

const MAI_PREFIX: &str = "mai.thread.resource:";

pub(crate) fn thread_resources_root(artifact_files_root: &Path) -> PathBuf {
    artifact_files_root.join("thread-resources")
}

/// Mai 冻结已持久化的资源身份，PL 验证并保存内容寻址字节。
#[derive(Debug, Clone)]
pub(crate) struct MaiResourceStore(FileResourceStore);

#[derive(Debug, thiserror::Error)]
pub(crate) enum MaiResourceStoreError {
    #[error("thread resource store failed")]
    Store(#[from] ResourceStoreError),
    #[error("resource identity is outside its namespace")]
    Identity,
    #[error("resource media type is not a supported MIME type: {0}")]
    UnsupportedMediaType(String),
    #[error("resource metadata failed integrity validation")]
    Integrity(#[from] ResourceError),
}

impl MaiResourceStore {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self(FileResourceStore::new(root))
    }

    pub(crate) async fn retain_bytes(
        &self,
        bytes: Arc<[u8]>,
        media_type: &str,
    ) -> Result<ResourceReference, MaiResourceStoreError> {
        media_type
            .parse::<mime::Mime>()
            .map_err(|_| MaiResourceStoreError::UnsupportedMediaType(media_type.to_owned()))?;
        let reference = self.0.retain_bytes(bytes, media_type).await?;
        rekey(&reference, PL_PREFIX, MAI_PREFIX)
    }

    #[cfg(test)]
    pub(crate) async fn retain_file(
        &self,
        source: &Path,
    ) -> Result<ResourceReference, MaiResourceStoreError> {
        let reference = self
            .0
            .retain_file(source, "application/octet-stream")
            .await?;
        rekey(&reference, PL_PREFIX, MAI_PREFIX)
    }
}

impl ResourceReader for MaiResourceStore {
    async fn read(
        &self,
        reference: ResourceReference,
        cancellation: CancellationToken,
    ) -> Result<Arc<[u8]>, ResourceReadError> {
        let reference = rekey(&reference, MAI_PREFIX, PL_PREFIX).map_err(|source| {
            ResourceReadError::Unavailable {
                source: Box::new(source),
            }
        })?;
        self.0.read(reference, cancellation).await
    }
}

impl MaiResourceStoreError {
    pub(crate) fn tool_error(self) -> ToolError {
        match self {
            error @ Self::Store(ResourceStoreError::Io { .. } | ResourceStoreError::Read(_)) => {
                ToolError::new(OutputStorageFault::new(
                    StorageFaultKind::BlobFailed,
                    Arc::new(ColdStoreError {
                        source: Box::new(error),
                    }),
                ))
            }
            error => ToolError::new(error),
        }
    }
}

fn rekey(
    reference: &ResourceReference,
    from: &str,
    to: &str,
) -> Result<ResourceReference, MaiResourceStoreError> {
    let hash = reference
        .id()
        .strip_prefix(from)
        .ok_or(MaiResourceStoreError::Identity)?;
    Ok(ResourceReference::new(
        format!("{to}{hash}"),
        reference.content_digest().to_owned(),
        reference.byte_len(),
        reference.media_type().to_owned(),
    )?)
}
