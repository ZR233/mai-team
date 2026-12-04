//! 工具摘要仅使用已知作者的输入形状；任意 MCP/业务参数不得落入摘要。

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
        "discover_tools" => ("查找授权工具".into(), false),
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

#[cfg(test)]
mod tests {
    use super::summary;
    use pretty_assertions::assert_eq;

    #[test]
    fn known_skill_and_note_tools_use_localized_summaries_without_exposing_body() {
        for (tool, args, expected) in [
            ("skills_list", "{}", "列出技能"),
            ("skill_view", r#"{"name":"review"}"#, "读取技能"),
            ("write_session_note", r#"{"content":"private note"}"#, "更新会话笔记"),
            ("apply_session_note_patch", r#"{"patch":"private patch"}"#, "更新会话笔记"),
            ("read_session_note", r#"{"startLine":1}"#, "读取会话笔记"),
            ("search_session_note", r#"{"query":"private query"}"#, "搜索会话笔记"),
        ] {
            assert_eq!(summary(tool, args), (expected.to_owned(), false), "{tool}");
        }
    }
}
