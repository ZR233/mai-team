//! 游标只绑定冻结来源、请求与目录条目快照，不承载读取授权。
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use super::super::file_error;

#[derive(Serialize, Deserialize)]
struct Cursor {
    kind: String,
    key: String,
    snapshot: String,
    offset: usize,
}

pub(super) fn encode(key: &str, snapshot: &str, offset: usize) -> String {
    URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&Cursor {
            kind: "list".into(),
            key: key.into(),
            snapshot: snapshot.into(),
            offset,
        })
        .expect("固定游标可编码为 JSON"),
    )
}

pub(super) fn resolve(
    cursor: Option<&str>,
    key: &str,
    snapshot: &str,
) -> pl_protocol::Result<(usize, bool)> {
    let Some(value) = cursor.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok((0, false));
    };
    let decoded = URL_SAFE_NO_PAD
        .decode(value)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Cursor>(&bytes).ok());
    let Some(cursor) = decoded else {
        return Ok((0, true));
    };
    if cursor.kind != "list" || cursor.key != key {
        return Err(file_error("cursor 不属于当前请求或冻结环境"));
    }
    if cursor.snapshot != snapshot {
        return Ok((0, true));
    }
    Ok((cursor.offset, false))
}
