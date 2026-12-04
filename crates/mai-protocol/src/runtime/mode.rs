use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

/// 会话的模式标识。JSON 使用 `mode.<name>` 字符串。
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct ThreadModeId(String);

impl ThreadModeId {
    pub fn new(value: impl Into<String>) -> Result<Self, InvalidThreadModeId> {
        let value = value.into();
        if let Some(name) = value.strip_prefix("mode.")
            && !name.is_empty()
            && value.len() <= 64
            && name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            })
        {
            Ok(Self(value))
        } else {
            Err(InvalidThreadModeId(value))
        }
    }

    pub fn simple() -> Self {
        Self("mode.simple".into())
    }

    pub fn task() -> Self {
        Self("mode.task".into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for ThreadModeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidThreadModeId(String);

impl fmt::Display for InvalidThreadModeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "会话模式标识无效：{}", self.0)
    }
}

impl std::error::Error for InvalidThreadModeId {}
