use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use crate::shell_quote_word;

use crate::{Result, RuntimeError};

const PROJECT_INSTRUCTION_CANDIDATE_FILES: [&str; 3] =
    ["AGENTS.override.md", "AGENTS.md", "Agents.md"];

/// mai 产品默认的项目指令文档字节上限。
const DEFAULT_PROJECT_DOC_MAX_BYTES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectInstructionSourceFile {
    pub(crate) file_name: String,
    pub(crate) container_path: String,
    pub(crate) host_path: Option<PathBuf>,
}

pub(crate) fn detect_existing_files_command(workspace_root: &str) -> String {
    PROJECT_INSTRUCTION_CANDIDATE_FILES
        .iter()
        .map(|file_name| {
            let container_path = format!("{workspace_root}/{file_name}");
            format!(
                "if [ -f {path} ]; then printf '%s\\t%s\\n' {file_name} {path}; exit 0; fi",
                file_name = shell_quote_word(file_name),
                path = shell_quote_word(&container_path),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn detected_files_from_stdout(
    workspace_root: &str,
    stdout: &str,
) -> Result<Vec<ProjectInstructionSourceFile>> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| detected_file_from_line(workspace_root, line))
        .collect()
}

pub(crate) fn load_workspace_instructions(stage_root: &Path) -> Result<String> {
    for name in PROJECT_INSTRUCTION_CANDIDATE_FILES {
        let path = stage_root.join(name);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(DEFAULT_PROJECT_DOC_MAX_BYTES as u64)
            .read_to_end(&mut bytes)?;
        return match std::str::from_utf8(&bytes) {
            Ok(text) => Ok(text.trim().to_owned()),
            Err(error)
                if error.error_len().is_none() && bytes.len() == DEFAULT_PROJECT_DOC_MAX_BYTES =>
            {
                Ok(std::str::from_utf8(&bytes[..error.valid_up_to()])
                    .expect("UTF-8 验证返回了有效前缀")
                    .trim()
                    .to_owned())
            }
            Err(error) => Err(RuntimeError::InvalidInput(format!(
                "项目指令 {} 不是 UTF-8：{error}",
                path.display()
            ))),
        };
    }
    Ok(String::new())
}

fn detected_file_from_line(
    workspace_root: &str,
    line: &str,
) -> Result<ProjectInstructionSourceFile> {
    let parts = line.split('\t').collect::<Vec<_>>();
    let [file_name, container_path] = parts.as_slice() else {
        return Err(RuntimeError::InvalidInput(format!(
            "invalid project instruction source listing: {line}"
        )));
    };
    if !PROJECT_INSTRUCTION_CANDIDATE_FILES
        .iter()
        .any(|candidate| candidate == file_name)
    {
        return Err(RuntimeError::InvalidInput(format!(
            "unsupported project instruction source listing: {line}"
        )));
    }
    let expected_path = format!("{workspace_root}/{file_name}");
    if *container_path != expected_path {
        return Err(RuntimeError::InvalidInput(format!(
            "unexpected project instruction source path: {container_path}"
        )));
    }
    Ok(ProjectInstructionSourceFile {
        file_name: (*file_name).to_string(),
        container_path: (*container_path).to_string(),
        host_path: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn parses_detected_project_instruction_file() {
        let files =
            detected_files_from_stdout("/workspace/repo", "AGENTS.md\t/workspace/repo/AGENTS.md\n")
                .expect("parse");

        assert_eq!(
            files,
            vec![ProjectInstructionSourceFile {
                file_name: "AGENTS.md".to_string(),
                container_path: "/workspace/repo/AGENTS.md".to_string(),
                host_path: None,
            }]
        );
    }

    #[test]
    fn rejects_unsupported_project_instruction_file() {
        let err =
            detected_files_from_stdout("/workspace/repo", "README.md\t/workspace/repo/README.md\n")
                .expect_err("reject source");

        assert!(
            err.to_string()
                .contains("unsupported project instruction source")
        );
    }
}
