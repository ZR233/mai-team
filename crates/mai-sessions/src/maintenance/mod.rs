//! 会话格式的显式离线维护入口。正常读写从不调用本模块。
//!
//! 输入必须是静止快照。仅覆盖固定基线已验证的结构化资源、纯文本和 JSON 参数。
//! 计费账本与历史归档在同一个候选内发布；未知旧格式明确失败，不输出半成品。

mod archive;
mod billing;
#[cfg(target_os = "linux")]
mod billing_handoff;
mod json;
mod references;
mod sessions;

use rusqlite::{Connection, OpenFlags};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

use crate::{Result, SessionStoreError, layout::LAYOUT};
#[cfg(target_os = "linux")]
pub use billing_handoff::{BillingHandoff, BillingHandoffDirection, handoff_billing};
use references::Resources;
pub use sessions::SessionReport;

/// 输入静止快照及独立输出位置。不会创建正常会话锁，不会修改或覆盖源文件。
pub struct V3CandidateRequest {
    pub source_agent: PathBuf,
    pub source_resources: PathBuf,
    pub output: PathBuf,
    pub agent_id: Uuid,
}

/// 候选验证清单；只证明列出的格式覆盖，不代表已批准向真实库发布。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct V3CandidateReport {
    pub source_current_hash: String,
    pub source_archive_hash: String,
    pub sessions: Vec<SessionReport>,
    pub events: usize,
    pub billing_records: usize,
    pub source_billing_hash: Option<String>,
    pub resources: usize,
    pub resource_ids: Vec<String>,
    pub agent_id: Uuid,
    /// 旧格式契约的对照 pin；不声称每个源文件均由该提交写出。
    pub source_sdk: &'static str,
    pub target_sdk: &'static str,
}

/// 从明确 v3 静止快照创建独立候选。未知版本/结构、坏资源及旧索引不一致均失败闭锁。
/// 输出目录必须不存在且父目录已存在；失败时 staging 自动撤销，源文件保留。
pub fn prepare_v3_candidate(request: &V3CandidateRequest) -> Result<V3CandidateReport> {
    ensure(
        fs::symlink_metadata(&request.output)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "输出已存在或无法确认；禁止覆盖",
    )?;
    ensure(
        fs::symlink_metadata(&request.source_agent)?
            .file_type()
            .is_dir(),
        "源 Agent 不是普通目录",
    )?;
    ensure(
        fs::symlink_metadata(&request.source_resources)?
            .file_type()
            .is_dir(),
        "源资源根不是普通目录",
    )?;
    let parent = request
        .output
        .parent()
        .ok_or_else(|| invalid("输出父目录缺失"))?;
    let parent = fs::canonicalize(parent)?;
    ensure(
        !parent.starts_with(fs::canonicalize(&request.source_agent)?)
            && !parent.starts_with(fs::canonicalize(&request.source_resources)?),
        "候选/staging 不得位于源目录内",
    )?;
    let layout = request
        .source_agent
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| invalid("源布局不完整"))?;
    ensure(
        layout.file_name().and_then(|name| name.to_str()) == Some(LAYOUT)
            && request
                .source_agent
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                == Some("agents")
            && request
                .source_agent
                .file_name()
                .and_then(|name| name.to_str())
                == Some(request.agent_id.to_string().as_str()),
        "源必须保留 any-agent-v1/agents/<UUID> 所有权布局，不能推测账本位置",
    )?;
    ensure(
        !parent.starts_with(fs::canonicalize(layout)?),
        "候选/staging 不得位于源会话布局内",
    )?;
    let ledger = billing::SourceLedger::inspect(layout)?;
    let sources = sessions::discover(&layout.join("agents"))?;
    ensure(
        sources.contains_key(&request.agent_id),
        "源 Agent 不含可转换的会话",
    )?;
    let stage = tempfile::Builder::new()
        .prefix(".v3-candidate-")
        .tempdir_in(&parent)?;
    let agents = stage.path().join(LAYOUT).join("agents");
    fs::create_dir_all(&agents)?;
    let resources = stage.path().join("thread-resources");
    fs::create_dir(&resources)?;
    let mut rewrite = Resources {
        source: &request.source_resources,
        destination: &resources,
        retained: Default::default(),
    };
    let sessions = sources
        .iter()
        .map(|(&id, source)| {
            sessions::convert(id, source, &agents.join(id.to_string()), &mut rewrite)
                .map_err(|error| invalid(format!("Agent {id} 无法转换：{error}")))
        })
        .collect::<Result<Vec<_>>>()?;
    let selected = sessions
        .iter()
        .find(|session| session.agent_id == request.agent_id)
        .ok_or_else(|| invalid("候选缺少选中的源 Agent"))?;
    let billing_records = ledger.convert(&stage.path().join(LAYOUT))?;
    ledger.ensure_unchanged(layout)?;
    ensure(
        sessions::discover(&layout.join("agents"))? == sources,
        "转换期间源会话集合发生变化",
    )?;
    for report in &sessions {
        report.ensure_unchanged(&sources[&report.agent_id])?;
    }
    for key in &rewrite.retained {
        ensure(
            fs::symlink_metadata(request.source_resources.join(key))?
                .file_type()
                .is_file()
                && fs::read(request.source_resources.join(key))? == fs::read(resources.join(key))?,
            "转换期间源资源发生变化",
        )?;
    }
    let report = V3CandidateReport {
        source_current_hash: selected.source_current_hash.clone(),
        source_archive_hash: selected.source_archive_hash.clone(),
        events: selected.events,
        sessions,
        billing_records,
        source_billing_hash: ledger.hash(),
        resources: rewrite.retained.len(),
        resource_ids: rewrite
            .retained
            .iter()
            .map(|key| format!("mai.thread.resource:{key}"))
            .collect(),
        agent_id: request.agent_id,
        source_sdk: "3c9d1a286395bb82506765c7e69b77b26ed7d538",
        target_sdk: "d63b02d4084e684551e6b7cd07156af1c19a4a4e",
    };
    fs::write(
        stage.path().join("migration-report.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    for entry in fs::read_dir(&resources)? {
        fs::File::open(entry?.path())?.sync_all()?;
    }
    for path in [stage.path().join("migration-report.json")] {
        fs::File::open(path)?.sync_all()?;
    }
    for directory in [
        &agents,
        &stage.path().join(LAYOUT),
        &resources,
        stage.path(),
    ] {
        crate::layout::sync_directory(directory)?;
    }
    // 本入口不安装候选。persist_noclobber 的目录等价物：输出的最后一段只由本次创建。
    fs::create_dir(&request.output)?;
    let result = (|| -> Result<()> {
        for entry in fs::read_dir(stage.path())? {
            let entry = entry?;
            fs::rename(entry.path(), request.output.join(entry.file_name()))?;
        }
        fs::write(
            request.output.join("CANDIDATE-READY"),
            b"validated v3 -> v4; not approved for installation\n",
        )?;
        fs::File::open(request.output.join("CANDIDATE-READY"))?.sync_all()?;
        crate::layout::sync_directory(&request.output)?;
        crate::layout::sync_directory(&parent)?;
        Ok(())
    })();
    if result.is_err() {
        fs::remove_dir_all(&request.output)?;
    }
    result?;
    Ok(report)
}

fn open_source(source: &Path) -> Result<Connection> {
    // immutable URI 不创建/改写源库的 WAL/SHM；调用方已拒绝非空 WAL。
    let path = source
        .to_str()
        .ok_or_else(|| invalid("数据库路径不是 UTF-8"))?;
    let encoded: String = path
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"/._-".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    Ok(Connection::open_with_flags(
        format!("file:{encoded}?immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

pub(super) fn invalid(message: impl Into<String>) -> SessionStoreError {
    SessionStoreError::Invalid(message.into())
}
pub(super) fn ensure(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message))
    }
}

/// 复用 SDK 对旧单维成本的公开保留能力，不将其猜测为 standard/actual。
pub(super) fn normalize_pricing(value: &mut Value, pointer: &str) -> Result<()> {
    let Some(pricing) = value.pointer_mut(pointer) else {
        return Ok(());
    };
    let old = pricing.clone();
    let fields = old
        .as_object()
        .ok_or_else(|| invalid("旧成本摘要不是对象"))?;
    ensure(
        fields.len() == 3
            && fields.get("incomplete").is_some_and(Value::is_boolean)
            && fields.get("estimatedCosts").is_some_and(Value::is_array)
            && fields
                .get("estimatedCacheSavings")
                .is_some_and(Value::is_array),
        "未知旧成本摘要",
    )?;
    let typed: any_agent::thread::UsagePricingSummary =
        serde_json::from_str(&serde_json::to_string(&old)?)?;
    let retained: Value = serde_json::from_str(
        typed
            .legacy_unclassified
            .as_deref()
            .ok_or_else(|| invalid("SDK 未保留原成本摘要"))?,
    )?;
    ensure(retained == old, "SDK 改变原成本摘要")?;
    *pricing = serde_json::to_value(typed)?;
    Ok(())
}

/// 新 SDK 解码后逐层核对原有字段，禁止 serde 忽略字段造成隐性丢失；只允许添加默认字段。
pub(super) fn checked_decode<T: DeserializeOwned + Serialize>(value: &Value) -> Result<T> {
    let typed: T = serde_json::from_value(value.clone())?;
    if let Some(path) = lost_field(value, &serde_json::to_value(&typed)?, "") {
        return Err(invalid(format!(
            "新 SDK 解码会丢失或改变已有字段 {path}，拒绝输出"
        )));
    }
    Ok(typed)
}
fn lost_field(before: &Value, after: &Value, path: &str) -> Option<String> {
    match before {
        Value::Object(a) => {
            let Value::Object(b) = after else {
                return Some(path.to_owned());
            };
            a.iter().find_map(|(key, value)| {
                let path = format!("{path}/{key}");
                match b.get(key) {
                    Some(next) => lost_field(value, next, &path),
                    None => Some(path),
                }
            })
        }
        Value::Array(a) => {
            let Value::Array(b) = after else {
                return Some(path.to_owned());
            };
            if a.len() != b.len() {
                return Some(path.to_owned());
            }
            a.iter()
                .zip(b)
                .enumerate()
                .find_map(|(index, (a, b))| lost_field(a, b, &format!("{path}/{index}")))
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            (before != after).then(|| path.to_owned())
        }
    }
}

#[cfg(test)]
mod tests;
