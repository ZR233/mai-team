//! 把已验证的旧 PL 编码交给 Anywork，宿主资源仍按原有只读地址提供。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use pl_core::{
    context::{ResourceAccess, ResourceReadError, ResourceReader, ResourceReference},
    thread::current::ThreadCurrent,
};
use pl_studio_runtime::{
    NativeSessionImport, NativeSessionImportReceipt,
    history::{HistoryLimits, HistoryStore},
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{
    SessionMigrationEntry,
    legacy_session::{LegacySession, LegacySessionReceipt},
    session_files::{NativeFiles, sha256},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImportedSession {
    pub directory: PathBuf,
    pub receipt: NativeSessionImportReceipt,
    pub files: Option<NativeFiles>,
    pub resources: Option<Vec<ResourceReference>>,
}

pub(super) async fn import(
    data_root: &Path,
    backup_root: &Path,
    entry: &SessionMigrationEntry,
    session: LegacySession,
) -> Result<ImportedSession> {
    let checkpoint = serde_json::to_vec(
        session
            .checkpoint
            .as_ref()
            .context("会话缺少旧 checkpoint")?,
    )?;
    let effects = session
        .effects
        .iter()
        .map(|effect| Ok(effect.encode()?.content().as_bytes().to_vec()))
        .collect::<Result<Vec<_>>>()?;
    let backup = entry.backup.as_ref().context("会话缺少原始备份")?;
    let source_sha256 = sha256(&backup_root.join(backup))?;
    let directory = Path::new("native").join(entry.database.parent().context("会话缺少相对目录")?);
    let target = backup_root.join(&directory);
    fs::create_dir_all(target.parent().context("旁路目标缺少父目录")?)?;
    let observed = Arc::new(Mutex::new(BTreeMap::new()));
    let resources = ResourceAccess::new(MaiRetainedResources {
        root: data_root.join("artifacts/files/thread-resources"),
        observed: Some(observed.clone()),
    });
    let receipt = NativeSessionImport {
        directory: &target,
        thread_id: &session.thread_id,
        source_sha256: &source_sha256,
        checkpoint: &checkpoint,
        effects: &effects,
        resources: Some(resources),
    }
    .run()
    .await?;
    let canonical = entry.canonical.as_ref().context("缺少旧会话验证收据")?;
    verify_receipt(&receipt, canonical, &source_sha256)?;
    let files = Some(NativeFiles::read(&target)?);
    let resources: Vec<_> = observed
        .lock()
        .expect("资源记录锁仅用于写入已读取的引用")
        .values()
        .cloned()
        .collect();
    ensure!(
        resources.len() == receipt.resource_count,
        "归档资源清单与 Anywork 导入收据不一致"
    );
    Ok(ImportedSession {
        directory,
        receipt,
        files,
        resources: Some(resources),
    })
}

pub(super) fn verify_receipt(
    receipt: &NativeSessionImportReceipt,
    canonical: &LegacySessionReceipt,
    source_sha256: &str,
) -> Result<()> {
    ensure!(
        receipt.thread_id == canonical.thread_id
            && receipt.source_sha256 == source_sha256
            && Some(receipt.source_revision) == canonical.state_revision
            && Some(receipt.source_fence) == canonical.history_fence
            && receipt.effect_count == canonical.effect_count
            && receipt.pending_input_count == canonical.pending_input_count,
        "Anywork 导入收据与旧会话身份不一致"
    );
    Ok(())
}

pub(super) async fn verify_candidate(
    data_root: &Path,
    directory: &Path,
    native: &ImportedSession,
) -> Result<()> {
    let files = NativeFiles::read(directory)?;
    ensure!(
        native.files.as_ref() == Some(&files),
        "新会话文件摘要已变化：{}",
        directory.display()
    );
    let id = &native.receipt.thread_id;
    let current = ThreadCurrent::from_json(&fs::read(directory.join("current.json"))?, id)?;
    let access = resource_access(data_root);
    let cancellation = CancellationToken::new();
    let mut seen = BTreeSet::new();
    let resources = native
        .resources
        .as_ref()
        .context("迁移收据缺少归档资源清单")?;
    ensure!(
        resources.len() == native.receipt.resource_count,
        "迁移收据的归档资源数量不一致"
    );
    for reference in resources {
        ensure!(seen.insert(reference.id()), "归档资源清单包含重复身份");
        access.read(reference, cancellation.clone()).await?;
    }
    let paused = current.activate_paused(id)?;
    ensure!(
        paused.state.inputs.len() == native.receipt.pending_input_count,
        "暂停恢复后的待处理输入数量与导入收据不一致"
    );
    let reader = HistoryStore::open_reader(
        directory.join("history.sqlite"),
        id,
        HistoryLimits::default(),
    )
    .await?;
    let matches = reader.head().await.map(|head| {
        head == native.receipt.history_head
            && reader.database_id() == native.receipt.history_database_id
    });
    reader.close().await;
    ensure!(matches?, "History 身份或水位与导入收据不一致");
    Ok(())
}

pub(super) fn resource_access(data_root: &Path) -> ResourceAccess {
    ResourceAccess::new(MaiRetainedResources {
        root: data_root.join("artifacts/files/thread-resources"),
        observed: None,
    })
}

/// Mai 旧归档的位置和读取能力。新 PL 的 ResourceAccess 校验实际字节长度和摘要。
#[derive(Debug)]
struct MaiRetainedResources {
    root: PathBuf,
    observed: Option<Arc<Mutex<BTreeMap<String, ResourceReference>>>>,
}

impl ResourceReader for MaiRetainedResources {
    async fn read(
        &self,
        reference: ResourceReference,
        cancellation: CancellationToken,
    ) -> Result<Arc<[u8]>, ResourceReadError> {
        if cancellation.is_cancelled() {
            return Err(ResourceReadError::Cancelled);
        }
        async {
            let hash = reference
                .id()
                .strip_prefix("mai.thread.resource:")
                .context("旧资源身份不属于 Mai 归档")?;
            ensure!(
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    && reference.content_digest() == format!("sha256:{hash}"),
                "旧归档资源身份与摘要不一致"
            );
            let root = tokio::fs::canonicalize(&self.root).await?;
            let path = root.join(hash);
            let metadata = tokio::fs::symlink_metadata(&path).await?;
            ensure!(
                metadata.is_file() && metadata.len() == reference.byte_len(),
                "旧归档资源不是预期长度的常规文件"
            );
            let bytes = tokio::fs::read(path).await?;
            if let Some(observed) = &self.observed {
                observed
                    .lock()
                    .expect("资源记录锁仅用于写入已读取的引用")
                    .entry(reference.id().into())
                    .or_insert(reference);
            }
            Ok::<Arc<[u8]>, anyhow::Error>(bytes.into())
        }
        .await
        .map_err(|error| ResourceReadError::Unavailable {
            source: error.into(),
        })
    }
}
