use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mai_protocol::{SkillMetadata, SkillScope, SkillsConfigRequest, SkillsListResponse};
use pl_tool::skill::{
    FileSystemSkillProvider, FrozenSkillCatalog, SkillDirectorySource, SkillProviderRequest,
    SkillRegistry, SkillResourceBase, SkillSourceKind,
};
use tokio_util::sync::CancellationToken;

use crate::config::MaiSkillsConfig;
use crate::{Result, RuntimeError};

/// Mai 声明 Skill 来源和禁用策略；PL 冻结授权来源，在调用时发现、校验与加载。
#[derive(Debug, Clone)]
pub struct SkillCatalogService {
    workspace_root: PathBuf,
    sources: Vec<SkillDirectorySource>,
}

impl SkillCatalogService {
    pub fn new_with_system_root(
        repo_root: impl AsRef<Path>,
        system_root: Option<impl AsRef<Path>>,
    ) -> Self {
        let repo_root = repo_root.as_ref().to_path_buf();
        let mut sources = vec![SkillDirectorySource::new(
            repo_root.join(".agents/skills"),
            SkillSourceKind::External,
        )];
        if let Some(home) = dirs::home_dir() {
            sources.push(SkillDirectorySource::new(
                home.join(".agents/skills"),
                SkillSourceKind::User,
            ));
        }
        if let Some(system_root) = system_root {
            sources.push(SkillDirectorySource::new(
                system_root.as_ref(),
                SkillSourceKind::System,
            ));
        }
        Self {
            workspace_root: repo_root,
            sources,
        }
    }

    pub fn with_roots(
        workspace_root: impl Into<PathBuf>,
        roots: Vec<(PathBuf, SkillScope)>,
    ) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            sources: skill_sources(roots),
        }
    }

    pub fn clone_with_extra_roots(&self, roots: Vec<(PathBuf, SkillScope)>) -> Self {
        let mut sources = skill_sources(roots);
        sources.extend(self.sources.clone());
        Self {
            workspace_root: self.workspace_root.clone(),
            sources,
        }
    }

    /// 首次发现用于页面投影和容器物化；工具持有 discovery_sources，后续调用重新发现。
    pub async fn discover(
        &self,
        request: &SkillsConfigRequest,
        policy: &MaiSkillsConfig,
        cancellation: CancellationToken,
    ) -> Result<Arc<FrozenSkillCatalog>> {
        self.discover_with_disabled(effective_disabled(request, policy), cancellation)
            .await
    }

    /// 为设置与项目页面发现完整目录，再投影产品启用状态。
    pub async fn list(
        &self,
        request: &SkillsConfigRequest,
        policy: &MaiSkillsConfig,
    ) -> Result<SkillsListResponse> {
        let catalog = self
            .discover_with_disabled(Vec::new(), CancellationToken::new())
            .await?;
        Ok(self.project(&catalog, request, policy))
    }

    pub fn project(
        &self,
        catalog: &FrozenSkillCatalog,
        request: &SkillsConfigRequest,
        policy: &MaiSkillsConfig,
    ) -> SkillsListResponse {
        let disabled = effective_disabled(request, policy)
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        let enabled = policy.enabled;
        let skills = catalog
            .snapshot()
            .skills
            .iter()
            .map(|skill| SkillMetadata {
                name: skill.name.clone(),
                description: skill.description.clone(),
                short_description: None,
                path: skill_document_path(&skill.resource_base),
                source_path: None,
                scope: product_scope(skill.source),
                enabled: enabled && !disabled.contains(&skill.name.to_ascii_lowercase()),
                interface: None,
                dependencies: None,
                policy: None,
            })
            .collect();
        let errors = catalog
            .snapshot()
            .warnings
            .iter()
            .map(|message| mai_protocol::SkillErrorInfo {
                path: PathBuf::new(),
                message: message.clone(),
            })
            .collect();
        SkillsListResponse {
            roots: self
                .sources
                .iter()
                .map(|source| source.root.clone())
                .collect(),
            skills,
            errors,
        }
    }

    async fn discover_with_disabled(
        &self,
        disabled: Vec<String>,
        cancellation: CancellationToken,
    ) -> Result<Arc<FrozenSkillCatalog>> {
        let provider = FileSystemSkillProvider::from_directories(
            "mai-filesystem-skills",
            self.sources.clone(),
        )
        .map_err(RuntimeError::Model)?;
        let registry = SkillRegistry::new();
        let _filesystem_registration = registry
            .register(Arc::new(provider))
            .map_err(RuntimeError::Model)?;
        let config = pl_tool::skill::SkillsConfig {
            auto_learn: false,
            disabled,
            ..Default::default()
        };
        let catalog = registry
            .discover(SkillProviderRequest {
                workspace_root: self.workspace_root.clone(),
                config,
                system_dir: None,
                cancellation,
            })
            .await
            .map_err(RuntimeError::Model)?;
        if !catalog.snapshot().complete {
            return Err(RuntimeError::InvalidInput(format!(
                "Skill directory discovery is incomplete: {}",
                catalog.snapshot().warnings.join("; "),
            )));
        }
        Ok(Arc::new(catalog))
    }
}

pub fn normalize_config(config: &SkillsConfigRequest) -> Result<SkillsConfigRequest> {
    let mut disabled = BTreeSet::new();
    for name in &config.disabled {
        let name = name.trim();
        pl_tool::skill::validate_skill_name(name).map_err(RuntimeError::Model)?;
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

fn skill_sources(roots: Vec<(PathBuf, SkillScope)>) -> Vec<SkillDirectorySource> {
    roots
        .into_iter()
        .map(|(root, scope)| SkillDirectorySource::new(root, framework_scope(scope)))
        .collect()
}

fn framework_scope(scope: SkillScope) -> SkillSourceKind {
    match scope {
        SkillScope::Project => SkillSourceKind::Project,
        SkillScope::Repo => SkillSourceKind::External,
        SkillScope::User => SkillSourceKind::User,
        SkillScope::System => SkillSourceKind::System,
    }
}

fn product_scope(scope: SkillSourceKind) -> SkillScope {
    match scope {
        SkillSourceKind::Project => SkillScope::Project,
        SkillSourceKind::User => SkillScope::User,
        SkillSourceKind::System => SkillScope::System,
        SkillSourceKind::External => SkillScope::Repo,
    }
}

fn skill_document_path(base: &SkillResourceBase) -> PathBuf {
    match base {
        SkillResourceBase::Directory { path } => path.join(pl_tool::skill::SKILL_FILE_NAME),
        SkillResourceBase::Url { .. } | SkillResourceBase::Opaque { .. } => PathBuf::new(),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn pl_catalog_resolves_duplicate_names_and_applies_product_disable_policy() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let system = root.path().join("system");
        write_skill(&project, "review", "project");
        write_skill(&system, "review", "system");
        let service = SkillCatalogService::with_roots(
            root.path(),
            vec![(project, SkillScope::Project), (system, SkillScope::System)],
        );
        let request = SkillsConfigRequest {
            disabled: vec!["review".to_string()],
        };
        let policy = MaiSkillsConfig::default();

        let execution = service
            .discover(&request, &policy, CancellationToken::new())
            .await
            .unwrap();
        let listed = service.list(&request, &policy).await.unwrap();

        assert!(execution.snapshot().skills.is_empty());
        assert_eq!(listed.skills.len(), 1);
        assert_eq!(listed.skills[0].description, "project");
        assert!(!listed.skills[0].enabled);
    }

    #[tokio::test]
    async fn catalog_excludes_review_mode_product_instruction() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        write_skill(&project, "review", "project");
        let service =
            SkillCatalogService::with_roots(root.path(), vec![(project, SkillScope::Project)]);
        let request = SkillsConfigRequest {
            disabled: Vec::new(),
        };

        let catalog = service
            .discover(
                &request,
                &MaiSkillsConfig::default(),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        // Review Mode 是产品固定指令，只包含文件系统 Skill 目录。
        assert_eq!(catalog.snapshot().skills.len(), 1);
        assert_eq!(catalog.snapshot().skills[0].name, "review");
        assert!(!catalog.snapshot().skills.iter().any(|skill| {
            skill
                .name
                .eq_ignore_ascii_case(crate::skills::REVIEW_MODE_ID)
        }));
        assert!(
            catalog
                .load(
                    crate::skills::REVIEW_MODE_ID,
                    pl_tool::skill::SkillLoadInvocation::Model,
                    CancellationToken::new(),
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn frozen_sources_rediscover_new_skills_without_expanding_roots() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let unrelated = root.path().join("unrelated");
        std::fs::create_dir_all(&project).unwrap();
        let service = SkillCatalogService::with_roots(
            root.path(),
            vec![(project.clone(), SkillScope::Project)],
        );
        let catalog = service
            .discover(
                &SkillsConfigRequest { disabled: vec![] },
                &MaiSkillsConfig::default(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let sources = catalog.discovery_sources();
        write_skill(&project, "new-skill", "newly installed");
        write_skill(&unrelated, "other-skill", "outside authorized roots");

        let discovered = sources.discover(CancellationToken::new()).await.unwrap();

        assert!(catalog.snapshot().skills.is_empty());
        assert_eq!(
            discovered
                .snapshot()
                .skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            vec!["new-skill"],
        );
        assert_eq!(
            sources.authorization(),
            discovered.discovery_sources().authorization()
        );
    }

    fn write_skill(root: &Path, name: &str, description: &str) {
        let directory = root.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(pl_tool::skill::SKILL_FILE_NAME),
            format!("---\nname: {name}\ndescription: {description}\n---\nbody\n"),
        )
        .unwrap();
    }
}
