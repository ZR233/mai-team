//! any-agent 的显式离线副本升级入口；不访问 runner 或部署服务。

use anyhow::Result;
use clap::{Parser, Subcommand};
use mai_server::maintenance::{
    MigrationSourceState, migrate_any_agent_installation, verify_any_agent_target,
};
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "从停服目录或一致快照创建 any-agent 数据副本，源保持原样")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 仅转换配置，写入同一文件系统内的新文件，拒绝覆盖现有文件。
    Config {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        target: PathBuf,
    },
    Migrate {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        target: PathBuf,
        #[arg(long, value_enum)]
        source_state: MigrationSourceState,
    },
    Verify {
        #[arg(long)]
        target: PathBuf,
    },
}

fn main() -> Result<()> {
    let manifest = match Cli::parse().command {
        Command::Config { source, target } => {
            use std::io::Write;
            let original = std::fs::read_to_string(source)?;
            let converted = mai_runtime::migrate_config_document(&original)?.unwrap_or(original);
            mai_runtime::validate_config_document(&converted)?;
            let mut file = tempfile::NamedTempFile::new_in(
                target.parent().unwrap_or_else(|| std::path::Path::new(".")),
            )?;
            file.write_all(converted.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist_noclobber(target)?;
            return Ok(());
        }
        Command::Migrate {
            source,
            target,
            source_state,
        } => migrate_any_agent_installation(&source, &target, source_state)?,
        Command::Verify { target } => verify_any_agent_target(&target)?,
    };
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    Ok(())
}
