//! 停服目录或一致快照的副本升级事务。失败现场保留，源目录始终只读。

use super::{
    archive_files::{self, ArchiveFile},
    archive_sqlite::{self, ArchivedSqlite},
};
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use mai_store::{AnyAgentProductMigration, migrate_any_agent_product_copy};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const MANIFEST: &str = "migration-manifest.json";
const FORMAT: u32 = 1;

#[cfg(test)]
#[path = "any_agent_tests.rs"]
mod tests;

/// 调用方对源一致性的明确声明；目录摘要只能检测变化，不能替代停服或快照。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum MigrationSourceState {
    Stopped,
    ConsistentSnapshot,
}

/// 已完成目标的收据；清单只记录路径、摘要和计数，不写配置或提交内容。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnyAgentMigrationManifest {
    pub format: u32,
    pub archive_id: String,
    pub source: PathBuf,
    pub source_state: MigrationSourceState,
    pub source_files: Vec<ArchiveFile>,
    pub output_files: Vec<ArchiveFile>,
    pub sqlite: Vec<ArchivedSqlite>,
    pub product: AnyAgentProductMigration,
    pub config_schema_before: i64,
    pub config_schema_after: i64,
}

/// 使用 Mai 配置契约原子发布 any-agent 数据副本。
pub fn migrate_any_agent_installation(
    source: &Path,
    target: &Path,
    source_state: MigrationSourceState,
) -> Result<AnyAgentMigrationManifest> {
    migrate_any_agent_data(source, target, source_state, |source, target| {
        let document = fs::read_to_string(source).context("读取旧配置副本失败")?;
        let converted = mai_runtime::migrate_config_document(&document)
            .map_err(|_| anyhow::anyhow!("旧配置未通过迁移校验"))?
            .context("源配置没有需要升级的内容")?;
        mai_runtime::validate_config_document(&converted)
            .map_err(|_| anyhow::anyhow!("转换后的配置未通过校验"))?;
        let mut file = archive_files::private_file(target)?;
        file.write_all(converted.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })
}

/// 原子发布 any-agent 数据副本；目标必须位于源目录之外且不能已含其他内容。
///
/// 配置转换契约为 `FnOnce(&Path, &Path) -> anyhow::Result<()>`。输入是归档中的
/// config.toml 副本，输出必须是尚不存在的新文件。
/// 失败不清除暂存现场；重试会重新取源构建，已发布且摘要一致时直接返回原收据。
fn migrate_any_agent_data(
    source: &Path,
    target: &Path,
    source_state: MigrationSourceState,
    convert_config: impl FnOnce(&Path, &Path) -> Result<()>,
) -> Result<AnyAgentMigrationManifest> {
    ensure!(
        source.is_absolute() && target.is_absolute(),
        "源和目标必须为绝对目录"
    );
    ensure!(
        !fs::symlink_metadata(source)?.file_type().is_symlink(),
        "源不能是符号链接"
    );
    let source = fs::canonicalize(source)?;
    ensure!(source.is_dir(), "源必须是已存在的目录");
    let parent = fs::canonicalize(target.parent().context("目标缺少父目录")?)?;
    let name = target.file_name().context("目标缺少名称")?;
    let target = parent.join(name);
    ensure!(
        !target.starts_with(&source) && !source.starts_with(&target),
        "源和目标必须互不包含"
    );
    let lock_path = parent.join(format!(".{}.any-agent.lock", name.to_string_lossy()));
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let lock = options.open(lock_path)?;
    lock.try_lock().context("同一目标已有迁移进程")?;
    // 不创建源锁，不改写源锁；快照没有锁文件也可使用。
    let source_lock = match fs::symlink_metadata(source.join(".mai-server.lock")) {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "源锁必须为常规文件");
            let file = fs::File::open(source.join(".mai-server.lock"))?;
            file.try_lock()
                .context("源目录仍由服务持有，请停服或改用一致快照")?;
            Some(file)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let source_files = archive_files::inventory(&source)?;
    if target.try_exists()? {
        let manifest = verify_any_agent_target(&target)?;
        ensure!(
            manifest.source == source && manifest.source_files == source_files,
            "目标已存在，但不是同一源快照；拒绝覆盖"
        );
        return Ok(manifest);
    }
    let archive_id = format!("any-agent-{}", uuid::Uuid::new_v4());
    let stage = parent.join(format!(
        ".{}.{}.pending",
        name.to_string_lossy(),
        archive_id
    ));
    archive_files::private_directory(&stage)?;
    fs::File::open(&parent)?.sync_all()?;
    let result = build_target(
        &source,
        &stage,
        source_state,
        archive_id,
        source_files,
        convert_config,
    );
    let manifest = match result {
        Ok(manifest) => manifest,
        Err(error) => {
            // 原件保留；失败收据不记录可能来自配置解析器的敏感错误片段。
            let _ = archive_files::protect_archive(&stage.join("archive"));
            let _ = archive_files::write_json(
                &stage.join("failure.json"),
                &serde_json::json!({"state":"failed","source_written_by_migrator":false,
                    "recovery":"保留此目录供核对；修复原因后以同一源、同一目标重新运行"}),
            );
            let _ = archive_files::sync_tree(&stage);
            return Err(error).with_context(|| format!("迁移失败；现场保留：{}", stage.display()));
        }
    };
    publish(&stage, &target)?;
    fs::File::open(&parent)?.sync_all()?;
    drop(source_lock);
    Ok(manifest)
}

fn build_target(
    source: &Path,
    stage: &Path,
    source_state: MigrationSourceState,
    archive_id: String,
    source_files: Vec<ArchiveFile>,
    convert_config: impl FnOnce(&Path, &Path) -> Result<()>,
) -> Result<AnyAgentMigrationManifest> {
    archive_files::write_json(
        &stage.join("migration-intent.json"),
        &serde_json::json!({
            "format": FORMAT, "archive_id": &archive_id, "source": source,
            "source_state": source_state, "source_files": &source_files,
        }),
    )?;
    fs::File::open(stage)?.sync_all()?;
    let archive = stage.join("archive");
    archive_files::private_directory(&archive)?;
    let originals = archive.join("original");
    archive_files::copy_tree(source, &originals, &source_files)?;
    let config_schema_before = config_version(&originals.join("config.toml"))?;
    ensure!(config_schema_before == 10, "只接受 schema 10 的源配置");
    let sqlite = archive_sqlite::backup_databases(stage, &source_files)?;
    let product_backup = sqlite
        .iter()
        .find(|report| report.original == Path::new("mai-team.sqlite3"))
        .context("缺少产品库备份")?;
    let product_path = stage.join("mai-team.sqlite3");
    archive_files::copy_file(&stage.join(&product_backup.backup), &product_path)?;
    let product = migrate_any_agent_product_copy(&product_path, &archive_id)?;
    archive_files::protect_archive(&archive)?;
    let config_path = stage.join("config.toml");
    convert_config(&originals.join("config.toml"), &config_path)?;
    ensure!(
        fs::symlink_metadata(&config_path)?.is_file(),
        "配置转换必须写入常规文件"
    );
    let config_schema_after = config_version(&config_path)?;
    ensure!(config_schema_after > 10, "配置转换未升级 schema");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600))?;
    }
    let copied = archive_files::inventory(&originals)?;
    ensure!(
        copied.len() == source_files.len()
            && copied
                .iter()
                .zip(&source_files)
                .all(|(left, right)| left.path == right.path
                    && left.directory == right.directory
                    && left.bytes == right.bytes
                    && left.sha256 == right.sha256),
        "归档原件发生变化"
    );
    ensure!(
        archive_files::inventory(source)? == source_files,
        "迁移期间源发生变化，拒绝发布"
    );
    archive_files::protect_archive(&archive)?;
    let manifest = AnyAgentMigrationManifest {
        format: FORMAT,
        archive_id,
        source: source.to_owned(),
        source_state,
        source_files,
        output_files: archive_files::inventory(stage)?,
        sqlite,
        product,
        config_schema_before,
        config_schema_after,
    };
    archive_files::write_json(&stage.join(MANIFEST), &manifest)?;
    archive_files::sync_tree(stage)?;
    Ok(manifest)
}

/// 校验已发布目录的每个文件和权限，并检查产品库版本及完整性；不打开旧会话原件。
pub fn verify_any_agent_target(target: &Path) -> Result<AnyAgentMigrationManifest> {
    ensure!(
        !fs::symlink_metadata(target)?.file_type().is_symlink(),
        "目标不能是链接"
    );
    let manifest: AnyAgentMigrationManifest =
        serde_json::from_reader(fs::File::open(target.join(MANIFEST))?)?;
    ensure!(manifest.format == FORMAT, "未知迁移清单版本");
    let actual: Vec<_> = archive_files::inventory(target)?
        .into_iter()
        .filter(|entry| entry.path != Path::new(MANIFEST))
        .collect();
    ensure!(
        actual == manifest.output_files,
        "目标文件清单、摘要或权限已变化"
    );
    // 发布的产品副本使用 DELETE journal；这里的只读检查不创建 WAL 辅助文件。
    let product = mai_store::check_product_database(&target.join("mai-team.sqlite3"))?;
    ensure!(
        product.schema_after == "39" && product.integrity == "ok",
        "目标产品库不可用"
    );
    ensure!(
        config_version(&target.join("config.toml"))? == manifest.config_schema_after,
        "目标配置版本不一致"
    );
    Ok(manifest)
}

fn config_version(path: &Path) -> Result<i64> {
    let document: toml::Value = toml::from_str(&fs::read_to_string(path)?)
        .map_err(|_| anyhow::anyhow!("配置不是有效 TOML；内容不写入报告"))?;
    document
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        .context("配置缺少整数 schema_version")
}

#[cfg(target_os = "linux")]
fn publish(stage: &Path, target: &Path) -> Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        stage,
        rustix::fs::CWD,
        target,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .context("目标发布失败；暂存目录保留，绝不覆盖已存在目标")?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn publish(_stage: &Path, _target: &Path) -> Result<()> {
    anyhow::bail!("原子且不覆盖的目录发布当前只支持 Linux")
}
