use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use any_agent::binding::{Registration, ToolCallPolicy, prepare_registration};
use any_agent::model::ToolPresentationContract;
use any_agent::tool::opaque::{RuntimeTool, ToolExposure};
use pl_tool::binding::NativeWorkspaceTool;
use pl_tool::skill::{
    FrozenSkillCatalog, SKILL_VIEW_PRESENTATION, SkillDirectoryMapping, SkillSourceKind,
    ThreadSkillKind, ThreadSkillTool,
};

use crate::{Result, RuntimeError};

pub(crate) fn skill_registrations(
    catalog: &Arc<FrozenSkillCatalog>,
    mounts: BTreeMap<PathBuf, PathBuf>,
    project_snapshot: Option<tempfile::TempDir>,
) -> Result<Vec<Registration>> {
    let list = ThreadSkillKind::List;
    let list_definition = list.declaration();
    let list = ThreadSkillTool::from_catalog(Arc::clone(catalog), list, list_definition.clone())?;
    let list_authorization = list.authorization();
    let list = prepare_registration(
        list_definition.name(),
        &list_definition,
        ToolCallPolicy::DirectAndProgrammatic,
    )
    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
    .attach(RuntimeTool::new(NativeWorkspaceTool::new(list)))
    .with_authorization(list_authorization);

    let view = ThreadSkillKind::View;
    let view_definition = view.declaration();
    let view = ThreadSkillTool::from_catalog(Arc::clone(catalog), view, view_definition.clone())?
        .with_directory_mapping(move |skill, path| {
            // 普通项目的复制目录随 Native 工具释放，不能被共享缓存刷新覆盖。
            if skill.source == SkillSourceKind::Project
                && project_snapshot
                    .as_ref()
                    .is_some_and(|snapshot| !path.starts_with(snapshot.path()))
            {
                return Err(pl_protocol::PureError::ConfigError(format!(
                    "项目技能不在本线程的快照目录内：{}",
                    skill.name
                )));
            }
            match skill.source {
                SkillSourceKind::Project | SkillSourceKind::System => mounts
                    .get(path)
                    .map(|path| {
                        Some(SkillDirectoryMapping {
                            execution_domain: "workspace".into(),
                            path: path.clone(),
                        })
                    })
                    .ok_or_else(|| {
                        pl_protocol::PureError::ConfigError(format!(
                            "技能未同步至容器：{}",
                            skill.name
                        ))
                    }),
                SkillSourceKind::External | SkillSourceKind::User => {
                    Ok(Some(SkillDirectoryMapping {
                        execution_domain: "host".into(),
                        path: path.to_owned(),
                    }))
                }
            }
        });
    let view_authorization = view.authorization();
    let view = prepare_registration(
        view_definition.name(),
        &view_definition,
        ToolCallPolicy::DirectOnly,
    )
    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
    .attach(RuntimeTool::new(
        NativeWorkspaceTool::new(view).with_skill_view_effect(),
    ))
    .with_authorization(view_authorization)
    .with_exposure(ToolExposure::Program { parallel: false })
    .with_extension_updates()
    .with_presentation_contract(ToolPresentationContract::new(SKILL_VIEW_PRESENTATION));

    Ok(vec![list, view])
}

#[cfg(test)]
mod tests;
