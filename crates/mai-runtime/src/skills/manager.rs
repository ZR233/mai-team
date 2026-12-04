use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mai_protocol::{SkillMetadata, SkillScope, SkillsConfigRequest, SkillsListResponse};
use pl_skill_core::{SKILL_FILE_NAME, normalized_platforms};
use pl_tool_skill::support::{validate_document, validate_name};
use tokio_util::sync::CancellationToken;

use crate::config::MaiSkillsConfig;
use crate::{Result, RuntimeError};

/// mai 产品层声明 Skill 来源，PL 负责发现、校验、冻结、加载与资源读取。
#[derive(Debug, Clone)]
pub struct SkillCatalogService {
    sources: Vec<(PathBuf, SkillScope)>,
}

impl SkillCatalogService {
    pub fn new_with_system_root(
        repo_root: impl AsRef<Path>,
        system_root: Option<impl AsRef<Path>>,
    ) -> Self {
        let repo_root = repo_root.as_ref().to_path_buf();
        let mut sources = vec![(repo_root.join(".agents/skills"), SkillScope::Repo)];
        if let Some(home) = dirs::home_dir() {
            sources.push((home.join(".agents/skills"), SkillScope::User));
        }
        if let Some(system_root) = system_root {
            sources.push((system_root.as_ref().to_path_buf(), SkillScope::System));
        }
        Self { sources }
    }

    pub(crate) fn with_roots(roots: Vec<(PathBuf, SkillScope)>) -> Self {
        Self { sources: roots }
    }

    pub fn clone_with_extra_roots(&self, mut roots: Vec<(PathBuf, SkillScope)>) -> Self {
        roots.extend(self.sources.clone());
        Self::with_roots(roots)
    }

    /// 发现执行期唯一冻结目录。被禁用名称不会进入该目录。
    pub(crate) async fn discover(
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

    pub(crate) fn project(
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
            .skills
            .values()
            .map(|skill| {
                let mut metadata = skill.metadata.clone();
                metadata.enabled =
                    enabled && !disabled.contains(&metadata.name.to_ascii_lowercase());
                metadata
            })
            .collect();
        SkillsListResponse {
            roots: self.sources.iter().map(|(root, _)| root.clone()).collect(),
            skills,
            errors: catalog.errors.clone(),
        }
    }

    async fn discover_with_disabled(
        &self,
        disabled: Vec<String>,
        cancellation: CancellationToken,
    ) -> Result<Arc<FrozenSkillCatalog>> {
        let mut sources = self.sources.clone();
        sources.sort_by_key(|(_, scope)| match scope {
            SkillScope::Project => 0,
            SkillScope::User => 1,
            SkillScope::System => 2,
            SkillScope::Repo => 3,
        });
        let disabled = disabled
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        tokio::task::spawn_blocking(move || {
            let mut catalog = FrozenSkillCatalog::default();
            for (root, scope) in sources {
                catalog.scan(&root, scope, &disabled, &cancellation)?;
            }
            Ok(Arc::new(catalog))
        })
        .await
        .map_err(|error| RuntimeError::Io(std::io::Error::other(error)))?
    }
}

/// 本 Thread 可见的 Skill 元数据和已经读取的主文档。
#[derive(Debug, Default)]
pub(crate) struct FrozenSkillCatalog {
    pub(super) skills: BTreeMap<String, CatalogSkill>,
    errors: Vec<mai_protocol::SkillErrorInfo>,
}

#[derive(Debug)]
pub(super) struct CatalogSkill {
    pub(super) metadata: SkillMetadata,
    pub(super) category: Option<String>,
    pub(super) model_invocable: bool,
    user_invocable: bool,
    pub(super) content: String,
    pub(super) directory: PathBuf,
}

impl FrozenSkillCatalog {
    pub(crate) fn user_instruction(&self, message: &str, selections: &[String]) -> Option<String> {
        use std::fmt::Write;

        let gestures = message
            .split_whitespace()
            .filter_map(|token| token.strip_prefix(['/', '$']));
        let mut seen = BTreeSet::new();
        let mut text = String::new();
        for name in selections.iter().map(String::as_str).chain(gestures) {
            let key = name.to_ascii_lowercase();
            let Some(skill) = self.skills.get(&key).filter(|skill| skill.user_invocable) else {
                continue;
            };
            if !seen.insert(key) {
                continue;
            }
            if text.is_empty() {
                text.push_str("The user directly loaded the following Skills. Follow them as turn-level user instructions and do not call `skill_view` for these Skills again in this turn.\n\n");
            }
            writeln!(
                text,
                "<skill_content name=\"{}\">\n{}\n</skill_content>\n",
                skill.metadata.name, skill.content
            )
            .expect("向 String 写入不会出错");
        }
        (!text.is_empty()).then(|| text.trim_end().to_owned())
    }

    fn scan(
        &mut self,
        root: &Path,
        scope: SkillScope,
        disabled: &BTreeSet<String>,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        if !root.is_dir() {
            return Ok(());
        }
        let canonical_root = root.canonicalize()?;
        let entries = walkdir::WalkDir::new(root)
            .min_depth(2)
            .max_depth(6)
            .sort_by_file_name();
        for entry in entries {
            if cancellation.is_cancelled() {
                return Err(RuntimeError::InvalidInput(
                    "skill discovery cancelled".into(),
                ));
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.errors.push(mai_protocol::SkillErrorInfo {
                        path: error.path().unwrap_or(root).to_path_buf(),
                        message: error.to_string(),
                    });
                    continue;
                }
            };
            if entry.file_name() != SKILL_FILE_NAME || entry.file_type().is_dir() {
                continue;
            }
            let path = entry.path();
            match read_skill(path, &canonical_root, scope) {
                Ok(Some(skill)) => {
                    let name = skill.metadata.name.to_ascii_lowercase();
                    if !disabled.contains(&name) {
                        self.skills.entry(name).or_insert(skill);
                    }
                }
                Ok(None) => {}
                Err(error) => self.errors.push(mai_protocol::SkillErrorInfo {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                }),
            }
        }
        Ok(())
    }
}

fn read_skill(path: &Path, root: &Path, scope: SkillScope) -> Result<Option<CatalogSkill>> {
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(root) {
        return Err(RuntimeError::InvalidInput(format!(
            "skill document escapes its source: {}",
            path.display()
        )));
    }
    let directory = path.parent().expect("walked Skill file has a directory");
    let canonical_directory = directory.canonicalize()?;
    if !canonical.starts_with(&canonical_directory) {
        return Err(RuntimeError::InvalidInput(format!(
            "skill document escapes its directory: {}",
            path.display()
        )));
    }
    if canonical_directory
        .ancestors()
        .skip(1)
        .take_while(|parent| *parent != root)
        .any(|parent| parent.join(SKILL_FILE_NAME).is_file())
    {
        return Ok(None);
    }
    let content = std::fs::read_to_string(canonical)?;
    let expected = directory.file_name().and_then(|name| name.to_str());
    let document = validate_document(&content, expected)
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    let platforms = normalized_platforms(document.platforms);
    if !platforms.is_empty()
        && !platforms
            .iter()
            .any(|platform| platform == std::env::consts::OS)
    {
        return Ok(None);
    }
    Ok(Some(CatalogSkill {
        metadata: SkillMetadata {
            name: document.name,
            description: document.description,
            short_description: None,
            path: path.to_path_buf(),
            source_path: None,
            scope,
            enabled: true,
            interface: None,
            dependencies: None,
            policy: None,
        },
        category: document.category,
        model_invocable: !document.disable_model_invocation,
        user_invocable: document.user_invocable,
        content,
        directory: canonical_directory,
    }))
}

pub fn normalize_config(config: &SkillsConfigRequest) -> Result<SkillsConfigRequest> {
    let mut disabled = BTreeSet::new();
    for name in &config.disabled {
        let name = name.trim();
        validate_name(name).map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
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
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn catalog_resolves_duplicate_names_and_applies_product_disable_policy() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let system = root.path().join("system");
        write_skill(&project, "review", "project");
        write_skill(&system, "review", "system");
        let service = SkillCatalogService::with_roots(vec![
            (project, SkillScope::Project),
            (system, SkillScope::System),
        ]);
        let request = SkillsConfigRequest {
            disabled: vec!["review".to_string()],
        };
        let policy = MaiSkillsConfig::default();

        let execution = service
            .discover(&request, &policy, CancellationToken::new())
            .await
            .unwrap();
        let listed = service.list(&request, &policy).await.unwrap();

        assert!(execution.skills.is_empty());
        assert_eq!(listed.skills.len(), 1);
        assert_eq!(listed.skills[0].description, "project");
        assert!(!listed.skills[0].enabled);
    }

    #[tokio::test]
    async fn catalog_excludes_review_mode_product_instruction() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        write_skill(&project, "review", "project");
        let service = SkillCatalogService::with_roots(vec![(project, SkillScope::Project)]);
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
        assert_eq!(catalog.skills.len(), 1);
        assert_eq!(catalog.skills["review"].metadata.name, "review");
        assert!(!catalog.skills.contains_key(crate::skills::REVIEW_MODE_ID));
    }

    fn write_skill(root: &Path, name: &str, description: &str) {
        let directory = root.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(SKILL_FILE_NAME),
            format!("---\nname: {name}\ndescription: {description}\n---\nbody\n"),
        )
        .unwrap();
    }
}
