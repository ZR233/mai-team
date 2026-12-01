//! 产品会话的资源命名空间。内容寻址、读写和校验由 PL 文件资源存储负责。

#[cfg(test)]
mod permission_tests;
mod store;

pub(crate) use store::{MaiResourceStore, MaiResourceStoreError, thread_resources_root};
