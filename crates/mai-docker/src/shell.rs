/// 把一个值作为单个 POSIX shell 参数传递，不能用来转义整段程序。
pub fn shell_quote_word(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    if value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/' | b':' | b'=')
    }) {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[derive(Clone, Copy)]
pub(crate) enum ShellCommandTimeout {
    Disabled,
    Seconds(u64),
}

impl ShellCommandTimeout {
    pub(crate) fn from_optional_seconds(seconds: Option<u64>) -> Self {
        match seconds {
            Some(seconds) => Self::Seconds(seconds),
            None => Self::Disabled,
        }
    }
}

pub(crate) fn shell_command_with_timeout(command: &str, timeout: ShellCommandTimeout) -> String {
    match timeout {
        ShellCommandTimeout::Seconds(seconds) if seconds > 0 => format!(
            "timeout --preserve-status {seconds}s /bin/sh -lc {}",
            shell_quote_word(command)
        ),
        ShellCommandTimeout::Disabled | ShellCommandTimeout::Seconds(_) => command.to_owned(),
    }
}
