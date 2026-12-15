//! 工具摘要仅使用已知作者的输入形状；任意 MCP/业务参数不得落入摘要。

use crate::runtime_thread_timeline::ToolCategory;

pub(crate) struct ToolPresentationMeta {
    pub category: ToolCategory,
    pub title: String,
    pub summary: String,
}

pub(crate) fn describe_tool(tool: &str, arguments: &str) -> ToolPresentationMeta {
    let decoded = (!arguments.trim().is_empty())
        .then(|| serde_json::from_str::<serde_json::Value>(arguments).ok())
        .flatten();
    match tool {
        "exec" | "exec_command" => {
            let cmd = extract_command(decoded.as_ref());
            let summary = cmd
                .as_deref()
                .and_then(|value| value.lines().find(|line| !line.trim().is_empty()))
                .map(|line| single_line(line.trim()).0)
                .unwrap_or_else(|| "执行容器命令".into());
            ToolPresentationMeta {
                category: ToolCategory::Terminal,
                title: "运行命令".into(),
                summary,
            }
        }
        "run_code" => {
            let code = extract_string(decoded.as_ref(), &["code", "script", "program"])
                .or_else(|| (!arguments.trim().is_empty()).then(|| arguments.to_owned()));
            let summary = code
                .as_deref()
                .and_then(|value| {
                    value
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty() && !line.starts_with("--"))
                        .or_else(|| value.lines().map(str::trim).find(|line| !line.is_empty()))
                })
                .map(|line| single_line(line).0)
                .unwrap_or_else(|| "执行 Lua 程序".into());
            ToolPresentationMeta {
                category: ToolCategory::Program,
                title: "执行程序".into(),
                summary,
            }
        }
        "apply_patch" => {
            let patch = extract_string(decoded.as_ref(), &["patch", "input", "diff"]);
            let summary = patch
                .as_deref()
                .and_then(first_patch_file)
                .map(|file| single_line(file).0)
                .unwrap_or_else(|| "应用文件补丁".into());
            ToolPresentationMeta {
                category: ToolCategory::Patch,
                title: "应用补丁".into(),
                summary,
            }
        }
        "api" => ToolPresentationMeta {
            category: ToolCategory::Search,
            title: "查找工具".into(),
            summary: extract_string(decoded.as_ref(), &["query", "name"])
                .map(|value| single_line(value.trim()).0)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "查找授权工具".into()),
        },
        "task" => ToolPresentationMeta {
            category: ToolCategory::Program,
            title: "任务控制".into(),
            summary: extract_string(decoded.as_ref(), &["op", "operation", "id"])
                .map(|value| single_line(value.trim()).0)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "查看或控制程序".into()),
        },
        "skills_list" => ToolPresentationMeta {
            category: ToolCategory::Skill,
            title: "列出技能".into(),
            summary: "列出可用技能".into(),
        },
        "skill_view" => ToolPresentationMeta {
            category: ToolCategory::Skill,
            title: "读取技能".into(),
            summary: extract_string(decoded.as_ref(), &["name", "skill"])
                .map(|value| single_line(value.trim()).0)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "读取技能".into()),
        },
        "write_session_note" | "apply_session_note_patch" => ToolPresentationMeta {
            category: ToolCategory::Note,
            title: "会话笔记".into(),
            summary: "更新会话笔记".into(),
        },
        "read_session_note" => ToolPresentationMeta {
            category: ToolCategory::Note,
            title: "会话笔记".into(),
            summary: "读取会话笔记".into(),
        },
        "search_session_note" => ToolPresentationMeta {
            category: ToolCategory::Note,
            title: "会话笔记".into(),
            summary: "搜索会话笔记".into(),
        },
        "web_search" => ToolPresentationMeta {
            category: ToolCategory::Search,
            title: "搜索网页".into(),
            summary: extract_string(decoded.as_ref(), &["query", "q"])
                .map(|value| single_line(value.trim()).0)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "搜索网页".into()),
        },
        "read_tool_artifact" => ToolPresentationMeta {
            category: ToolCategory::Note,
            title: "读取产物".into(),
            summary: extract_string(
                decoded.as_ref(),
                &["artifactId", "artifact_id", "path", "id"],
            )
            .map(|value| single_line(value.trim()).0)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "读取工具输出产物".into()),
        },
        "github_api_request" => ToolPresentationMeta {
            category: ToolCategory::Git,
            title: "GitHub API".into(),
            summary: extract_string(decoded.as_ref(), &["path", "endpoint", "operation"])
                .map(|value| single_line(value.trim()).0)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "调用 GitHub API".into()),
        },
        other if other.starts_with("github_actions") || other.contains("ci_log") => {
            ToolPresentationMeta {
                category: ToolCategory::Git,
                title: "CI 日志".into(),
                summary: extract_string(decoded.as_ref(), &["path", "jobId", "runId", "query"])
                    .map(|value| single_line(value.trim()).0)
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "读取 CI 运行日志".into()),
            }
        }
        "finish_turn" => ToolPresentationMeta {
            category: ToolCategory::Tool,
            title: "提交结果".into(),
            summary: "提交本轮结果".into(),
        },
        other if other.starts_with("mcp.") || other.contains("::") => ToolPresentationMeta {
            category: ToolCategory::Mcp,
            title: "MCP 工具".into(),
            summary: single_line(other).0,
        },
        other if other.contains("git") || other.contains("review") => ToolPresentationMeta {
            category: ToolCategory::Git,
            title: humanize_tool_name(other),
            summary: extract_string(decoded.as_ref(), &["operation", "action", "path", "title"])
                .map(|value| single_line(value.trim()).0)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| single_line(other).0),
        },
        other if other.contains("search") || other.contains("grep") || other.contains("find") => {
            ToolPresentationMeta {
                category: ToolCategory::Search,
                title: humanize_tool_name(other),
                summary: extract_string(decoded.as_ref(), &["query", "pattern", "path"])
                    .map(|value| single_line(value.trim()).0)
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| single_line(other).0),
            }
        }
        other => ToolPresentationMeta {
            category: ToolCategory::Tool,
            title: humanize_tool_name(other),
            summary: single_line(other).0,
        },
    }
}

pub(crate) fn category_label(category: ToolCategory) -> &'static str {
    match category {
        ToolCategory::Terminal => "运行命令",
        ToolCategory::Program => "执行程序",
        ToolCategory::Patch => "修改文件",
        ToolCategory::Search => "检索查询",
        ToolCategory::Git => "Git / GitHub",
        ToolCategory::Note => "会话笔记",
        ToolCategory::Skill => "技能调用",
        ToolCategory::Mcp => "MCP 调用",
        ToolCategory::Tool => "工具调用",
    }
}

pub(super) fn summary(tool: &str, arguments: &str) -> (String, bool) {
    match tool {
        "run_code" => ("执行 Lua 程序".into(), false),
        "exec" => {
            let decoded = serde_json::from_str::<serde_json::Value>(arguments).ok();
            let command = decoded
                .as_ref()
                .and_then(|value| value.get("command"))
                .and_then(serde_json::Value::as_str);
            match command.and_then(|command| command.lines().find(|line| !line.trim().is_empty())) {
                Some(line) => (single_line(line.trim()).0, true),
                None => ("执行容器命令".into(), false),
            }
        }
        "apply_patch" => ("应用文件补丁".into(), false),
        "api" => ("查找授权工具".into(), false),
        "task" => ("查看或控制 Lua 程序".into(), false),
        "skills_list" => ("列出技能".into(), false),
        "skill_view" => ("读取技能".into(), false),
        "write_session_note" | "apply_session_note_patch" => ("更新会话笔记".into(), false),
        "read_session_note" => ("读取会话笔记".into(), false),
        "search_session_note" => ("搜索会话笔记".into(), false),
        "web_search" => ("搜索网页".into(), false),
        "github_api_request" => ("调用 GitHub API".into(), false),
        "finish_turn" => ("提交本轮结果".into(), false),
        other => (single_line(other).0, false),
    }
}

pub(super) fn single_line(text: &str) -> (String, bool) {
    const MAX_CHARS: usize = 160;
    let mut chars = text.chars().filter(|ch| !ch.is_control());
    let mut line: String = chars.by_ref().take(MAX_CHARS).collect();
    let truncated = chars.next().is_some();
    if truncated {
        line.push('…');
    }
    (line, truncated)
}

fn extract_command(decoded: Option<&serde_json::Value>) -> Option<String> {
    let value = decoded?.get("command").or_else(|| decoded?.get("cmd"))?;
    if let Some(text) = value.as_str() {
        return Some(text.to_owned());
    }
    if let Some(items) = value.as_array() {
        let parts: Option<Vec<&str>> = items.iter().map(serde_json::Value::as_str).collect();
        if let Some(parts) = parts {
            return Some(parts.join(" "));
        }
    }
    None
}

fn extract_string(decoded: Option<&serde_json::Value>, keys: &[&str]) -> Option<String> {
    let obj = decoded?.as_object()?;
    for key in keys {
        if let Some(text) = obj.get(*key).and_then(serde_json::Value::as_str)
            && !text.trim().is_empty()
        {
            return Some(text.to_owned());
        }
    }
    None
}

fn first_patch_file(patch: &str) -> Option<&str> {
    for line in patch.lines() {
        for prefix in [
            "*** Update File: ",
            "*** Add File: ",
            "*** Delete File: ",
            "+++ b/",
            "diff --git a/",
        ] {
            if let Some(rest) = line.strip_prefix(prefix) {
                let path = rest.split_whitespace().next().unwrap_or(rest).trim();
                if !path.is_empty() {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn humanize_tool_name(name: &str) -> String {
    let cleaned = name.replace(['_', '-', '.'], " ");
    let mut result = String::new();
    for (index, word) in cleaned.split_whitespace().enumerate() {
        if index > 0 {
            result.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            for upper in first.to_uppercase() {
                result.push(upper);
            }
            result.push_str(chars.as_str());
        }
    }
    if result.is_empty() {
        "工具调用".into()
    } else {
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{describe_tool, summary};
    use crate::runtime_thread_timeline::ToolCategory;
    use pretty_assertions::assert_eq;

    #[test]
    fn known_skill_and_note_tools_use_localized_summaries_without_exposing_body() {
        for (tool, args, expected) in [
            ("skills_list", "{}", "列出技能"),
            ("skill_view", r#"{"name":"review"}"#, "读取技能"),
            (
                "write_session_note",
                r#"{"content":"private note"}"#,
                "更新会话笔记",
            ),
            (
                "apply_session_note_patch",
                r#"{"patch":"private patch"}"#,
                "更新会话笔记",
            ),
            ("read_session_note", r#"{"startLine":1}"#, "读取会话笔记"),
            (
                "search_session_note",
                r#"{"query":"private query"}"#,
                "搜索会话笔记",
            ),
        ] {
            assert_eq!(summary(tool, args), (expected.to_owned(), false), "{tool}");
        }
    }

    #[test]
    fn describe_tool_extracts_command_patch_and_lua_preview() {
        let exec = describe_tool(
            "exec",
            r#"{"command":"cargo test -p mai-runtime\necho ok"}"#,
        );
        assert_eq!(exec.category, ToolCategory::Terminal);
        assert_eq!(exec.title, "运行命令");
        assert_eq!(exec.summary, "cargo test -p mai-runtime");

        let patch = describe_tool(
            "apply_patch",
            r#"{"patch":"*** Begin Patch\n*** Update File: crates/mai-server/src/main.rs\n@@\n-a\n+b"}"#,
        );
        assert_eq!(patch.category, ToolCategory::Patch);
        assert_eq!(patch.summary, "crates/mai-server/src/main.rs");

        let note = describe_tool("write_session_note", r#"{"content":"secret body"}"#);
        assert_eq!(note.category, ToolCategory::Note);
        assert_eq!(note.summary, "更新会话笔记");
    }
}
