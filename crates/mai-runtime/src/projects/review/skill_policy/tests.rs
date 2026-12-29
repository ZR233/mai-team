use std::sync::Arc;

use any_agent::context::OpaquePayload;
use any_agent::thread::extensions::ExtensionMutation;
use pl_agent_tool::Tool;
use pl_tool::invocation::WorkspaceInvocation;
use pl_tool::skill::{
    FileSystemSkillProvider, SkillDirectoryMapping, SkillDirectorySource, SkillProviderRequest,
    SkillRegistry, SkillsConfig, ThreadSkillKind, ThreadSkillTool, native_skill_view_effect,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

const REQUIRED: &str = r#"{"requiredSkills":["project-review"]}"#;

fn project_root(cache: &Path) -> PathBuf {
    skills::roots(cache).into_iter().next().unwrap().0
}

fn declaration(cache: &Path, content: &str) {
    let root = project_root(cache);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(POLICY_FILE), content).unwrap();
}

fn skill(directory: &Path, name: &str, frontmatter: &str) {
    fs::create_dir_all(directory).unwrap();
    fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: 审查相关流程\n{frontmatter}---\n审查入口正文\n"),
    )
    .unwrap();
}

async fn catalog(
    cache: &Path,
    provider: &str,
    sources: Vec<SkillDirectorySource>,
    config: SkillsConfig,
) -> FrozenSkillCatalog {
    let registry = SkillRegistry::new();
    let _registration = registry
        .register(Arc::new(
            FileSystemSkillProvider::from_directories(provider, sources).unwrap(),
        ))
        .unwrap();
    registry
        .discover(SkillProviderRequest {
            workspace_root: cache.to_path_buf(),
            config,
            system_dir: None,
            cancellation: Default::default(),
        })
        .await
        .unwrap()
}

async fn call_skill(
    catalog: &Arc<FrozenSkillCatalog>,
    kind: ThreadSkillKind,
    args: Value,
) -> any_agent::tool::ToolOutput {
    ThreadSkillTool::from_catalog(Arc::clone(catalog), kind, kind.declaration())
        .unwrap()
        .with_directory_mapping(|skill, _| {
            Ok(Some(SkillDirectoryMapping {
                path: crate::instructions::container_skill_dir(SkillScope::Project, &skill.name),
                execution_domain: "workspace".into(),
            }))
        })
        .execute(
            OpaquePayload::new("application/json", 1, args.to_string()).unwrap(),
            WorkspaceInvocation {
                owner_id: "reviewer".into(),
                call_id: "skill-call".into(),
                cancellation: Default::default(),
                grant: Default::default(),
                tasks: None,
            },
        )
        .await
        .unwrap()
}

#[test]
fn missing_and_empty_declarations_do_not_require_a_catalog_or_receipts() {
    let cache = tempfile::tempdir().unwrap();
    let path = cache.path();
    for configured in [false, true] {
        if configured {
            declaration(path, r#"{"requiredSkills":[]}"#);
        }
        assert_eq!(read_required_skills(path).unwrap(), Vec::<String>::new());
        validate_catalog(path, None).unwrap();
        validate_write_receipts(path, &[], None, &BTreeMap::new()).unwrap();
    }
}

#[test]
fn declaration_requires_one_strict_object_and_valid_unique_names() {
    let cache = tempfile::tempdir().unwrap();
    for invalid in [
        "",
        r#"{}"#,
        r#"[["project-review"]]"#,
        r#"{"requiredSkills":null}"#,
        r#"{"requiredSkills":["project-review",1]}"#,
        r#"{"requiredSkills":[],"extra":true}"#,
        r#"{"requiredSkills":[],"requiredSkills":[]}"#,
        r#"{"requiredSkills":["some/name"]}"#,
        r#"{"requiredSkills":[".."]}"#,
        r#"{"requiredSkills":[" project-review"]}"#,
        r#"{"requiredSkills":["project-review","Project-Review"]}"#,
        r#"{"requiredSkills":[]} {}"#,
    ] {
        declaration(cache.path(), invalid);
        let error = read_required_skills(cache.path()).unwrap_err().to_string();
        assert!(error.contains(POLICY_SOURCE), "{error} for {invalid:?}");
    }
    let path = project_root(cache.path()).join(POLICY_FILE);
    fs::remove_file(&path).unwrap();
    fs::create_dir(path).unwrap();
    let error = read_required_skills(cache.path()).unwrap_err().to_string();
    assert!(error.contains("无法读取声明"), "{error}");
}

#[tokio::test]
async fn required_catalog_rejects_absent_disabled_and_incomplete_discovery() {
    let cache = tempfile::tempdir().unwrap();
    let path = cache.path();
    declaration(path, REQUIRED);
    let root = project_root(path);
    let project = || SkillDirectorySource::new(&root, SkillSourceKind::Project);
    assert!(
        validate_catalog(path, None)
            .unwrap_err()
            .to_string()
            .contains("技能已禁用")
    );
    let missing = catalog(
        path,
        FILESYSTEM_PROVIDER,
        vec![project()],
        Default::default(),
    )
    .await;
    assert!(
        validate_catalog(path, Some(&missing))
            .unwrap_err()
            .to_string()
            .contains("缺失")
    );
    let directory = root.join("project-review");
    skill(&directory, "project-review", "");
    let disabled = catalog(
        path,
        FILESYSTEM_PROVIDER,
        vec![project()],
        SkillsConfig {
            disabled: vec!["project-review".into()],
            ..Default::default()
        },
    )
    .await;
    assert!(validate_catalog(path, Some(&disabled)).is_err());
    let incomplete = catalog(
        path,
        FILESYSTEM_PROVIDER,
        vec![
            project(),
            SkillDirectorySource::new(root.join(POLICY_FILE), SkillSourceKind::System),
        ],
        Default::default(),
    )
    .await;
    assert!(
        validate_catalog(path, Some(&incomplete))
            .unwrap_err()
            .to_string()
            .contains("目录报告不完整")
    );
    skill(
        &directory,
        "project-review",
        "disable-model-invocation: true\n",
    );
    let user_only = catalog(
        path,
        FILESYSTEM_PROVIDER,
        vec![project()],
        Default::default(),
    )
    .await;
    assert!(
        validate_catalog(path, Some(&user_only))
            .unwrap_err()
            .to_string()
            .contains("不允许模型调用")
    );
}

#[tokio::test]
async fn project_precedence_is_not_ambiguity_but_two_winners_in_one_root_are() {
    let cache = tempfile::tempdir().unwrap();
    let path = cache.path();
    declaration(path, REQUIRED);
    let root = project_root(path);
    let other = path.join("other");
    skill(&root.join("project-review"), "project-review", "");
    skill(&other.join("project-review"), "project-review", "");
    let project = || SkillDirectorySource::new(&root, SkillSourceKind::Project);
    let system = || SkillDirectorySource::new(&other, SkillSourceKind::System);
    let selected = catalog(
        path,
        FILESYSTEM_PROVIDER,
        vec![project(), system()],
        Default::default(),
    )
    .await;
    validate_catalog(path, Some(&selected)).unwrap();
    let only_system = catalog(
        path,
        FILESYSTEM_PROVIDER,
        vec![system()],
        Default::default(),
    )
    .await;
    assert!(validate_catalog(path, Some(&only_system)).is_err());
    let other_project = catalog(
        path,
        FILESYSTEM_PROVIDER,
        vec![SkillDirectorySource::new(&other, SkillSourceKind::Project)],
        Default::default(),
    )
    .await;
    assert!(validate_catalog(path, Some(&other_project)).is_err());
    let other_provider = catalog(path, "other", vec![project()], Default::default()).await;
    assert!(validate_catalog(path, Some(&other_provider)).is_err());

    skill(&root.join("alternate/project-review"), "project-review", "");
    let two = catalog(
        path,
        FILESYSTEM_PROVIDER,
        vec![project(), system()],
        Default::default(),
    )
    .await;
    assert!(
        validate_catalog(path, Some(&two))
            .unwrap_err()
            .to_string()
            .contains("胜出来源中重名")
    );
}

#[tokio::test]
async fn validation_finds_required_skill_even_if_listing_truncates_it() {
    let cache = tempfile::tempdir().unwrap();
    let path = cache.path();
    declaration(path, r#"{"requiredSkills":["z-review"]}"#);
    let root = project_root(path);
    skill(&root.join("z-review"), "z-review", "");
    skill(&root.join("a-review"), "a-review", "");
    let catalog = Arc::new(
        catalog(
            path,
            FILESYSTEM_PROVIDER,
            vec![SkillDirectorySource::new(root, SkillSourceKind::Project)],
            Default::default(),
        )
        .await,
    );
    let listing = call_skill(
        &catalog,
        ThreadSkillKind::List,
        json!({"query": "a-review", "limit": 1}),
    )
    .await;
    let visible = listing.data().unwrap();
    assert!(visible["truncated"].as_bool().unwrap());
    assert_eq!(visible["skills"][0]["name"], json!("a-review"));
    validate_catalog(path, Some(&catalog)).unwrap();
}

#[tokio::test]
async fn writes_require_current_thread_committed_main_receipts_and_accept_restored_receipts() {
    let cache = tempfile::tempdir().unwrap();
    let path = cache.path();
    declaration(path, REQUIRED);
    let root = project_root(path);
    let directory = root.join("project-review");
    skill(&directory, "project-review", "");
    fs::create_dir(directory.join("references")).unwrap();
    fs::write(directory.join("references/guide.md"), "参考资料").unwrap();
    let job_catalog = Arc::new(
        catalog(
            path,
            FILESYSTEM_PROVIDER,
            vec![SkillDirectorySource::new(root, SkillSourceKind::Project)],
            Default::default(),
        )
        .await,
    );
    let required = read_required_skills(path).unwrap();
    // 写入检查只使用已经固化的 manifest；缓存中的声明不是重新授权来源。
    fs::remove_file(project_root(path).join(POLICY_FILE)).unwrap();
    let verify = |extensions: &BTreeMap<String, ExtensionRecord>| {
        validate_write_receipts(path, &required, Some(&job_catalog), extensions)
    };
    let mut current = BTreeMap::new();
    let main = call_skill(
        &job_catalog,
        ThreadSkillKind::View,
        json!({"name":"project-review"}),
    )
    .await;
    let original_document = main.data().unwrap().clone();
    assert_eq!(
        original_document["skill"]["resourceBase"]["path"],
        json!(crate::instructions::container_skill_dir(
            SkillScope::Project,
            "project-review"
        ))
    );
    let main = native_skill_view_effect(main, &current).unwrap();
    let [ExtensionMutation::Put { id, payload, .. }] = main.extension_mutations() else {
        panic!("成功读取正文必须生成扩展");
    };
    // 工具已返回但 SDK 未提交时，以及另一线程没有此扩展时，都不能授权。
    assert!(verify(&current).is_err());
    let reference = call_skill(
        &job_catalog,
        ThreadSkillKind::View,
        json!({"name":"project-review","filePath":"references/guide.md"}),
    )
    .await;
    let reference_document = reference.data().unwrap().clone();
    assert!(
        native_skill_view_effect(reference, &current)
            .unwrap()
            .extension_mutations()
            .is_empty()
    );
    assert!(verify(&current).is_err());

    let mut failed_document = original_document.clone();
    failed_document["success"] = json!(false);
    let mut different_source = original_document.clone();
    different_source["skill"]["source"] = json!("system");
    let mut different_provider = original_document.clone();
    different_provider["skill"]["providerId"] = json!("other-provider");
    let mut different_job = original_document.clone();
    different_job["skill"]["resourceBase"]["path"] = json!(path.join("another-job"));
    let mut physical_path = original_document.clone();
    physical_path["skill"]["resourceBase"]["path"] = json!(directory);
    let mut arbitrary_path = original_document.clone();
    arbitrary_path["skill"]["resourceBase"]["path"] =
        json!("/project/repo/.agents/skills/project-review");
    let mut different_name = original_document.clone();
    different_name["skill"]["name"] = json!("other-review");
    for (format, version, content) in [
        (
            SKILL_VIEW_EXTENSION_FORMAT,
            1,
            reference_document.to_string(),
        ),
        (SKILL_VIEW_EXTENSION_FORMAT, 1, failed_document.to_string()),
        (SKILL_VIEW_EXTENSION_FORMAT, 1, different_source.to_string()),
        (
            SKILL_VIEW_EXTENSION_FORMAT,
            1,
            different_provider.to_string(),
        ),
        (SKILL_VIEW_EXTENSION_FORMAT, 1, different_job.to_string()),
        (SKILL_VIEW_EXTENSION_FORMAT, 1, physical_path.to_string()),
        (SKILL_VIEW_EXTENSION_FORMAT, 1, arbitrary_path.to_string()),
        (SKILL_VIEW_EXTENSION_FORMAT, 1, different_name.to_string()),
        (SKILL_VIEW_EXTENSION_FORMAT, 1, "{".into()),
        (
            SKILL_VIEW_EXTENSION_FORMAT,
            2,
            original_document.to_string(),
        ),
        ("unrelated.extension", 1, original_document.to_string()),
    ] {
        current.insert(
            id.clone(),
            ExtensionRecord {
                revision: 1,
                payload: OpaquePayload::new(format, version, content).unwrap(),
            },
        );
        assert!(
            verify(&current)
                .unwrap_err()
                .to_string()
                .contains("缺少可信项目主文档"),
            "{format}@{version}"
        );
    }
    current.insert(
        id.clone(),
        ExtensionRecord {
            revision: 2,
            payload: payload.clone(),
        },
    );
    verify(&current).unwrap();
    let restored = serde_json::from_slice(&serde_json::to_vec(&current).unwrap()).unwrap();
    verify(&restored).unwrap();
    assert!(verify(&BTreeMap::new()).is_err());

    let reference = call_skill(
        &job_catalog,
        ThreadSkillKind::View,
        json!({"name":"project-review","filePath":"references/guide.md"}),
    )
    .await;
    assert!(
        native_skill_view_effect(reference, &restored)
            .unwrap()
            .extension_mutations()
            .is_empty()
    );
    verify(&restored).unwrap();
    let reread = call_skill(
        &job_catalog,
        ThreadSkillKind::View,
        json!({"name":"project-review"}),
    )
    .await;
    // 重读同一正文也要推进版本，避免并发压缩把新的读取凭据当成旧记录清掉。
    let refreshed = native_skill_view_effect(reread.clone(), &restored).unwrap();
    assert_eq!(
        refreshed.extension_mutations(),
        &[ExtensionMutation::Put {
            id: id.clone(),
            expected_revision: Some(2),
            payload: payload.clone(),
        }]
    );
    let empty = BTreeMap::new();
    let reread = native_skill_view_effect(reread, &empty).unwrap();
    let [ExtensionMutation::Put { id, payload, .. }] = reread.extension_mutations() else {
        panic!("恢复没有正文凭据的线程时，重新读取正文必须产生扩展");
    };
    verify(&BTreeMap::from([(
        id.clone(),
        ExtensionRecord {
            revision: 1,
            payload: payload.clone(),
        },
    )]))
    .unwrap();

    let other_job = tempfile::tempdir().unwrap();
    let other_root = project_root(other_job.path());
    skill(&other_root.join("project-review"), "project-review", "");
    let foreign_catalog = catalog(
        other_job.path(),
        FILESYSTEM_PROVIDER,
        vec![SkillDirectorySource::new(
            other_root,
            SkillSourceKind::Project,
        )],
        Default::default(),
    )
    .await;
    assert!(
        validate_write_receipts(path, &required, Some(&foreign_catalog), &restored)
            .unwrap_err()
            .to_string()
            .contains("不是本 Job 基线中的项目技能")
    );
}
