use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use any_agent::context::{ContextContent, OpaquePayload};
use any_agent::model::{
    DynModelSession, ModelError, ModelRequest, ModelSession, ModelStepOutput, ModelToolCall,
    PreparedModelCall,
};
use any_agent::thread::{ToolOutcome, TurnInput, current::RuntimeEpoch};
use any_agent::{AgentHost, ModelStepLimit};
use mai_protocol::{SkillScope, SkillsConfigRequest, ThreadItemState};
use mai_sessions::HistoryEffect;
use pl_tool::skill::{
    FrozenSkillCatalog, SKILL_FILE_NAME, SkillResourceBase, SkillSourceKind,
    saved_skill_activation, saved_skill_document,
};
use pretty_assertions::assert_eq;
use tokio_util::sync::CancellationToken;

use super::skill_registrations;
use crate::config::MaiSkillsConfig;
use crate::runtime_skills::review_run_skills_cache_dir;
use crate::skills::SkillCatalogService;
use crate::thread_projection::project_completed_turn;

const ENTRY: &str = "MAI_TEST_BASELINE_ENTRY_";
const REFERENCE: &str = "MAI_TEST_BASELINE_REFERENCE_";
const HEAD: &str = "MAI_TEST_PR_HEAD_";
const CONTAINER_REVIEW_DIR: &str = "/tmp/.mai-team/skills/project/review";
const SCRIPT_ENTRY: &str = r#"
local list = tools.skills_list({query = "review"})
assert(list.success and list.count == 1)
local entry = tools.skill_view({name = list.skills[1].name})
assert(entry.success)
assert(entry.resourceHint:find("/tmp/.mai-team/skills/project/review", 1, true))
return {entry = entry.content}
"#;
const SCRIPT_REFERENCE: &str = r#"
local entry = tools.skill_view({name = "review"})
assert(entry.success)
local supplement = tools.skill_view({name = "review", filePath = "references/locking.md"})
assert(supplement.success)
return {entry = entry.content, supplement = supplement.content}
"#;

type ModelBytes = (usize, usize, usize);

struct ReadSkillModel {
    program: Option<&'static str>,
    recorded_bytes: Arc<Mutex<Vec<ModelBytes>>>,
}

impl ModelSession for ReadSkillModel {
    async fn prepare(
        &mut self,
        request: ModelRequest,
    ) -> std::result::Result<PreparedModelCall, ModelError> {
        assert!(
            !request
                .tools
                .iter()
                .any(|tool| tool.tool_id == "skill_view")
        );
        let model_bytes = request
            .context
            .records
            .iter()
            .flat_map(|record| record.content.iter())
            .filter_map(|part| match part {
                ContextContent::Text { text } => Some(text.as_ref()),
                _ => None,
            })
            .fold((0, 0, 0), |(entry, reference, head), text: &str| {
                (
                    entry + text.matches(ENTRY).count() * ENTRY.len(),
                    reference + text.matches(REFERENCE).count() * REFERENCE.len(),
                    head + text.matches(HEAD).count() * HEAD.len(),
                )
            });
        self.recorded_bytes.lock().unwrap().push(model_bytes);
        let tool_calls = self
            .program
            .take()
            .map(|program| ModelToolCall {
                call_id: "skill-program".into(),
                tool_id: "run_code".into(),
                arguments: OpaquePayload::text(program),
                presentation_contract: None,
                rejection: None,
            })
            .into_iter()
            .collect();
        Ok(PreparedModelCall::new(async move {
            Ok(ModelStepOutput {
                attempt_id: request.attempt_id,
                base_context_revision: request.context.revision,
                tool_calls,
                content: Vec::new(),
                turn_action: Default::default(),
                private_context: None,
                usage: Default::default(),
            })
        }))
    }

    async fn close(&mut self) -> std::result::Result<(), ModelError> {
        Ok(())
    }
}

#[tokio::test]
async fn review_reads_frozen_base_on_demand_and_commits_only_main_document() {
    let temp = tempfile::tempdir().unwrap();
    let cache = review_run_skills_cache_dir(temp.path(), uuid::Uuid::from_u128(1));
    let review_dir = cache.join("agents/review");
    let head_dir = temp.path().join("worktree/.agents/skills/review");
    let system_dir = temp.path().join("system/review");
    for (directory, body) in [
        (&review_dir, ENTRY.repeat(16)),
        (&head_dir, HEAD.repeat(64)),
        (&system_dir, HEAD.repeat(64)),
    ] {
        std::fs::create_dir_all(directory.join("references")).unwrap();
        std::fs::write(
            directory.join(SKILL_FILE_NAME),
            format!("---\nname: review\ndescription: 审查入口\n---\n{body}\n"),
        )
        .unwrap();
        let reference = if directory == &review_dir {
            REFERENCE.repeat(64)
        } else {
            body
        };
        std::fs::write(directory.join("references/locking.md"), reference).unwrap();
    }
    let mut roots = crate::projects::skills::roots(&cache);
    roots.push((temp.path().join("system"), SkillScope::System));
    let catalog = SkillCatalogService::with_roots(roots)
        .discover(
            &SkillsConfigRequest { disabled: vec![] },
            &MaiSkillsConfig::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let winner = catalog.project_skill("review").expect("项目基线胜出");
    assert_eq!(
        winner.resource_base,
        SkillResourceBase::Directory {
            path: review_dir.clone(),
        }
    );

    let familiar = read_in_model(&catalog, &review_dir, SCRIPT_ENTRY, 1).await;
    let unfamiliar = read_in_model(&catalog, &review_dir, SCRIPT_REFERENCE, 2).await;
    assert_eq!(familiar, [(0, 0, 0), (ENTRY.len() * 16, 0, 0)]);
    assert_eq!(
        unfamiliar,
        [(0, 0, 0), (ENTRY.len() * 16, REFERENCE.len() * 64, 0)]
    );
}

async fn read_in_model(
    catalog: &Arc<FrozenSkillCatalog>,
    review_dir: &Path,
    program: &'static str,
    expected_views: usize,
) -> Vec<ModelBytes> {
    let recorded_bytes = Arc::new(Mutex::new(Vec::new()));
    let host = AgentHost::start_current(
        "skill-thread".into(),
        Some(DynModelSession::new(ReadSkillModel {
            program: Some(program),
            recorded_bytes: Arc::clone(&recorded_bytes),
        })),
    )
    .unwrap();
    let mounts = BTreeMap::from([(review_dir.to_owned(), PathBuf::from(CONTAINER_REVIEW_DIR))]);
    let mut registrations = crate::turn::tool_sets::fixture_controls();
    registrations.extend(skill_registrations(catalog, mounts, None).unwrap());
    host.register_tools(registrations).await.unwrap();
    let turn_id = "skill-turn";
    host.run_turn(TurnInput {
        turn_id: turn_id.into(),
        attempt_prefix: "skill".into(),
        content: Vec::new(),
        max_model_steps: ModelStepLimit::Limited(4.try_into().unwrap()),
        cancellation: CancellationToken::new(),
    })
    .await
    .unwrap();

    let state = host.snapshot();
    let saved_documents = state
        .extensions
        .values()
        .filter_map(|record| saved_skill_document(&record.payload).ok().flatten())
        .collect::<Vec<_>>();
    assert_eq!(saved_documents.len(), 1);
    let saved = &saved_documents[0];
    assert_eq!(
        (
            saved.name.as_str(),
            saved.source,
            saved.provider_id.as_str(),
            &saved.resource_base
        ),
        (
            "review",
            SkillSourceKind::Project,
            "mai-filesystem-skills",
            &SkillResourceBase::Directory {
                path: CONTAINER_REVIEW_DIR.into(),
            }
        )
    );

    let effects = host.effects().await.unwrap();
    let views = effects
        .iter()
        .flat_map(|effect| effect.deliveries.iter())
        .filter(|delivery| delivery.tool_id == "skill_view")
        .collect::<Vec<_>>();
    assert_eq!(views.len(), expected_views);
    assert!(
        views
            .iter()
            .all(|delivery| matches!(delivery.outcome, ToolOutcome::Succeeded))
    );
    let activations = views
        .iter()
        .filter_map(|delivery| {
            saved_skill_activation(
                delivery.output.data(),
                turn_id.into(),
                pl_tool::skill::SkillActivationCause::Tool {
                    tool_call_id: delivery.call_id.clone(),
                },
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(activations.len(), 1);

    let runtime_epoch = RuntimeEpoch::new();
    let effect_rows = effects
        .into_iter()
        .map(|effect| HistoryEffect {
            cursor: effect.sequence,
            runtime_epoch,
            effect,
        })
        .collect::<Vec<_>>();
    let history = project_completed_turn("skill-thread", &effect_rows, turn_id)
        .unwrap()
        .expect("已完成回合的历史");
    let history_names = history
        .items
        .iter()
        .filter_map(|item| match item.state() {
            ThreadItemState::Skill(item) => Some(item.activation.name.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(history_names, ["review"]);
    host.close().await.unwrap();
    recorded_bytes.lock().unwrap().clone()
}
