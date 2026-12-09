use std::{path::PathBuf, sync::Arc};

use any_agent::binding::{
    CallContext, Registration, ToolError, ToolOutput, prepare_native_tool, prepare_tool,
    program_schema,
};
use any_agent::context::{ContextContent, OpaquePayload};
use any_agent::tool::opaque::RuntimeTool;
use any_agent::{TypedTool, binding::ToolCallPolicy, binding::prepare_registration};
use mai_protocol::SkillScope;
use pl_skill_core::{
    DEFAULT_ALLOWED_SUPPORT_DIRS, SKILL_FILE_NAME, resolve_canonical_support_file_path,
};
use pl_tool_skill::{
    support::{Document, Listing, SkillReader, SkillResourceLocation, ViewedSkill},
    tools::{skill_view, skills_list::SkillsList},
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::manager::{CatalogSkill, FrozenSkillCatalog};
use crate::{Result, RuntimeError};

const SKILL_VIEW_FORMAT: &str = "pl.tool.skill-view";
const SKILL_PRESENTATION: &str = "mai.skill@1";

pub(crate) fn skill_registrations(catalog: &Arc<FrozenSkillCatalog>) -> Result<Vec<Registration>> {
    let listing = SkillsList::new(
        catalog
            .skills
            .values()
            .map(|skill| Listing {
                name: skill.metadata.name.clone(),
                description: skill.metadata.description.clone(),
                category: skill.category.clone(),
                model_invocable: skill.model_invocable,
            })
            .collect(),
    );
    let list = prepare_tool::<SkillsList>()
        .and_then(|tool| tool.with_output_schema())
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    let view = prepare_native_tool::<ViewSkill>()
        .and_then(|tool| tool.with_output_schema(program_schema::<SkillView>()))
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    let list_registration = prepare_registration(
        SkillsList::NAME,
        list.definition(),
        ToolCallPolicy::DirectAndProgrammatic,
    )
    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    let view_registration = prepare_registration(
        ViewSkill::NAME,
        view.definition(),
        ToolCallPolicy::DirectOnly,
    )
    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    Ok(vec![
        list_registration
            .attach(RuntimeTool::new(list.attach(listing)))
            .with_presentation_contract(any_agent::model::ToolPresentationContract::new(
                SKILL_PRESENTATION,
            )),
        view_registration
            .attach(RuntimeTool::new(view.attach(ViewSkill(
                skill_view::SkillView::new(CatalogReader(catalog.clone())),
            ))))
            .with_exposure(any_agent::tool::opaque::ToolExposure::Program { parallel: false })
            .with_presentation_contract(any_agent::model::ToolPresentationContract::new(
                SKILL_PRESENTATION,
            )),
    ])
}

type SkillView = ViewedSkill<SkillSummary, Directory>;

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SkillSummary {
    name: String,
    description: String,
    source: String,
    provider_id: String,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
struct Directory {
    kind: String,
    path: PathBuf,
    #[serde(skip)]
    domain: &'static str,
}

struct CatalogReader(Arc<FrozenSkillCatalog>);

impl CatalogReader {
    fn skill(&self, name: &str, cancellation: &CancellationToken) -> Result<&CatalogSkill> {
        if cancellation.is_cancelled() {
            return Err(RuntimeError::InvalidInput(
                "skill operation cancelled".into(),
            ));
        }
        self.0
            .skills
            .get(&name.trim().to_ascii_lowercase())
            .filter(|skill| skill.model_invocable)
            .ok_or_else(|| {
                RuntimeError::InvalidInput(format!("unknown or unavailable skill `{name}`"))
            })
    }
}

impl SkillReader for CatalogReader {
    type Error = RuntimeError;
    type Summary = SkillSummary;
    type ResourceBase = Directory;

    async fn load(
        &self,
        name: &str,
        cancellation: CancellationToken,
    ) -> Result<Document<SkillSummary, Directory>> {
        let skill = self.skill(name, &cancellation)?;
        let (source, domain, path) = match skill.metadata.scope {
            SkillScope::Project => (
                "project",
                "workspace",
                crate::instructions::container_skill_dir(&skill.metadata),
            ),
            SkillScope::System => (
                "system",
                "workspace",
                crate::instructions::container_skill_dir(&skill.metadata),
            ),
            SkillScope::Repo => (
                "external",
                "host",
                skill
                    .metadata
                    .path
                    .parent()
                    .expect("skill directory")
                    .to_owned(),
            ),
            SkillScope::User => (
                "user",
                "host",
                skill
                    .metadata
                    .path
                    .parent()
                    .expect("skill directory")
                    .to_owned(),
            ),
        };
        Ok(Document {
            name: skill.metadata.name.clone(),
            summary: SkillSummary {
                name: skill.metadata.name.clone(),
                description: skill.metadata.description.clone(),
                source: source.into(),
                provider_id: "mai-filesystem-skills".into(),
            },
            resource_base: Directory {
                kind: "directory".into(),
                path,
                domain,
            },
            content: skill.content.clone(),
        })
    }

    fn resource_location<'a>(
        &'a self,
        document: &'a Document<SkillSummary, Directory>,
    ) -> SkillResourceLocation<'a> {
        match document.resource_base.path.to_str() {
            Some(path) if document.resource_base.path.is_absolute() => {
                SkillResourceLocation::Directory {
                    domain: document.resource_base.domain,
                    path,
                }
            }
            Some(_) | None => SkillResourceLocation::Provider,
        }
    }

    async fn read_resource(
        &self,
        name: &str,
        path: &str,
        cancellation: CancellationToken,
    ) -> Result<String> {
        let skill = self.skill(name, &cancellation)?;
        let directory = skill.metadata.path.parent().expect("skill directory");
        let path =
            resolve_canonical_support_file_path(directory, path, DEFAULT_ALLOWED_SUPPORT_DIRS)
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
        if !path.starts_with(&skill.directory) {
            return Err(RuntimeError::InvalidInput(format!(
                "skill resource escaped its frozen directory: {}",
                path.display()
            )));
        }
        tokio::select! {
            content = tokio::fs::read_to_string(path) => Ok(content?),
            _ = cancellation.cancelled() => Err(RuntimeError::InvalidInput("skill operation cancelled".into())),
        }
    }

    async fn record_view(&self, name: &str, cancellation: CancellationToken) -> Result<()> {
        self.skill(name, &cancellation).map(|_| ())
    }
}

struct ViewSkill(skill_view::SkillView<CatalogReader>);

impl TypedTool for ViewSkill {
    const NAME: &'static str = skill_view::SkillView::<CatalogReader>::NAME;
    const DESCRIPTION: &'static str = skill_view::SkillView::<CatalogReader>::DESCRIPTION;
    type Args = skill_view::Args;
    type Context = CallContext;
    type Output = ToolOutput;
    type Error = ToolError;

    async fn execute(
        &self,
        args: Self::Args,
        call: CallContext,
    ) -> std::result::Result<ToolOutput, ToolError> {
        let result = self
            .0
            .execute(args, call.cancellation)
            .await
            .map_err(ToolError::new)?;
        let data = serde_json::to_value(&result.viewed).map_err(ToolError::new)?;
        Ok(ToolOutput::from_data(
            data,
            vec![ContextContent::Text {
                text: result.preview.into(),
            }],
        ))
    }
}

/// 主文档成功进入上下文后留下的来源和位置，供 Thread 历史投影使用。
#[derive(Debug)]
pub(crate) struct SavedSkillActivation {
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) provider_id: String,
    pub(crate) directory: PathBuf,
}

pub(crate) fn saved_skill_activation(
    data: Option<&serde_json::Value>,
) -> Option<SavedSkillActivation> {
    let view: SkillView = serde_json::from_value(data?.clone()).ok()?;
    (view.success && view.file_path == SKILL_FILE_NAME).then_some(SavedSkillActivation {
        name: view.skill.name,
        source: view.skill.source,
        provider_id: view.skill.provider_id,
        directory: view.resource_base.path,
    })
}

pub(crate) fn saved_skill_name(payload: &OpaquePayload) -> Result<String> {
    if payload.format() != SKILL_VIEW_FORMAT || payload.version() != 1 {
        return Err(RuntimeError::InvalidInput(
            "unsupported saved Skill extension".into(),
        ));
    }
    let view: SkillView = serde_json::from_str(payload.content())
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    if !view.success {
        return Err(RuntimeError::InvalidInput(
            "saved Skill extension has no successful view".into(),
        ));
    }
    Ok(view.skill.name)
}

pub(crate) fn viewed_skill_name(data: &serde_json::Value) -> Option<&str> {
    if data.get("success")?.as_bool()? {
        data.pointer("/skill/name")?.as_str()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use mai_protocol::SkillsConfigRequest;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{config::MaiSkillsConfig, skills::SkillCatalogService};
    use any_agent::{
        AgentHost, ModelStepLimit,
        model::{
            DynModelSession, ModelError, ModelRequest, ModelSession, ModelStepOutput,
            ModelToolCall, PreparedModelCall,
        },
        thread::{ToolOutcome, TurnInput},
    };

    struct SkillBatch(Vec<ModelToolCall>);

    impl ModelSession for SkillBatch {
        async fn prepare(
            &mut self,
            request: ModelRequest,
        ) -> std::result::Result<PreparedModelCall, ModelError> {
            let mut tool_ids = request
                .tools
                .iter()
                .map(|tool| tool.tool_id.as_str())
                .collect::<Vec<_>>();
            tool_ids.sort_unstable();
            assert_eq!(
                tool_ids,
                ["discover_tools", "end_turn", "run_code", "task", "wait"]
            );
            let tool_calls = std::mem::take(&mut self.0);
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
    async fn frozen_review_skill_views_record_usage_and_main_activation() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("review");
        std::fs::create_dir_all(directory.join("references")).unwrap();
        let main = directory.join(SKILL_FILE_NAME);
        std::fs::write(
            &main,
            "---\nname: review\ndescription: Review instructions\n---\nFrozen policy\n",
        )
        .unwrap();
        std::fs::write(directory.join("references/guide.md"), "Support material").unwrap();
        let catalog =
            SkillCatalogService::with_roots(vec![(root.path().to_owned(), SkillScope::Project)])
                .discover(
                    &SkillsConfigRequest {
                        disabled: Vec::new(),
                    },
                    &MaiSkillsConfig::default(),
                    CancellationToken::new(),
                )
                .await
                .unwrap();
        assert_eq!(
            skill_registrations(&catalog)
                .unwrap()
                .iter()
                .map(|tool| (
                    tool.tool_id(),
                    tool.declaration()
                        .presentation_contract
                        .as_ref()
                        .map(|contract| contract.as_str()),
                ))
                .collect::<Vec<_>>(),
            [
                ("skills_list", Some("mai.skill@1")),
                ("skill_view", Some("mai.skill@1"))
            ]
        );
        std::fs::write(main, "Replacement contents").unwrap();
        let tool = ViewSkill(skill_view::SkillView::new(CatalogReader(catalog.clone())));
        let call = CallContext {
            grant: Default::default(),
            context: Default::default(),
            history_fence: 0,
            model_projection: None,
            tasks: None,
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            call_id: "call".into(),
            cancellation: CancellationToken::new(),
            extensions: Default::default(),
            catalog: Arc::from([]),
            extension_sequence: 0,
        };
        let result = tool
            .execute(
                skill_view::Args {
                    name: "review".into(),
                    file_path: None,
                },
                call.clone(),
            )
            .await
            .unwrap();
        let activation = saved_skill_activation(result.data()).unwrap();
        assert_eq!(
            (
                activation.name.as_str(),
                activation.source.as_str(),
                activation.directory
            ),
            (
                "review",
                "project",
                crate::instructions::container_skill_dir(&mai_protocol::SkillMetadata {
                    name: "review".into(),
                    description: String::new(),
                    short_description: None,
                    path: directory.join(SKILL_FILE_NAME),
                    source_path: None,
                    scope: SkillScope::Project,
                    enabled: true,
                    interface: None,
                    dependencies: None,
                    policy: None,
                })
            )
        );
        assert!(
            result.data().unwrap()["content"]
                .as_str()
                .unwrap()
                .contains("Frozen policy")
        );
        let support = tool
            .execute(
                skill_view::Args {
                    name: "review".into(),
                    file_path: Some("references/guide.md".into()),
                },
                call,
            )
            .await
            .unwrap();
        assert!(saved_skill_activation(support.data()).is_none());
        assert_eq!(support.data().and_then(viewed_skill_name), Some("review"));
        assert!(support.extension_mutations().is_empty());

        // 用真实 SDK 调度验证两次读取与另一种工具在同一模型批次中均能交付。
        let calls = vec![ModelToolCall {
            call_id: "skill-program".into(),
            tool_id: "run_code".into(),
            arguments: OpaquePayload::text(
                r#"
tools.skill_view({name="review"})
tools.skills_list({})
tools.skill_view({name="review"})
"#,
            ),
            presentation_contract: None,
            rejection: None,
        }];
        let host = AgentHost::start_current(
            "skill-batch".into(),
            Some(DynModelSession::new(SkillBatch(calls))),
        )
        .unwrap();
        let mut tools = crate::turn::tool_sets::fixture_controls();
        tools.extend(skill_registrations(&catalog).unwrap());
        host.register_tools(tools).await.unwrap();
        host.run_turn(TurnInput {
            turn_id: "skill-turn".into(),
            attempt_prefix: "skill".into(),
            content: Vec::new(),
            max_model_steps: ModelStepLimit::Limited(4.try_into().unwrap()),
            cancellation: CancellationToken::new(),
        })
        .await
        .unwrap();
        let effects = host.effects().await.unwrap();
        let mut delivered = effects
            .iter()
            .flat_map(|effect| effect.deliveries.iter())
            .filter(|delivery| delivery.tool_id != "run_code")
            .map(|delivery| {
                assert!(matches!(delivery.outcome, ToolOutcome::Succeeded));
                delivery.tool_id.as_str()
            })
            .collect::<Vec<_>>();
        delivered.sort_unstable();
        assert_eq!(delivered, ["skill_view", "skill_view", "skills_list"]);
        host.close().await.unwrap();
    }
}
