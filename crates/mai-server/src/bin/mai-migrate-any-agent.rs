//! any-agent 的显式离线副本升级入口；不访问 runner 或部署服务。

use anyhow::Result;
use clap::{Parser, Subcommand};
use mai_server::maintenance::{
    MigrationSourceState, migrate_any_agent_data, verify_any_agent_target,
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
        Command::Migrate {
            source,
            target,
            source_state,
        } => migrate_any_agent_data(&source, &target, source_state, |source, destination| {
            mai_runtime::config::migrate_any_agent_config(source, destination).map_err(Into::into)
        })?,
        Command::Verify { target } => verify_any_agent_target(&target)?,
    };
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    Ok(())
}
