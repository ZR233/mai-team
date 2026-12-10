//! L3 结构化详情构建与 32 KiB UTF-8 安全窗口分页。

use any_agent::thread::{ToolDelivery, ToolOutcome};
use mai_protocol::{ThreadItem, ThreadItemState, ThreadToolState};
use serde_json::Value;

use super::{
    invalid,
    wire::{DetailField, DetailSection, DetailSectionKind, DiffStats, TimelineDetail},
};
use crate::{
    Result,
    thread_projection::{delivery_text, timeline::Fragment, tool_presentation::describe_tool},
};

const SECTION_WINDOW_BYTES: usize = 32 * 1024;

pub(super) struct RawSection {
    pub id: String,
    pub kind: DetailSectionKind,
    pub label: String,
    pub language: Option<String>,
    pub content: Option<String>,
    pub fields: Vec<DetailField>,
    pub stats: Option<DiffStats>,
}

pub(super) fn build_text_detail(
    title: Option<String>,
    text: &str,
    section: Option<&str>,
    offset: usize,
) -> Result<TimelineDetail> {
    let raw = vec![RawSection {
        id: "text".into(),
        kind: DetailSectionKind::Markdown,
        label: "完整内容".into(),
        language: None,
        content: Some(text.to_owned()),
        fields: Vec::new(),
        stats: None,
    }];
    slice_sections(title, raw, section, offset)
}

pub(super) fn build_deferred_detail(
    parts: &[Fragment<'_>],
    section: Option<&str>,
    offset: usize,
) -> Result<TimelineDetail> {
    let mut raw = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        match part {
            Fragment::Text { text, .. } => {
                raw.push(RawSection {
                    id: format!("part_{}", index + 1),
                    kind: DetailSectionKind::Markdown,
                    label: format!("正文片段 #{}", index + 1),
                    language: None,
                    content: Some(text.full()),
                    fields: Vec::new(),
                    stats: None,
                });
            }
            Fragment::Tool {
                name,
                arguments,
                delivery,
                ..
            } => {
                let meta = describe_tool(name, arguments.unwrap_or(""));
                let mut inner = tool_sections(name, *arguments, *delivery);
                for sec in &mut inner {
                    sec.id = format!("p{}_{}", index + 1, sec.id);
                    sec.label = format!("{} · {}", meta.title, sec.label);
                }
                raw.extend(inner);
            }
            Fragment::ContextChanged => {}
        }
    }
    slice_sections(Some("延后加载的记录详情".into()), raw, section, offset)
}

pub(super) fn build_tool_detail(
    tool_id: &str,
    arguments: Option<&str>,
    delivery: Option<&ToolDelivery>,
    section: Option<&str>,
    offset: usize,
) -> Result<TimelineDetail> {
    let meta = describe_tool(tool_id, arguments.unwrap_or(""));
    let sections = tool_sections(tool_id, arguments, delivery);
    slice_sections(Some(meta.title), sections, section, offset)
}

pub(super) fn build_archive_detail(
    item: &ThreadItem,
    section: Option<&str>,
    offset: usize,
) -> Result<TimelineDetail> {
    match &item.state {
        ThreadItemState::Text(text) => build_text_detail(None, &text.text, section, offset),
        ThreadItemState::Tool(tool) => {
            let invocation = tool.invocation();
            let tool_id = invocation.name.as_str();
            let args = (!invocation.arguments().is_empty()).then_some(invocation.arguments());
            let meta = describe_tool(tool_id, args.unwrap_or(""));
            let output_text = tool
                .terminal_output()
                .map(|output| output.result().to_owned());
            let error_text = match tool.state() {
                ThreadToolState::Failed(failed) => Some(failed.failure.message.clone()),
                ThreadToolState::Denied(denied) => Some(denied.reason.clone()),
                ThreadToolState::Cancelled(cancelled) => Some(cancelled.reason.clone()),
                ThreadToolState::Interrupted(interrupted) => Some(interrupted.reason.clone()),
                ThreadToolState::Queued(_)
                | ThreadToolState::Cancelling(_)
                | ThreadToolState::Started(_)
                | ThreadToolState::Streaming(_)
                | ThreadToolState::AwaitingApproval(_)
                | ThreadToolState::Approved(_)
                | ThreadToolState::Running(_)
                | ThreadToolState::Succeeded(_) => None,
            };
            let exit_code = tool.terminal_output().and_then(|output| output.exit_code);
            let output_json = output_text
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok());
            let sections = build_sections_from_parts(
                tool_id,
                args,
                output_json.as_ref(),
                output_text.as_deref(),
                error_text.as_deref(),
                exit_code,
            );
            slice_sections(Some(meta.title), sections, section, offset)
        }
        ThreadItemState::Raw(_)
        | ThreadItemState::Thinking(_)
        | ThreadItemState::Agent(_)
        | ThreadItemState::Turn(_)
        | ThreadItemState::Inference(_)
        | ThreadItemState::Skill(_)
        | ThreadItemState::File(_)
        | ThreadItemState::ContextCompaction(_) => Ok(TimelineDetail {
            title: None,
            sections: Vec::new(),
        }),
    }
}

fn tool_sections(
    tool_id: &str,
    arguments: Option<&str>,
    delivery: Option<&ToolDelivery>,
) -> Vec<RawSection> {
    let output_json = delivery.and_then(|d| d.output.data());
    let output_text = delivery.map(delivery_text).filter(|s| !s.is_empty());
    let error_text = delivery.and_then(|d| match &d.outcome {
        ToolOutcome::Succeeded => None,
        ToolOutcome::Failed(err) => Some(err.to_string()),
        ToolOutcome::TimedOut => Some("工具调用超时".into()),
        ToolOutcome::Cancelled => Some("工具调用已取消".into()),
        ToolOutcome::Interrupted => Some("工具调用被中断".into()),
    });
    let exit_code = output_json
        .and_then(|v| v.get("exitCode").or_else(|| v.get("code")))
        .and_then(Value::as_i64)
        .and_then(|code| i32::try_from(code).ok());
    build_sections_from_parts(
        tool_id,
        arguments,
        output_json,
        output_text.as_deref(),
        error_text.as_deref(),
        exit_code,
    )
}

fn build_sections_from_parts(
    tool_id: &str,
    arguments: Option<&str>,
    output_json: Option<&Value>,
    output_text: Option<&str>,
    error_text: Option<&str>,
    exit_code: Option<i32>,
) -> Vec<RawSection> {
    let args_json = arguments.and_then(|s| serde_json::from_str::<Value>(s).ok());
    let mut sections = Vec::new();

    // 失败原因置顶，第一时间暴露根因。
    if let Some(error) = error_text.filter(|s| !s.trim().is_empty()) {
        sections.push(RawSection {
            id: "error".into(),
            kind: DetailSectionKind::Error,
            label: "失败原因".into(),
            language: None,
            content: Some(error.to_owned()),
            fields: Vec::new(),
            stats: None,
        });
    }

    match tool_id {
        "exec" | "exec_command" => {
            if let Some(cmd) = extract_command(args_json.as_ref(), arguments) {
                sections.push(code_section("command", "执行命令", Some("bash"), cmd));
            }
            push_execution_fields(&mut sections, args_json.as_ref(), output_json, exit_code);
            let stdout = json_string(output_json, "stdout");
            let stderr = json_string(output_json, "stderr");
            let diag = json_string(output_json, "diagnostic")
                .or_else(|| json_string(output_json, "message"));
            if let Some(stdout) = stdout.filter(|s| !s.is_empty()) {
                sections.push(RawSection {
                    id: "stdout".into(),
                    kind: DetailSectionKind::Terminal,
                    label: "标准输出".into(),
                    language: None,
                    content: Some(stdout),
                    fields: Vec::new(),
                    stats: None,
                });
            }
            if let Some(stderr) = stderr.filter(|s| !s.is_empty()) {
                sections.push(RawSection {
                    id: "stderr".into(),
                    kind: DetailSectionKind::Error,
                    label: "标准错误".into(),
                    language: None,
                    content: Some(stderr),
                    fields: Vec::new(),
                    stats: None,
                });
            }
            if let Some(diag) = diag.filter(|s| !s.trim().is_empty())
                && error_text.is_none_or(|e| e.trim() != diag.trim())
            {
                sections.push(text_section("diagnostic", "诊断信息", diag));
            }
            if sections
                .iter()
                .all(|s| !matches!(s.id.as_str(), "stdout" | "stderr" | "diagnostic"))
                && let Some(raw) = output_text.filter(|s| !s.trim().is_empty())
            {
                sections.push(RawSection {
                    id: "output".into(),
                    kind: DetailSectionKind::Terminal,
                    label: "命令输出".into(),
                    language: None,
                    content: Some(raw.to_owned()),
                    fields: Vec::new(),
                    stats: None,
                });
            }
        }
        "run_code" => {
            if let Some(code) = extract_str_field(args_json.as_ref(), &["code", "script", "program"])
                .or_else(|| arguments.map(str::to_owned))
            {
                sections.push(code_section("code", "Lua 源码", Some("lua"), code));
            }
            if let Some(ret) = output_json.and_then(|v| v.get("returnValue")).or(output_json) {
                let rendered = render_value(ret);
                if !rendered.is_empty() {
                    let is_json = ret.is_object() || ret.is_array();
                    sections.push(code_section(
                        "return_value",
                        "返回值",
                        is_json.then_some("json"),
                        rendered,
                    ));
                }
            } else if let Some(raw) = output_text.filter(|s| !s.trim().is_empty()) {
                let cleaned = clean_program_result(raw);
                let is_json = serde_json::from_str::<Value>(&cleaned)
                    .is_ok_and(|v| v.is_object() || v.is_array());
                if is_json {
                    let pretty = serde_json::from_str::<Value>(&cleaned)
                        .ok()
                        .and_then(|v| serde_json::to_string_pretty(&v).ok())
                        .unwrap_or(cleaned);
                    sections.push(code_section("result", "执行结果", Some("json"), pretty));
                } else {
                    sections.push(text_section("result", "执行结果", cleaned));
                }
            }
        }
        "apply_patch" => {
            push_execution_fields(&mut sections, args_json.as_ref(), output_json, None);
            if let Some(raw_patch) =
                extract_str_field(args_json.as_ref(), &["patch", "input", "diff"])
                    .or_else(|| arguments.map(str::to_owned))
            {
                let (domain, cleaned) = strip_patch_domain(&raw_patch);
                if let Some(domain) = domain
                    && sections.iter().all(|s| s.id != "execution")
                {
                    sections.push(RawSection {
                        id: "target".into(),
                        kind: DetailSectionKind::Fields,
                        label: "执行环境".into(),
                        language: None,
                        content: None,
                        fields: vec![DetailField {
                            label: "执行域".into(),
                            value: domain,
                        }],
                        stats: None,
                    });
                }
                let stats = compute_diff_stats(&cleaned);
                sections.push(RawSection {
                    id: "diff".into(),
                    kind: DetailSectionKind::Diff,
                    label: "文件补丁".into(),
                    language: Some("diff".into()),
                    content: Some(cleaned),
                    fields: Vec::new(),
                    stats: Some(stats),
                });
            }
            if let Some(files) = output_json
                .and_then(|v| v.get("changedFiles"))
                .and_then(Value::as_array)
            {
                let list: Vec<String> = files
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                if !list.is_empty() {
                    sections.push(text_section("changed_files", "已变更文件", list.join("\n")));
                }
            } else if let Some(raw) = output_text.filter(|s| !s.trim().is_empty()) {
                sections.push(text_section("result", "补丁结果", raw.to_owned()));
            }
        }
        _ => {
            push_structured_payload(&mut sections, "arguments", "调用参数", args_json.as_ref(), arguments);
            push_structured_payload(&mut sections, "result", "返回结果", output_json, output_text);
        }
    }

    sections
}

fn push_execution_fields(
    sections: &mut Vec<RawSection>,
    args: Option<&Value>,
    output: Option<&Value>,
    exit_code: Option<i32>,
) {
    let target = output.and_then(|v| v.get("execution")).or(output);
    let mut fields = Vec::new();
    if let Some(domain) = extract_str_field(target, &["domain"]) {
        fields.push(DetailField {
            label: "执行域".into(),
            value: domain,
        });
    }
    if let Some(cwd) = extract_str_field(target, &["cwd", "workingDirectory"])
        .or_else(|| extract_str_field(args, &["cwd", "workingDirectory"]))
    {
        fields.push(DetailField {
            label: "工作目录".into(),
            value: cwd,
        });
    }
    if let Some(code) = exit_code {
        fields.push(DetailField {
            label: "退出码".into(),
            value: code.to_string(),
        });
    }
    if !fields.is_empty() {
        sections.push(RawSection {
            id: "execution".into(),
            kind: DetailSectionKind::Fields,
            label: "执行上下文".into(),
            language: None,
            content: None,
            fields,
            stats: None,
        });
    }
}

fn push_structured_payload(
    sections: &mut Vec<RawSection>,
    id: &str,
    label: &str,
    parsed: Option<&Value>,
    raw: Option<&str>,
) {
    if let Some(Value::Object(map)) = parsed {
        let mut fields = Vec::new();
        let mut rest = serde_json::Map::new();
        for (key, value) in map {
            match value {
                Value::String(text) if text.len() <= 140 && !text.contains('\n') => {
                    fields.push(DetailField {
                        label: key.clone(),
                        value: text.clone(),
                    });
                }
                Value::Number(_) | Value::Bool(_) => {
                    fields.push(DetailField {
                        label: key.clone(),
                        value: value.to_string(),
                    });
                }
                _ => {
                    rest.insert(key.clone(), value.clone());
                }
            }
        }
        if !fields.is_empty() {
            sections.push(RawSection {
                id: format!("{id}_fields"),
                kind: DetailSectionKind::Fields,
                label: label.into(),
                language: None,
                content: None,
                fields,
                stats: None,
            });
        }
        if !rest.is_empty() {
            let pretty = serde_json::to_string_pretty(&Value::Object(rest)).unwrap_or_default();
            sections.push(code_section(
                id,
                if sections.iter().any(|s| s.id == format!("{id}_fields")) {
                    format!("{label}详情")
                } else {
                    label.into()
                },
                Some("json"),
                pretty,
            ));
        }
        return;
    }
    if let Some(value) = parsed {
        let rendered = render_value(value);
        if !rendered.trim().is_empty() {
            let lang = (value.is_array() || value.is_object()).then_some("json");
            sections.push(code_section(id, label, lang, rendered));
            return;
        }
    }
    if let Some(text) = raw.filter(|s| !s.trim().is_empty()) {
        sections.push(text_section(id, label, text.to_owned()));
    }
}

fn slice_sections(
    title: Option<String>,
    raw: Vec<RawSection>,
    section_filter: Option<&str>,
    offset: usize,
) -> Result<TimelineDetail> {
    if let Some(target) = section_filter {
        let found = raw
            .into_iter()
            .find(|sec| sec.id == target)
            .ok_or_else(|| invalid("指定的详情分区不存在"))?;
        return Ok(TimelineDetail {
            title,
            sections: vec![slice_one(found, offset)?],
        });
    }
    if offset != 0 {
        return Err(invalid("分页读取详情必须指定 section"));
    }
    let mut sections = Vec::with_capacity(raw.len());
    for item in raw {
        sections.push(slice_one(item, 0)?);
    }
    Ok(TimelineDetail { title, sections })
}

fn slice_one(raw: RawSection, offset: usize) -> Result<DetailSection> {
    let Some(content) = raw.content else {
        if offset != 0 {
            return Err(invalid("该详情分区不支持偏移分页"));
        }
        return Ok(DetailSection {
            id: raw.id,
            kind: raw.kind,
            label: raw.label,
            language: raw.language,
            content: None,
            fields: raw.fields,
            stats: raw.stats,
            truncated: false,
            next_offset: None,
            total_bytes: None,
        });
    };
    let total_bytes = content.len();
    if offset > total_bytes || !content.is_char_boundary(offset) {
        return Err(invalid("无效的详情字节偏移"));
    }
    let end = content.floor_char_boundary(offset.saturating_add(SECTION_WINDOW_BYTES).min(total_bytes));
    let truncated = end < total_bytes;
    Ok(DetailSection {
        id: raw.id,
        kind: raw.kind,
        label: raw.label,
        language: raw.language,
        content: Some(content[offset..end].to_owned()),
        fields: raw.fields,
        stats: raw.stats,
        truncated,
        next_offset: truncated.then_some(end),
        total_bytes: Some(total_bytes),
    })
}

fn code_section(
    id: impl Into<String>,
    label: impl Into<String>,
    language: Option<&str>,
    content: String,
) -> RawSection {
    RawSection {
        id: id.into(),
        kind: DetailSectionKind::Code,
        label: label.into(),
        language: language.map(str::to_owned),
        content: Some(content),
        fields: Vec::new(),
        stats: None,
    }
}

fn text_section(
    id: impl Into<String>,
    label: impl Into<String>,
    content: String,
) -> RawSection {
    RawSection {
        id: id.into(),
        kind: DetailSectionKind::Text,
        label: label.into(),
        language: None,
        content: Some(content),
        fields: Vec::new(),
        stats: None,
    }
}

fn extract_command(args: Option<&Value>, raw: Option<&str>) -> Option<String> {
    if let Some(value) = args.and_then(|v| v.get("command").or_else(|| v.get("cmd"))) {
        if let Some(s) = value.as_str() {
            return Some(s.to_owned());
        }
        if let Some(arr) = value.as_array() {
            let parts: Option<Vec<&str>> = arr.iter().map(Value::as_str).collect();
            if let Some(parts) = parts {
                return Some(parts.join(" "));
            }
        }
    }
    if args.is_none() {
        return raw.map(str::to_owned);
    }
    None
}

fn extract_str_field(value: Option<&Value>, keys: &[&str]) -> Option<String> {
    let obj = value?.as_object()?;
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s.to_owned());
        }
    }
    None
}

fn json_string(value: Option<&Value>, key: &str) -> Option<String> {
    value?.get(key)?.as_str().map(str::to_owned)
}

fn clean_program_result(raw: &str) -> String {
    let trimmed = raw.trim();
    // 剥离历史 `task_completed` 封装前缀（例如 `{"event":"task_completed",...}{...}`）。
    if trimmed.starts_with(r#"{"event":"task_completed""#)
        && let Some(idx) = trimmed.find("}{")
    {
        return trimmed[idx + 1..].trim().to_owned();
    }
    trimmed.to_owned()
}

fn render_value(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn strip_patch_domain(source: &str) -> (Option<String>, String) {
    let mut domain = None;
    let mut kept = Vec::new();
    for line in source.lines() {
        if domain.is_none()
            && let Some(rest) = line.strip_prefix("*** Domain: ")
        {
            domain = Some(rest.trim().to_owned());
            continue;
        }
        kept.push(line);
    }
    (domain, kept.join("\n"))
}

fn compute_diff_stats(patch: &str) -> DiffStats {
    let mut files = 0;
    let mut additions = 0;
    let mut deletions = 0;
    for line in patch.lines() {
        if line.starts_with("*** Update File: ")
            || line.starts_with("*** Add File: ")
            || line.starts_with("*** Delete File: ")
            || line.starts_with("diff --git ")
        {
            files += 1;
        } else if line.starts_with('+') && !line.starts_with("+++") {
            additions += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            deletions += 1;
        }
    }
    DiffStats {
        files,
        additions,
        deletions,
    }
}
