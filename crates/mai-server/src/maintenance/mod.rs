//! Mai 在线服务与离线维护工具共用的数据目录锁。

mod data_directory;
mod session_layout;

pub use data_directory::DataDirectoryLease;
pub use session_layout::require_native_sessions;
