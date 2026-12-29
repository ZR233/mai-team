use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex as StdMutex;

use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "$OUT_DIR/system-skills"]
struct EmbeddedSystemSkills;

#[derive(RustEmbed)]
#[folder = "$OUT_DIR/system-agents"]
struct EmbeddedSystemAgents;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmbeddedResourceRoot {
    Skills,
    Agents,
}

impl EmbeddedResourceRoot {
    fn out_dir_name(self) -> &'static str {
        match self {
            Self::Skills => "system-skills",
            Self::Agents => "system-agents",
        }
    }
}

static EMBEDDED_RESOURCE_RELEASE_LOCK: StdMutex<()> = StdMutex::new(());

pub(crate) fn release_embedded_system_skills(target_dir: &Path) -> io::Result<()> {
    release_embedded_resources::<EmbeddedSystemSkills>(target_dir, EmbeddedResourceRoot::Skills)?;
    if let Some(source_dir) = development_system_resource_source(EmbeddedResourceRoot::Skills) {
        overlay_system_resource_directory(&source_dir, target_dir)?;
    }
    Ok(())
}

pub(crate) fn release_embedded_system_agents(target_dir: &Path) -> io::Result<()> {
    release_embedded_resources::<EmbeddedSystemAgents>(target_dir, EmbeddedResourceRoot::Agents)?;
    if let Some(source_dir) = development_system_resource_source(EmbeddedResourceRoot::Agents) {
        overlay_system_resource_directory(&source_dir, target_dir)?;
    }
    Ok(())
}

fn development_system_resource_source(resource_root: EmbeddedResourceRoot) -> Option<PathBuf> {
    let source_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(resource_root.out_dir_name());
    if cfg!(debug_assertions) && source_dir.is_dir() {
        Some(source_dir)
    } else {
        None
    }
}

fn release_embedded_resources<E>(
    target_dir: &Path,
    resource_root: EmbeddedResourceRoot,
) -> io::Result<()>
where
    E: RustEmbed,
{
    let _guard = EMBEDDED_RESOURCE_RELEASE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !safe_system_resource_target(target_dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsafe system resource target: {}", target_dir.display()),
        ));
    }
    reset_system_resource_target(target_dir)?;
    for path in E::iter() {
        let path = path.as_ref();
        let Some(relative) = embedded_system_resource_relative_path(path, resource_root) else {
            continue;
        };
        let target = target_dir.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if let Some(asset) = E::get(path) {
            std::fs::write(target, asset.data.as_ref())?;
        }
    }
    Ok(())
}

fn reset_system_resource_target(target_dir: &Path) -> io::Result<()> {
    if !safe_system_resource_target(target_dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsafe system resource target: {}", target_dir.display()),
        ));
    }
    if target_dir.exists() {
        std::fs::remove_dir_all(target_dir)?;
    }
    std::fs::create_dir_all(target_dir)
}

fn overlay_system_resource_directory(source_dir: &Path, target_dir: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(source_dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        if matches!(file_name.to_str(), Some(".DS_Store")) {
            continue;
        }
        let target = target_dir.join(&file_name);
        if target.is_dir() {
            std::fs::remove_dir_all(&target)?;
        } else if target.exists() {
            std::fs::remove_file(&target)?;
        }
        let source = entry.path();
        if source.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_system_resource_directory(&source, &target)?;
        } else {
            std::fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

fn copy_system_resource_directory(source_dir: &Path, target_dir: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(source_dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        if matches!(file_name.to_str(), Some(".DS_Store")) {
            continue;
        }
        let source = entry.path();
        let target = target_dir.join(file_name);
        if source.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_system_resource_directory(&source, &target)?;
        } else {
            std::fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

fn safe_system_resource_target(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    !matches!(
        path.components().next_back(),
        None | Some(Component::RootDir | Component::Prefix(_))
    )
}

fn embedded_system_resource_relative_path(
    path: &str,
    resource_root: EmbeddedResourceRoot,
) -> Option<PathBuf> {
    let path = Path::new(path);
    let out_dir_name = resource_root.out_dir_name();
    let relative = if path.is_absolute() {
        path.strip_prefix(Path::new(env!("OUT_DIR")).join(out_dir_name))
            .ok()?
    } else {
        path
    };
    let relative = relative.strip_prefix(out_dir_name).unwrap_or(relative);
    safe_embedded_relative_path_from_path(relative)
}

fn safe_embedded_relative_path_from_path(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

#[cfg(test)]
fn embedded_system_skill_relative_path(path: &str) -> Option<PathBuf> {
    embedded_system_resource_relative_path(path, EmbeddedResourceRoot::Skills)
}

#[cfg(test)]
fn embedded_system_agent_relative_path(path: &str) -> Option<PathBuf> {
    embedded_system_resource_relative_path(path, EmbeddedResourceRoot::Agents)
}

#[cfg(test)]
fn safe_embedded_relative_path(path: &str) -> Option<PathBuf> {
    safe_embedded_relative_path_from_path(Path::new(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn assert_note_recovery_contract(contents: &str) {
        for clause in [
            "notStarted: true",
            "invalid_argument",
            "revision_mismatch",
            "stale_cursor",
            "patch_failed",
            "每项操作最多三次修正重试",
            "副作用未知、重试耗尽或最终对账失败",
            "以最新工具声明为准",
        ] {
            assert!(contents.contains(clause), "missing clause: {clause}");
        }
        assert!(!contents.contains("No files were modified before failure."));
        assert!(!contents.contains("nextLine == nil or nextLine == json.null"));
    }

    #[test]
    fn embedded_system_skills_release_to_target_dir() {
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("system-skills");

        release_embedded_system_skills(&target).expect("release skills");

        let skill_path = target.join("reviewer-agent-review-pr").join("SKILL.md");
        let contents = fs::read_to_string(skill_path).expect("skill contents");
        assert!(contents.contains("name: reviewer-agent-review-pr"));
        let (startup, _) = contents.split_once("入口核对完成后").unwrap();
        assert!(startup.contains("本文是 Mai 内置流程，不是项目审查入口"));
        assert!(startup.contains("用 `api` 查询 `skills_list` 和 `skill_view`"));
        assert!(!startup.contains("tools.github_api_request"));
        assert!(contents.contains("没有行内评论时省略 `body.comments`"));
        assert!(contents.contains("同一步骤日志只下载一次"));
        assert!(contents.contains(r#"range="lines", offset=1, limit=500"#));
        assert!(contents.contains("新提交或重跑必须重新取证"));
        assert!(contents.contains("遵循 Review 模式的必读入口和按需补读规则"));
        assert!(contents.contains("项目 Skill 只来自 `/project/repo`"));
        assert!(contents.contains("基线规则的来源、条款要点"));
        assert!(contents.contains("必读项无法加载时"));
        assert!(contents.contains("已有证据充分，不必扩读"));
        assert!(contents.contains("`skill_view` 的 `filePath` 补读对应章节"));
        assert!(contents.contains("触发条件、具体位置、可观察影响和判级依据"));
        assert!(!contents.contains("rust-code-quality"));
        assert!(!contents.contains("每一项 Skill，都必须调用"));
        assert!(contents.contains("`write_session_note` 且传入 `expectedRevision: 0`"));
        assert!(contents.contains("初始化笔记时仅写入不可变元数据"));
        assert!(contents.contains("不要添加进度勾选框"));
        assert!(
            contents.contains("将一个完整的 Markdown 记录块追加到虚拟路径 `session-note.md` 末尾")
        );
        assert!(contents.contains("`apply_session_note_patch`"));
        for field in [
            "- Status:",
            "- Severity:",
            "- File:",
            "- Lines:",
            "- Inline disposition:",
            "- Problem:",
            "- Impact and evidence:",
            "- Suggested fix:",
            "- Proposed review text:",
        ] {
            assert!(contents.contains(field), "missing finding field {field}");
        }
        assert!(contents.contains("绝不能替换或删除任何既有行"));
        assert!(contents.contains("先检查 `outputArtifacts`"));
        assert!(contents.contains("不能直接解码或保存为完整 JSON"));
        assert!(
            contents.contains("具体工具参数、补丁格式和有界分页示例通过 `api` 读取当前 SDK 声明")
        );
        assert!(contents.contains("绝不要维护进度清单"));
        assert!(contents.contains("绝不要原地修改旧记录块"));
        assert!(contents.contains("通读整份发现台账"));
        assert!(contents.contains("`startLine: 1`"));
        assert!(contents.contains("`maxLines: 500`"));
        assert!(contents.contains("已知最新版本号作为 `expectedRevision`"));
        assert!(contents.contains("非空 `nextStartLine`"));
        assert!(contents.contains("从第 1 行重新分页通读"));
        assert!(contents.contains("不要把它的可选游标用于终审对账"));
        assert!(contents.contains("一次逻辑终审请求"));
        assert!(contents.contains(
            "/tmp/.mai-team/skills/system/reviewer-agent-review-pr/scripts/review_pr_helper.py"
        ));
        assert!(contents.contains("不要先去探测 `/workspace/repo/scripts`"));
        assert!(contents.contains("每次 `exec` 调用都必须使用 `/workspace/repo` 作为 `cwd`"));
        assert!(!contents.contains("skill:///reviewer-agent-review-pr/scripts"));
        assert!(contents.contains("<!-- mai-review-job:CURRENT_JOB_ID -->"));
        assert!(contents.contains("无标记的审查或针对其他 head 的审查"));
        assert!(contents.contains("绝不要仅仅因为存在早先的 Mai 审查就返回 `review_submitted`"));
        assert!(!contents.contains("POSIX `sh`"));
        assert!(!contents.contains("`bash -lc`"));
        assert!(!contents.contains("/tmp/mai-review-findings.md"));
    }

    #[test]
    fn embedded_system_agents_release_to_target_dir() {
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("system-agents");

        release_embedded_system_agents(&target).expect("release agents");

        let maintainer_path = target.join("project-maintainer").join("AGENT.md");
        let reviewer_path = target.join("project-reviewer").join("AGENT.md");
        let contents = fs::read_to_string(maintainer_path).expect("agent contents");
        assert!(contents.contains("id: project-maintainer"));
        let reviewer_contents = fs::read_to_string(reviewer_path).expect("reviewer contents");
        assert!(reviewer_contents.contains("`write_session_note`"));
        assert!(reviewer_contents.contains("`apply_session_note_patch`"));
        assert!(reviewer_contents.contains("`search_session_note`"));
        assert!(reviewer_contents.contains("`read_session_note`"));
        assert_note_recovery_contract(&reviewer_contents);
        assert!(reviewer_contents.contains("一次逻辑终审请求"));
        assert!(reviewer_contents.contains("精确当前 Job 标记"));
        assert!(
            reviewer_contents.contains("每次 `exec` 调用都必须保持 `cwd` 为 `/workspace/repo`")
        );
        assert!(reviewer_contents.contains("绝不能作为本 Job 的 `review_submitted` 结果上报"));
        assert!(!reviewer_contents.contains("POSIX `sh`"));
        assert!(!reviewer_contents.contains("`bash -lc`"));
        assert!(!reviewer_contents.contains("/tmp/mai-review-findings.md"));
    }

    #[test]
    fn embedded_system_skills_release_overwrites_target_dir() {
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("system-skills");
        fs::create_dir_all(&target).expect("mkdir");
        fs::write(target.join("stale.txt"), "old").expect("write stale");

        release_embedded_system_skills(&target).expect("release skills");

        assert!(!target.join("stale.txt").exists());
        let expected = target.join("reviewer-agent-review-pr").join("SKILL.md");
        assert!(
            expected.exists(),
            "expected {}, found {:?}",
            expected.display(),
            list_relative_files(&target)
        );
    }

    #[test]
    fn debug_system_skills_release_overlays_source_tree() {
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("system-skills");

        release_embedded_system_skills(&target).expect("release skills");

        let skill_path = target.join("reviewer-agent-review-pr").join("SKILL.md");
        let contents = fs::read_to_string(skill_path).expect("skill contents");
        assert!(contents.contains("系统选择器（system selector）负责在本技能启动前选定目标 PR"));
        assert!(!contents.contains("select-pr --prs"));
        assert_note_recovery_contract(&contents);
    }

    #[test]
    fn debug_system_agents_release_overlays_source_tree() {
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("system-agents");

        release_embedded_system_agents(&target).expect("release agents");

        let reviewer_path = target.join("project-reviewer").join("AGENT.md");
        let contents = fs::read_to_string(reviewer_path).expect("agent contents");
        assert!(contents.contains("审查 Mai 选定的那一个目标 Pull Request"));
        assert!(!contents.contains("one eligible pull request"));
    }

    fn list_relative_files(root: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                collect_relative_files(root, &entry.path(), &mut files);
            }
        }
        files.sort();
        files
    }

    fn collect_relative_files(root: &Path, path: &Path, files: &mut Vec<PathBuf>) {
        if path.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    collect_relative_files(root, &entry.path(), files);
                }
            }
        } else if let Ok(relative) = path.strip_prefix(root) {
            files.push(relative.to_path_buf());
        }
    }

    #[test]
    fn safe_embedded_relative_path_rejects_parent_components() {
        assert_eq!(
            safe_embedded_relative_path("reviewer-agent-review-pr/SKILL.md"),
            Some(PathBuf::from("reviewer-agent-review-pr").join("SKILL.md"))
        );
        assert_eq!(
            embedded_system_skill_relative_path("system-skills/reviewer-agent-review-pr/SKILL.md"),
            Some(PathBuf::from("reviewer-agent-review-pr").join("SKILL.md"))
        );
        assert_eq!(safe_embedded_relative_path("../SKILL.md"), None);
        assert_eq!(safe_embedded_relative_path("/tmp/SKILL.md"), None);
        assert_eq!(
            embedded_system_skill_relative_path(
                &Path::new(env!("OUT_DIR"))
                    .join("system-skills")
                    .join("reviewer-agent-review-pr")
                    .join("SKILL.md")
                    .to_string_lossy()
            ),
            Some(PathBuf::from("reviewer-agent-review-pr").join("SKILL.md"))
        );
        assert_eq!(
            embedded_system_agent_relative_path(
                &Path::new(env!("OUT_DIR"))
                    .join("system-agents")
                    .join("project-maintainer")
                    .join("AGENT.md")
                    .to_string_lossy()
            ),
            Some(PathBuf::from("project-maintainer").join("AGENT.md"))
        );
    }

    #[test]
    fn system_skills_release_rejects_root_target() {
        assert!(!safe_system_resource_target(Path::new("")));
        assert!(!safe_system_resource_target(Path::new("/")));
        assert!(safe_system_resource_target(Path::new("/tmp/system-skills")));
    }
}
