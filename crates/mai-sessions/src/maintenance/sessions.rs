//! 同一静止快照内的全部 Agent 与共享账本一起进入一个候选。

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use any_agent::{AgentState, context::content_hash};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::{Resources, archive, ensure, invalid, json};
use crate::Result;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionReport {
    pub agent_id: Uuid,
    pub source_current_hash: String,
    pub source_archive_hash: String,
    pub events: usize,
}

impl SessionReport {
    pub(super) fn ensure_unchanged(&self, source: &Path) -> Result<()> {
        let (current, archive) = source_files(source)?;
        ensure(
            content_hash(&fs::read(current)?) == self.source_current_hash
                && content_hash(&fs::read(archive)?) == self.source_archive_hash,
            "转换期间源会话发生变化",
        )
    }
}

pub(super) fn discover(agents: &Path) -> Result<BTreeMap<Uuid, PathBuf>> {
    ensure(
        fs::symlink_metadata(agents)?.file_type().is_dir(),
        "源 agents 不是普通目录",
    )?;
    let mut sources = BTreeMap::new();
    for entry in fs::read_dir(agents)? {
        let entry = entry?;
        let name = entry.file_name();
        let id = name
            .to_str()
            .and_then(|name| Uuid::parse_str(name).ok())
            .filter(|id| name.to_str() == Some(id.to_string().as_str()))
            .ok_or_else(|| invalid("源 agents 包含非 UUID 目录"))?;
        ensure(entry.file_type()?.is_dir(), "源 Agent 不是普通目录")?;
        // 创建 Agent 目录后尚未写下任何状态不构成一份旧会话。
        if fs::read_dir(entry.path())?.next().transpose()?.is_some() {
            sources.insert(id, entry.path());
        }
    }
    Ok(sources)
}

fn source_files(source: &Path) -> Result<(PathBuf, PathBuf)> {
    let current_path = source.join("current-v3.json");
    let archive_path = source.join("archive-v1.sqlite3");
    for entry in fs::read_dir(&source)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| invalid("非 UTF-8 数据文件名"))?;
        ensure(
            matches!(
                name,
                "current-v3.json"
                    | "archive-v1.sqlite3"
                    | "archive-v1.sqlite3-wal"
                    | "archive-v1.sqlite3-shm"
            ),
            "源目录含未知数据文件",
        )?;
        ensure(entry.file_type()?.is_file(), "源数据不是普通文件")?;
        if name.ends_with("-wal") {
            ensure(
                entry.metadata()?.len() == 0,
                "源存在未 checkpoint 的 WAL；先提供静止快照",
            )?;
        }
    }
    Ok((current_path, archive_path))
}

pub(super) fn convert(
    id: Uuid,
    source: &Path,
    agent: &Path,
    rewrite: &mut Resources<'_>,
) -> Result<SessionReport> {
    let (current_path, archive_path) = source_files(source)?;
    fs::create_dir(agent)?;
    let original_current = fs::read(&current_path)?;
    let original_archive = fs::read(&archive_path)?;
    let mut current = json::parse(&original_current)?;
    ensure(
        current.get("schemaVersion").and_then(Value::as_u64) == Some(3),
        "只支持明确的 Current v3",
    )?;
    ensure(
        current.get("threadId").and_then(Value::as_str) == Some(id.to_string().as_str()),
        "Current 身份不匹配",
    )?;
    ensure(
        current
            .pointer("/state/execution")
            .is_some_and(Value::is_null)
            && (current.get("modelCall").is_some_and(Value::is_null)
                || current
                    .pointer("/modelCall/phase/kind")
                    .and_then(Value::as_str)
                    == Some("applied")),
        "活跃模型执行尚未覆盖",
    )?;
    ensure(
        current
            .pointer("/state/planWait")
            .is_none_or(Value::is_null)
            && current
                .pointer("/state/planTail")
                .is_none_or(Value::is_null),
        "旧工具等待/交接尚未覆盖",
    )?;
    rewrite.rewrite(&mut current)?;
    super::normalize_pricing(&mut current, "/state/usageSummary/pricing")?;
    current["schemaVersion"] = 4.into();
    let state: AgentState = super::checked_decode(&current)?;
    state.clone().into_current().validate(&id.to_string())?;
    ensure(
        state
            .clone()
            .into_current()
            .state
            .tasks
            .values()
            .all(|task| task.status.is_terminal()),
        "Current 中活跃任务尚未覆盖",
    )?;
    fs::write(agent.join("current-v4.json"), serde_json::to_vec(&current)?)?;
    let events = archive::convert(
        &archive_path,
        &agent.join("archive-v2.sqlite3"),
        id,
        rewrite,
    )?;
    for file in ["current-v4.json", "archive-v2.sqlite3"] {
        fs::File::open(agent.join(file))?.sync_all()?;
    }
    crate::layout::sync_directory(agent)?;
    Ok(SessionReport {
        agent_id: id,
        source_current_hash: content_hash(&original_current),
        source_archive_hash: content_hash(&original_archive),
        events,
    })
}
