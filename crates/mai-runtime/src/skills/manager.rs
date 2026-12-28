use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mai_protocol::{
    SkillErrorInfo, SkillMetadata, SkillScope, SkillsConfigRequest, SkillsListResponse,
};
use pl_tool::skill::{
    FileSystemSkillProvider, FrozenSkillCatalog, SKILL_FILE_NAME, SkillDirectorySource,
    SkillProviderRequest, SkillRegistry, SkillSourceKind, SkillsConfig, validate_skill_name,
};
use tokio_util::sync::CancellationToken;

use crate::config::MaiSkillsConfig;
use crate::{Result, RuntimeError};

const PROVIDER_ID: &str = "mai-filesystem-skills";

/// Mai 只选择信任根与来源顺序；文件发现、同名选择及读取由 PL 完成。
#[derive(Debug, Clone)]
pub struct SkillCatalogService {
    workspace_root: PathBuf,
    sources: Vec<(PathBuf, SkillScope)>,
}

impl SkillCatalogService {
    pub fn new_with_system_root(
        repo_root: impl AsRef<Path>,
        system_root: Option<impl AsRef<Path>>,
    ) -> Self {
        let workspace_root = repo_root.as_ref().to_path_buf();
        let mut sources = vec![(workspace_root.join(".agents/skills"), SkillScope::Repo)];
        if let Some(home) = dirs::home_dir() {
            sources.push((home.join(".agents/skills"), SkillScope::User));
        }
        if let Some(system_root) = system_root {
            sources.push((system_root.as_ref().to_path_buf(), SkillScope::System));
        }
        Self {
            workspace_root,
            sources,
        }
    }

    pub(crate) fn with_roots(roots: Vec<(PathBuf, SkillScope)>) -> Self {
        let workspace_root = roots
            .first()
            .map(|(path, _)| path.clone())
            .unwrap_or_default();
        Self {
            workspace_root,
            sources: roots,
        }
    }

    pub fn clone_with_extra_roots(&self, mut roots: Vec<(PathBuf, SkillScope)>) -> Self {
        roots.extend(self.sources.clone());
        Self {
            workspace_root: self.workspace_root.clone(),
            sources: roots,
        }
    }

    /// 被禁用名称不进入执行目录，且不让低优先级同名项替代。
    pub(crate) async fn discover(
        &self,
        request: &SkillsConfigRequest,
        policy: &MaiSkillsConfig,
        cancellation: CancellationToken,
    ) -> Result<Arc<FrozenSkillCatalog>> {
        let catalog = self
            .discover_catalog(effective_disabled(request, policy), cancellation)
            .await?;
        if !catalog.snapshot().complete {
            return Err(RuntimeError::InvalidInput(format!(
                "技能目录发现未完成：{}",
                catalog.snapshot().warnings.join("；")
            )));
        }
        Ok(Arc::new(catalog))
    }

    /// 设置页面从完整目录显示禁用项，避免禁用后无法重新启用。
    pub async fn list(
        &self,
        request: &SkillsConfigRequest,
        policy: &MaiSkillsConfig,
    ) -> Result<SkillsListResponse> {
        let catalog = self
            .discover_catalog(Vec::new(), CancellationToken::new())
            .await?;
        let disabled = effective_disabled(request, policy);
        let snapshot = catalog.snapshot();
        Ok(SkillsListResponse {
            roots: self.sources.iter().map(|(root, _)| root.clone()).collect(),
            skills: snapshot
                .skills
                .iter()
                .map(|skill| SkillMetadata {
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                    short_description: None,
                    path: skill.path.join(SKILL_FILE_NAME),
                    source_path: None,
                    scope: match skill.source {
                        SkillSourceKind::Project => SkillScope::Project,
                        SkillSourceKind::User => SkillScope::User,
                        SkillSourceKind::System => SkillScope::System,
                        SkillSourceKind::External => SkillScope::Repo,
                    },
                    enabled: policy.enabled
                        && !disabled
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(&skill.name)),
                    interface: None,
                    dependencies: None,
                    policy: None,
                })
                .collect(),
            errors: snapshot
                .warnings
                .iter()
                .map(|message| SkillErrorInfo {
                    path: self.workspace_root.clone(),
                    message: message.clone(),
                })
                .collect(),
        })
    }

    async fn discover_catalog(
        &self,
        disabled: Vec<String>,
        cancellation: CancellationToken,
    ) -> Result<FrozenSkillCatalog> {
        let mut sources = self.sources.clone();
        sources.sort_by_key(|(_, scope)| match scope {
            SkillScope::Project => 0,
            SkillScope::User => 1,
            SkillScope::System => 2,
            SkillScope::Repo => 3,
        });
        let sources = sources
            .into_iter()
            .map(|(root, scope)| {
                let source = match scope {
                    SkillScope::Project => SkillSourceKind::Project,
                    SkillScope::User => SkillSourceKind::User,
                    SkillScope::System => SkillSourceKind::System,
                    SkillScope::Repo => SkillSourceKind::External,
                };
                SkillDirectorySource::new(root, source)
            })
            .collect();
        let registry = SkillRegistry::new();
        let _registration = registry.register(Arc::new(
            FileSystemSkillProvider::from_directories(PROVIDER_ID, sources)?,
        ))?;
        Ok(registry
            .discover(SkillProviderRequest {
                workspace_root: self.workspace_root.clone(),
                config: SkillsConfig {
                    disabled,
                    ..SkillsConfig::default()
                },
                system_dir: None,
                cancellation,
            })
            .await?)
    }
}

pub fn normalize_config(config: &SkillsConfigRequest) -> Result<SkillsConfigRequest> {
    let mut disabled = BTreeSet::new();
    for name in &config.disabled {
        let name = name.trim();
        validate_skill_name(name).map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
        disabled.insert(name.to_string());
    }
    Ok(SkillsConfigRequest {
        disabled: disabled.into_iter().collect(),
    })
}

fn effective_disabled(request: &SkillsConfigRequest, policy: &MaiSkillsConfig) -> Vec<String> {
    policy
        .disabled
        .iter()
        .chain(&request.disabled)
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use pl_tool::skill::SkillLoadInvocation;
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn execution_uses_project_winner_and_settings_retain_disabled_names() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let system = root.path().join("system");
        write_skill(&project, "review", "project", "");
        write_skill(&system, "review", "system", "");
        let service = SkillCatalogService::with_roots(vec![
            (system, SkillScope::System),
            (project.clone(), SkillScope::Project),
        ]);
        let enabled = SkillsConfigRequest { disabled: vec![] };
        let disabled = SkillsConfigRequest {
            disabled: vec!["review".into()],
        };
        let policy = MaiSkillsConfig::default();

        let catalog = service
            .discover(&enabled, &policy, CancellationToken::new())
            .await
            .unwrap();
        let skill = catalog
            .load(
                "review",
                SkillLoadInvocation::Model,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            (
                skill.summary.source,
                skill.summary.provider_id.as_str(),
                skill.summary.resource_base,
            ),
            (
                SkillSourceKind::Project,
                PROVIDER_ID,
                pl_tool::skill::SkillResourceBase::Directory {
                    path: project.join("review"),
                },
            )
        );
        let execution = service
            .discover(&disabled, &policy, CancellationToken::new())
            .await
            .unwrap();
        let listed = service.list(&disabled, &policy).await.unwrap();
        assert!(execution.snapshot().skills.is_empty());
        assert_eq!(
            listed
                .skills
                .iter()
                .map(|skill| (skill.name.as_str(), skill.scope, skill.enabled))
                .collect::<Vec<_>>(),
            vec![("review", SkillScope::Project, false)]
        );
        assert!(
            service
                .list(
                    &enabled,
                    &MaiSkillsConfig {
                        enabled: false,
                        ..policy
                    }
                )
                .await
                .unwrap()
                .skills
                .iter()
                .all(|skill| !skill.enabled)
        );
    }

    #[tokio::test]
    async fn manual_selection_and_gestures_use_upstream_permissions() {
        let root = tempfile::tempdir().unwrap();
        write_skill(
            root.path(),
            "manual",
            "用户调用",
            "disable-model-invocation: true\n",
        );
        write_skill(
            root.path(),
            "model-only",
            "模型调用",
            "user-invocable: false\n",
        );
        let catalog =
            SkillCatalogService::with_roots(vec![(root.path().to_path_buf(), SkillScope::Project)])
                .discover(
                    &SkillsConfigRequest { disabled: vec![] },
                    &MaiSkillsConfig::default(),
                    CancellationToken::new(),
                )
                .await
                .unwrap();
        let loaded = catalog
            .load_user_invocations_with_selections(
                "/manual $manual $model-only",
                &["manual".into(), "missing".into()],
                "turn-1",
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            loaded
                .activations
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            vec!["manual"]
        );
        assert!(loaded.instruction.unwrap().contains("正文 manual"));
        assert!(
            catalog
                .load(
                    "manual",
                    SkillLoadInvocation::Model,
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
    }

    fn write_skill(root: &Path, name: &str, description: &str, permissions: &str) {
        let directory = root.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(SKILL_FILE_NAME),
            format!(
                "---\nname: {name}\ndescription: {description}\n{permissions}---\n正文 {name}\n"
            ),
        )
        .unwrap();
    }
}
