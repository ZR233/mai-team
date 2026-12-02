//! 停服目录或一致快照的离线副本升级；旧会话只归档，不再原地升级 PL schema。

mod any_agent;
mod archive_files;
mod archive_sqlite;
mod data_directory;

pub use any_agent::{
    AnyAgentMigrationManifest, MigrationSourceState, migrate_any_agent_installation,
    verify_any_agent_target,
};
pub use archive_files::ArchiveFile;
pub use archive_sqlite::ArchivedSqlite;
pub use data_directory::DataDirectoryLease;
