use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use mai_references::AgentEnvironmentLease;
use pl_tool::shell::shell_quote_word;

use crate::{AgentRuntime, Result, RuntimeError};

/// 参考源码在容器内的保留命名空间。
///
/// 整个子树只读：写、删除、重命名、上传与 `copy_to` 都必须在任何写许可**之前**拒绝它，
/// 包括通过 workspace 内符号链接指向该命名空间的情况。
pub(crate) const REFERENCES_CONTAINER_ROOT: &str = "/references";

/// 使用冻结的环境租约为产品上传解析容器路径。
#[derive(Clone)]
pub(crate) struct ContainerWriteAuthorizer {
    runtime: Arc<AgentRuntime>,
    lease: Arc<AgentEnvironmentLease>,
}

impl ContainerWriteAuthorizer {
    pub(crate) fn new(runtime: Arc<AgentRuntime>, lease: Arc<AgentEnvironmentLease>) -> Self {
        Self { runtime, lease }
    }

    /// 本 generation 的容器 ID。
    ///
    /// 租约已被撤销时 fail closed：返回 `EnvironmentSuperseded`/`Cancelled` 语义的错误，
    /// 不重新按 agent 解析容器。
    fn container_id(&self) -> Result<String> {
        ensure_lease_active(&self.lease)?;
        Ok(self.lease.container_id().to_string())
    }

    /// 统一写路径检查：规范化容器路径 → 引用命名空间优先拒写与原写范围 → 容器内
    /// `readlink -f` 解析 → 对解析后的最终路径**再判一次**。
    ///
    /// 返回的是解析后的容器路径，调用方后续的 copy/exec 都用它。文件工具的写/删除、上传与
    /// `copy_to` 全部复用这一个方法，不允许各自实现放宽版本。词法路径按容器语义处理，
    /// 绝不把它当宿主路径 canonicalize。
    pub(crate) async fn authorize_container_write(
        &self,
        policy: &ContainerWritePolicy,
        cwd: Option<&str>,
        path: &str,
    ) -> std::result::Result<String, ContainerWriteRefusal> {
        let lexical = normalize_container_path(policy.default_cwd(), cwd, path)
            .map_err(ContainerWriteRefusal::InvalidPath)?;
        policy.authorize(&lexical)?;
        let resolved = self.resolve_container_path(&lexical).await?;
        policy.authorize(&resolved)?;
        Ok(resolved.to_string_lossy().into_owned())
    }

    /// 在容器内解析一个容器路径的最终形态。
    ///
    /// `readlink -m` 解析全部已存在的符号链接并允许新建的父目录；解析失败
    /// 一律显式拒绝，不降级成"未校验路径"。
    pub(crate) async fn resolve_container_path(
        &self,
        lexical: &Path,
    ) -> std::result::Result<PathBuf, ContainerWriteRefusal> {
        let container_id =
            self.container_id()
                .map_err(|error| ContainerWriteRefusal::Unresolvable {
                    path: lexical.display().to_string(),
                    reason: error.to_string(),
                })?;
        let candidate = lexical.to_str().ok_or_else(|| {
            ContainerWriteRefusal::InvalidPath("container path must be valid UTF-8".to_string())
        })?;
        let command = format!(
            "resolved=$(readlink -m -- {candidate}) || exit 2; printf '%s' \"$resolved\"",
            candidate = shell_quote_word(candidate),
        );
        let output = self
            .runtime
            .deps
            .docker
            .exec_shell(&container_id, &command, Some("/"), Some(10))
            .await
            .map_err(|error| ContainerWriteRefusal::Unresolvable {
                path: lexical.display().to_string(),
                reason: error.to_string(),
            })?;
        let resolved = PathBuf::from(output.stdout.trim());
        if output.status != 0 || !resolved.is_absolute() {
            return Err(ContainerWriteRefusal::Unresolvable {
                path: lexical.display().to_string(),
                reason: "the container could not resolve the path".to_string(),
            });
        }
        Ok(resolved)
    }
}

impl std::fmt::Debug for ContainerWriteAuthorizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContainerWriteAuthorizer")
            .field("agent_id", &self.lease.agent_id())
            .field("container_id", &self.lease.container_id())
            .field("generation", &self.lease.generation())
            .finish()
    }
}

/// 参考命名空间之外的写许可范围。
#[derive(Debug, Clone)]
pub(crate) enum ContainerWriteScope {
    /// 只拒绝保留命名空间；其余沿用调用方自己的既有许可（例如上传落点）。
    ReferencesDenied,
    /// 再收紧到这些容器写根；保留命名空间仍然优先拒绝。
    Roots(Vec<PathBuf>),
}

/// 容器写路径策略：保留命名空间永远优先拒绝，然后才是调用方的写许可。
///
/// 策略只描述"哪些容器路径可写"，不参与路径解析；解析与两次校验由
/// [`ContainerWriteAuthorizer::authorize_container_write`] 统一完成，避免各写入口各自实现一套。
#[derive(Debug, Clone)]
pub(crate) struct ContainerWritePolicy {
    default_cwd: PathBuf,
    scope: ContainerWriteScope,
}

impl ContainerWritePolicy {
    /// 只拒绝 `/references` 的策略：给需要同一套规范化、解析与拒绝顺序的入口复用。
    pub(crate) fn references_denied(default_cwd: impl Into<PathBuf>) -> Self {
        Self {
            default_cwd: default_cwd.into(),
            scope: ContainerWriteScope::ReferencesDenied,
        }
    }

    /// 冻结在若干写根内的策略；写根为空表示该 Thread 没有任何可写目录。
    pub(crate) fn within(default_cwd: impl Into<PathBuf>, writable_roots: Vec<PathBuf>) -> Self {
        Self {
            default_cwd: default_cwd.into(),
            scope: ContainerWriteScope::Roots(writable_roots),
        }
    }

    pub(crate) fn default_cwd(&self) -> &Path {
        &self.default_cwd
    }

    /// 引用命名空间优先于任何写许可；随后才判写根。
    pub(crate) fn authorize(&self, path: &Path) -> std::result::Result<(), ContainerWriteRefusal> {
        if path_is_within(path, Path::new(REFERENCES_CONTAINER_ROOT)) {
            return Err(ContainerWriteRefusal::ReferenceReadOnly {
                path: path.display().to_string(),
            });
        }
        match &self.scope {
            ContainerWriteScope::ReferencesDenied => Ok(()),
            ContainerWriteScope::Roots(roots) => {
                if roots.iter().any(|root| path_is_within(path, root)) {
                    Ok(())
                } else {
                    Err(ContainerWriteRefusal::OutsideWritableRoot {
                        path: path.display().to_string(),
                    })
                }
            }
        }
    }
}

/// 写路径被拒绝的原因。
///
/// 调用方把它映射到自己的错误类型（工具错误或产品错误）并保留可读原因，不需要解析文本，
/// 因此"写入引用"与"越出写范围"不会退化成一个笼统的失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContainerWriteRefusal {
    /// 路径不合法：空、含非法分隔符、`..` traversal 或非 POSIX 语法。
    InvalidPath(String),
    /// 目标落在只读的 `/references` 命名空间内（词法路径或容器内解析后的最终路径命中）。
    ReferenceReadOnly { path: String },
    /// 目标不在本 Thread 的写许可范围内。
    OutsideWritableRoot { path: String },
    /// 容器内无法解析该路径（父路径不存在，或租约已撤销导致容器不可用）。
    Unresolvable { path: String, reason: String },
}

impl ContainerWriteRefusal {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::InvalidPath(reason) => format!("invalid container path: {reason}"),
            Self::ReferenceReadOnly { path } => format!(
                "container path `{path}` is inside the read-only reference namespace {REFERENCES_CONTAINER_ROOT}"
            ),
            Self::OutsideWritableRoot { path } => {
                format!(
                    "container path `{path}` is outside the writable paths of this Agent workspace"
                )
            }
            Self::Unresolvable { path, reason } => {
                format!("container path `{path}` could not be resolved: {reason}")
            }
        }
    }
}

pub(crate) fn normalize_container_path(
    default_cwd: &Path,
    cwd: Option<&str>,
    path: &str,
) -> std::result::Result<PathBuf, String> {
    if path.is_empty() || path.contains('\0') || path.contains('\\') {
        return Err("container path is empty or contains an invalid separator".to_string());
    }
    let cwd = match cwd {
        Some(cwd) if Path::new(cwd).is_absolute() => PathBuf::from(cwd),
        Some(cwd) => default_cwd.join(cwd),
        None => default_cwd.to_path_buf(),
    };
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        cwd.join(path)
    };
    let mut normalized = PathBuf::from("/");
    for component in candidate.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => normalized.push(part),
            Component::ParentDir => {
                return Err("container path must not contain parent traversal".to_string());
            }
            Component::Prefix(_) => {
                return Err("container path must use POSIX syntax".to_string());
            }
        }
    }
    Ok(normalized)
}

/// 引用命名空间等保留根的边界判定：按路径组件边界，不做字符串前缀比较。
pub(crate) fn path_is_within(path: &Path, root: &Path) -> bool {
    path == root || path.strip_prefix(root).is_ok()
}

/// 租约撤销必须 fail closed：旧 generation 的句柄不得改用新容器。
pub(crate) fn ensure_lease_active(lease: &AgentEnvironmentLease) -> Result<()> {
    lease.ensure_active().map_err(|error| {
        tracing::warn!(
            agent_id = %lease.agent_id(),
            generation = %lease.generation(),
            container_id = %lease.container_id(),
            error = %error,
            "refusing to use a revoked environment lease"
        );
        // 环境换代/撤销的语义是"这次调用被取代并取消"，因此按取消报告；
        // 需要精确类别时由上层读租约自己的 typed code。
        RuntimeError::Reference(error)
    })
}
