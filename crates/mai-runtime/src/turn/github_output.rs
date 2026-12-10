//! 完整 GitHub 输出与有界模型投影；日志附件保留真实文本换行。

const TRUNCATED: &str = "\n[响应已截断；完整内容已保存为工具输出附件]";

pub(crate) enum GithubOutputKind {
    Json,
    ActionsLog,
}

pub(crate) struct GithubApiExecution {
    pub(crate) full_output: String,
    pub(crate) model_output: String,
    pub(crate) artifact_name: &'static str,
    model_limit: usize,
}

impl GithubApiExecution {
    pub(crate) fn new(full_output: String, kind: GithubOutputKind) -> Self {
        let (artifact_name, limit) = match kind {
            GithubOutputKind::Json => ("github-api-response.json", 64 * 1024),
            GithubOutputKind::ActionsLog => ("github-actions-log.txt", 32 * 1024),
        };
        let model_output = if full_output.len() <= limit {
            full_output.clone()
        } else {
            let boundary = full_output.floor_char_boundary(limit - TRUNCATED.len());
            format!("{}{TRUNCATED}", &full_output[..boundary])
        };
        Self {
            full_output,
            model_output,
            artifact_name,
            model_limit: limit,
        }
    }

    /// 附件收据也必须进入模型上下文，并计入同一个输出预算。
    pub(crate) fn model_context(
        &self,
        artifacts: &[mai_protocol::ToolOutputArtifactInfo],
    ) -> crate::Result<String> {
        if artifacts.is_empty() {
            return Ok(self.model_output.clone());
        }
        let receipt = serde_json::to_string(&serde_json::json!({"outputArtifacts": artifacts}))
            .map_err(|error| crate::RuntimeError::InvalidInput(error.to_string()))?;
        let remaining = self
            .model_limit
            .checked_sub(receipt.len() + 1)
            .ok_or_else(|| {
                crate::RuntimeError::InvalidInput(
                    "GitHub output artifact receipt exceeds model output budget".to_owned(),
                )
            })?;
        let budget = remaining.checked_sub(TRUNCATED.len()).ok_or_else(|| {
            crate::RuntimeError::InvalidInput(
                "GitHub output artifact receipt leaves no preview budget".to_owned(),
            )
        })?;
        let boundary = self.full_output.floor_char_boundary(budget);
        Ok(format!(
            "{}{TRUNCATED}\n{receipt}",
            &self.full_output[..boundary]
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_json_retains_exact_full_response_but_preview_is_not_decodable_json() {
        let value = serde_json::json!({"patch": "中文\n".repeat(30000)});
        let full = serde_json::to_string(&value).unwrap();
        let result = GithubApiExecution::new(full.clone(), GithubOutputKind::Json);
        pretty_assertions::assert_eq!(
            (&result.full_output, result.artifact_name),
            (&full, "github-api-response.json")
        );
        pretty_assertions::assert_eq!(
            serde_json::from_str::<serde_json::Value>(&result.full_output).unwrap(),
            value
        );
        assert!(result.model_output.len() <= 64 * 1024);
        assert!(result.model_output.ends_with(TRUNCATED));
        assert!(serde_json::from_str::<serde_json::Value>(&result.model_output).is_err());
    }

    #[test]
    fn large_unicode_log_keeps_exact_evidence_and_bounded_model_output() {
        let log = "中文用例 PASSED\n".repeat(5000);
        let result = GithubApiExecution::new(log.clone(), GithubOutputKind::ActionsLog);
        pretty_assertions::assert_eq!(
            (result.full_output, result.artifact_name),
            (log, "github-actions-log.txt")
        );
        assert!(result.model_output.len() <= 32 * 1024);
        assert!(result.model_output.ends_with(TRUNCATED));
    }

    #[test]
    fn artifact_identity_is_model_visible_without_exceeding_the_same_byte_budget() {
        let result =
            GithubApiExecution::new("中文日志\n".repeat(20000), GithubOutputKind::ActionsLog);
        let artifact = mai_protocol::ToolOutputArtifactInfo {
            id: "log-artifact".to_owned(),
            call_id: "log-call".to_owned(),
            agent_id: uuid::Uuid::nil(),
            name: result.artifact_name.to_owned(),
            stream: "response".to_owned(),
            size_bytes: result.full_output.len() as u64,
            created_at: mai_protocol::now(),
        };
        let expected = serde_json::json!({"outputArtifacts": [&artifact]});
        let context = result.model_context(&[artifact]).unwrap();
        let receipt: serde_json::Value =
            serde_json::from_str(context.lines().last().unwrap()).unwrap();
        pretty_assertions::assert_eq!(receipt, expected);
        assert!(context.len() <= 32 * 1024);
        assert!(context.contains("响应已截断"));
    }
}
