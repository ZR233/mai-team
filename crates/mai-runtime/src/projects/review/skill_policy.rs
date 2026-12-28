use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use any_agent::thread::extensions::ExtensionRecord;
use mai_protocol::SkillScope;
use pl_tool::skill::{
    FrozenSkillCatalog, SKILL_VIEW_EXTENSION_FORMAT, SkillMetadata, SkillResourceBase,
    SkillSourceKind, saved_skill_document, validate_skill_name,
};

use crate::projects::skills;
use crate::{Result, RuntimeError};

const POLICY_FILE: &str = "mai-review.json";
const POLICY_SOURCE: &str = "/project/repo/.agents/skills/mai-review.json";
const FILESYSTEM_PROVIDER: &str = "mai-filesystem-skills";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SkillPolicy {
    required_skills: Vec<String>,
}

/// 读取已由 Review 准备流程从基线导出的声明，不扫描技能正文。
pub(crate) fn read_required_skills(cache_dir: &Path) -> Result<Vec<String>> {
    let root = skills::roots(cache_dir)
        .into_iter()
        .find_map(|(root, scope)| (scope == SkillScope::Project).then_some(root))
        .ok_or_else(|| policy_error("找不到项目技能缓存根"))?;
    let bytes = match fs::read(root.join(POLICY_FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(policy_error(format!("无法读取声明：{error}"))),
    };
    // serde 的 struct 也可以接受位置数组，先限制声明的 JSON 根必须是对象。
    if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return Err(policy_error("声明必须是 {\"requiredSkills\":[...]} 对象"));
    }
    let policy: SkillPolicy = serde_json::from_slice(&bytes).map_err(|error| {
        policy_error(format!("声明必须是 {{\"requiredSkills\":[...]}}：{error}"))
    })?;
    let mut seen = HashSet::new();
    for name in &policy.required_skills {
        validate_skill_name(name)
            .map_err(|error| policy_error(format!("非法技能名称 {name:?}：{error}")))?;
        // 目录用 ASCII 大小写不敏感查找，但不会替调用者去除空白。
        if name.trim() != name {
            return Err(policy_error(format!("技能名称不得包含首尾空白：{name:?}")));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(policy_error(format!("必读技能名称重复：{name:?}")));
        }
    }
    Ok(policy.required_skills)
}

/// Thread 装配时 ReviewContext 尚未附加，直接从该 Job 的冻结缓存读取声明。
pub(crate) fn validate_catalog(
    cache_dir: &Path,
    catalog: Option<&FrozenSkillCatalog>,
) -> Result<()> {
    required_documents(cache_dir, &read_required_skills(cache_dir)?, catalog)?;
    Ok(())
}

/// GitHub 写入使用冻结 manifest 和 SDK 已提交的当前线程扩展，不回读工具历史。
pub(crate) fn validate_write_receipts(
    cache_dir: &Path,
    required: &[String],
    catalog: Option<&FrozenSkillCatalog>,
    extensions: &BTreeMap<String, ExtensionRecord>,
) -> Result<()> {
    let documents = required_documents(cache_dir, required, catalog)?;
    if documents.is_empty() {
        return Ok(());
    }
    let receipts = extensions
        .values()
        .filter(|record| record.payload.format() == SKILL_VIEW_EXTENSION_FORMAT)
        .filter_map(|record| saved_skill_document(&record.payload).ok().flatten())
        .collect::<Vec<_>>();
    let missing = documents
        .iter()
        .filter(|document| {
            // 物理来源已由 required_documents 验证；回执只携带容器挂载的展示路径。
            let display_base = SkillResourceBase::Directory {
                path: crate::instructions::container_skill_dir(SkillScope::Project, &document.name),
            };
            !receipts.iter().any(|receipt| {
                document.name.eq_ignore_ascii_case(&receipt.name)
                    && document.provider_id == receipt.provider_id
                    && document.source == receipt.source
                    && receipt.resource_base == display_base
            })
        })
        .map(|document| document.name.as_str())
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(policy_error(format!(
            "GitHub 写入未授权：当前 Review 线程缺少可信项目主文档的读取凭据：{}。请先用 skill_view 成功读取这些技能的 SKILL.md；参考文件、失败或其他来源的记录不算。",
            missing.join("、")
        )));
    }
    Ok(())
}

fn required_documents<'a>(
    cache_dir: &Path,
    required: &[String],
    catalog: Option<&'a FrozenSkillCatalog>,
) -> Result<Vec<&'a SkillMetadata>> {
    if required.is_empty() {
        return Ok(Vec::new());
    }
    let catalog = catalog.ok_or_else(|| {
        policy_error(format!(
            "技能已禁用或目录未装配，无法读取必读技能：{}",
            required.join("、")
        ))
    })?;
    let snapshot = catalog.snapshot();
    if !snapshot.complete {
        return Err(policy_error(format!(
            "技能目录报告不完整，无法校验必读技能：{}",
            required.join("、")
        )));
    }
    let roots = skills::roots(cache_dir)
        .into_iter()
        .filter(|(_, scope)| *scope == SkillScope::Project)
        .map(|(root, _)| {
            root.canonicalize()
                .map_err(|error| policy_error(format!("无法解析本 Job 项目技能根：{error}")))
        })
        .collect::<Result<Vec<PathBuf>>>()?;
    required
        .iter()
        .map(|name| {
            let skill = catalog
                .find(name)
                .ok_or_else(|| policy_error(format!("必读技能 {name:?} 缺失、已禁用或无法载入")))?;
            if catalog.is_ambiguous(name) {
                return Err(policy_error(format!("必读技能 {name:?} 在胜出来源中重名")));
            }
            if skill.source != SkillSourceKind::Project
                || skill.provider_id.as_str() != FILESYSTEM_PROVIDER
                || !matches!(&skill.resource_base, SkillResourceBase::Directory { path }
                if path.canonicalize().is_ok_and(|path| {
                    roots.iter().any(|root| path != *root && path.starts_with(root))
                }))
            {
                return Err(policy_error(format!(
                    "必读技能 {name:?} 不是本 Job 基线中的项目技能"
                )));
            }
            if !skill.invocation.model_invocable {
                return Err(policy_error(format!("必读技能 {name:?} 不允许模型调用")));
            }
            Ok(skill)
        })
        .collect()
}

fn policy_error(message: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::InvalidInput(format!("项目审查技能声明 `{POLICY_SOURCE}`：{message}"))
}

#[cfg(test)]
mod tests;
