//! 显式检查、准备和旁路导入旧 PL 会话。

#[path = "../maintenance/offline.rs"]
mod offline;

use anyhow::Result;
use clap::{Parser, Subcommand};
use offline::{
    activate_pl_sessions, check_pl_sessions, migrate_pl_sessions, prepare_pl_sessions,
    restore_pl_sessions,
};
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "停服后检查、旁路导入或切换 Mai 的旧 PL 会话")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Check {
        #[arg(long)]
        data_path: PathBuf,
    },
    Prepare {
        #[arg(long)]
        data_path: PathBuf,
        #[arg(long)]
        backup_directory: PathBuf,
    },
    Migrate {
        #[arg(long)]
        data_path: PathBuf,
        #[arg(long)]
        backup_directory: PathBuf,
    },
    /// 将已验证的旁路会话逐库切入产品目录。
    Activate {
        #[arg(long)]
        data_path: PathBuf,
        #[arg(long)]
        backup_directory: PathBuf,
    },
    /// 复原尚未写入新数据的已切换会话。
    Restore {
        #[arg(long)]
        data_path: PathBuf,
        #[arg(long)]
        backup_directory: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let report = match Cli::parse().command {
        Command::Check { data_path } => {
            serde_json::to_string_pretty(&check_pl_sessions(&data_path)?)?
        }
        Command::Prepare {
            data_path,
            backup_directory,
        } => serde_json::to_string_pretty(
            &prepare_pl_sessions(&data_path, &backup_directory).await?,
        )?,
        Command::Migrate {
            data_path,
            backup_directory,
        } => serde_json::to_string_pretty(
            &migrate_pl_sessions(&data_path, &backup_directory).await?,
        )?,
        Command::Activate {
            data_path,
            backup_directory,
        } => serde_json::to_string_pretty(
            &activate_pl_sessions(&data_path, &backup_directory).await?,
        )?,
        Command::Restore {
            data_path,
            backup_directory,
        } => serde_json::to_string_pretty(
            &restore_pl_sessions(&data_path, &backup_directory).await?,
        )?,
    };
    println!("{report}");
    Ok(())
}
