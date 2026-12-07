//! mai 产品的 Thread 资源字节存储。
//!
//! SDK 通过 [`any_agent::context::ResourceAccess`] 读取持久资源，命令和 MCP 工具将输出写入
//! 同一个内容寻址存储。Mai 管理字节位置、摘要和持久化，SDK 持有各自带 MIME 的 opaque 资源引用。
//! SDK 不再提供摘要字段，完整性由本存储的摘要身份、实际字节及长度共同校验。
//!
//! 存储根由调用方注入：`artifact_files_root.join("thread-resources")`。这里不读取配置、不依赖
//! Studio 产品 crate，也不把模型、Thread 或调用方提供的字符串直接当作文件路径。

mod durability;
#[cfg(test)]
mod permission_tests;
mod store;

pub(crate) use store::{MaiResourceStore, MaiResourceStoreError, thread_resources_root};
