use crate::ActionsLogError;

/// GitHub 日志端点规定的响应编码；不通过尝试 JSON 解析来猜测响应类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionsLogFormat {
    Text,
    Zip,
}

/// 已识别并校验的 Actions job、step 或 run 日志端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionsLogTarget {
    path: String,
    format: ActionsLogFormat,
}

impl ActionsLogTarget {
    /// 识别日志端点；其它 GitHub API 返回 `None`，日志端点中的非法参数显式报错。
    pub fn parse(path: &str) -> Result<Option<Self>, ActionsLogError> {
        let clean = path.split('?').next().unwrap_or(path);
        let parts = clean.split('/').collect::<Vec<_>>();
        let (format, ids) = match parts.as_slice() {
            ["", "repos", owner, repo, "actions", "jobs", id, "logs"]
                if !owner.is_empty() && !repo.is_empty() =>
            {
                (ActionsLogFormat::Text, vec![*id])
            }
            [
                "",
                "repos",
                owner,
                repo,
                "actions",
                "jobs",
                id,
                "steps",
                step,
                "logs",
            ] if !owner.is_empty() && !repo.is_empty() => {
                (ActionsLogFormat::Text, vec![*id, *step])
            }
            ["", "repos", owner, repo, "actions", "runs", id, "logs"]
                if !owner.is_empty() && !repo.is_empty() =>
            {
                (ActionsLogFormat::Zip, vec![*id])
            }
            [
                "",
                "repos",
                owner,
                repo,
                "actions",
                "runs",
                id,
                "attempts",
                attempt,
                "logs",
            ] if !owner.is_empty() && !repo.is_empty() => {
                (ActionsLogFormat::Zip, vec![*id, *attempt])
            }
            _ => return Ok(None),
        };
        if path != clean
            || parts.iter().any(|part| {
                matches!(*part, "." | "..")
                    || part.contains(['%', '#', '\\'])
                    || part.contains(char::is_whitespace)
            })
            || ids.iter().any(|id| {
                !id.bytes().all(|byte| byte.is_ascii_digit())
                    || id.parse::<u64>().map_or(true, |value| value == 0)
            })
        {
            return Err(ActionsLogError::InvalidEndpoint);
        }
        Ok(Some(Self {
            path: path.to_owned(),
            format,
        }))
    }

    /// 仍由调用方校验项目权限的 GitHub API 路径，不接受任意下载 URL。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 该端点的固定编码。
    pub fn format(&self) -> ActionsLogFormat {
        self.format
    }
}
