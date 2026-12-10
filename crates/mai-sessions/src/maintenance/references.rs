//! 只转换 SDK 结构化资源及已知 exec 回执里的资源引用；不猜测未知业务数据。

use std::{collections::BTreeSet, fs, path::Path};

use any_agent::context::content_hash;
use serde_json::{Value, json};

use super::{ensure, invalid};
use crate::Result;

pub(super) struct Resources<'a> {
    pub source: &'a Path,
    pub destination: &'a Path,
    pub retained: BTreeSet<String>,
}

impl Resources<'_> {
    pub fn rewrite(&mut self, value: &mut Value) -> Result<()> {
        match value {
            Value::Object(fields) => {
                if fields.get("kind").and_then(Value::as_str) == Some("resource") {
                    ensure(fields.len() == 2, "未知 resource 内容字段")?;
                    let reference = fields
                        .get_mut("reference")
                        .ok_or_else(|| invalid("资源缺少 reference"))?;
                    self.reference(reference)?;
                    return Ok(());
                }
                if fields.len() == 2
                    && fields.contains_key("callId")
                    && fields.contains_key("reference")
                {
                    ensure(fields["callId"].is_string(), "修复引用缺少调用身份")?;
                    return self.reference(fields.get_mut("reference").expect("已检查引用"));
                }
                if fields.contains_key("contentDigest") || fields.contains_key("resourceId") {
                    return Err(invalid("未知位置或混合版本的资源引用，拒绝推测转换"));
                }
                // 只保留已证明的文本和 JSON 参数封装。嵌套资源格式必须另行实现专属转换器。
                if fields.contains_key("format") && fields.contains_key("content") {
                    ensure(fields.len() == 3, "未知 opaque envelope 字段")?;
                    let version = fields.get("version").and_then(Value::as_u64);
                    let format = fields["format"]
                        .as_str()
                        .ok_or_else(|| invalid("opaque format 无效"))?;
                    let content = fields["content"]
                        .as_str()
                        .ok_or_else(|| invalid("opaque content 无效"))?;
                    match (format, version) {
                        ("text/plain", Some(1)) => {}
                        ("application/json", Some(1)) => {
                            let nested = super::json::parse(content.as_bytes())?;
                            ensure(
                                !has_resource(&nested),
                                "JSON opaque 含资源，尚无已证明的生产者转换器",
                            )?;
                        }
                        (
                            "pl.model.sub-attempt-settlement"
                            | "pl.model.failure"
                            | "pl.model.assistant"
                            | "pl.model.compaction",
                            _,
                        ) => {
                            let nested = super::json::parse(content.as_bytes())?;
                            ensure(!has_resource(&nested), "旧模型回执含未知资源引用")?;
                            let payload: any_agent::context::OpaquePayload =
                                serde_json::from_value(Value::Object(fields.clone()))?;
                            if format == "pl.model.sub-attempt-settlement" {
                                pl_model_runtime::runtime::decode_legacy_sub_attempt_receipt(
                                    &payload,
                                )
                                .map_err(|error| invalid(format!("旧推理结算不受支持：{error}")))?;
                            } else {
                                pl_model_runtime::runtime::decode_legacy_model_receipt(&payload)
                                    .map_err(|error| {
                                        invalid(format!("旧模型回执不受支持：{error}"))
                                    })?;
                            }
                        }
                        _ => {
                            return Err(invalid(format!(
                                "尚未覆盖的 opaque producer 或版本: {format}"
                            )));
                        }
                    }
                    return Ok(());
                }
                let command_result = matches!(
                    fields.get("toolId").and_then(Value::as_str),
                    Some("exec" | "exec_command" | "write_stdin")
                );
                for (key, child) in fields {
                    if command_result && key == "output" {
                        self.command_output(child)?;
                    } else if matches!(key.as_str(), "toolData" | "data" | "details") {
                        ensure(!has_resource(child), "业务数据中含资源，拒绝泛化改写")?;
                    } else {
                        self.rewrite(child)?;
                    }
                }
            }
            Value::Array(values) => {
                for child in values {
                    self.rewrite(child)?;
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
        Ok(())
    }

    fn command_output(&mut self, output: &mut Value) -> Result<()> {
        let path = "/details/command";
        let mut streams = Vec::new();
        if let Some(command) = output.pointer_mut(path).and_then(Value::as_object_mut) {
            for key in ["stdoutResource", "stderrResource"] {
                if let Some(mut reference) = command.remove(key) {
                    if !reference.is_null() {
                        self.reference(&mut reference)?;
                    }
                    streams.push((key, reference));
                }
            }
        }
        self.rewrite(output)?;
        if !streams.is_empty() {
            let command = output
                .pointer_mut(path)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| invalid("命令回执丢失捕获元数据"))?;
            for (key, reference) in streams {
                command.insert(key.into(), reference);
            }
        }
        Ok(())
    }

    fn reference(&mut self, reference: &mut Value) -> Result<()> {
        let fields = reference
            .as_object()
            .ok_or_else(|| invalid("资源引用不是对象"))?;
        ensure(fields.len() == 4, "旧资源引用字段不匹配")?;
        let id = fields
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("旧资源 ID 缺失"))?;
        let key = id
            .strip_prefix("mai.thread.resource:")
            .ok_or_else(|| invalid("非 MAI 资源身份"))?;
        ensure(
            key.len() == 64
                && key
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "资源摘要身份无效",
        )?;
        ensure(
            fields.get("contentDigest").and_then(Value::as_str)
                == Some(format!("sha256:{key}").as_str()),
            "旧摘要与 ID 不一致",
        )?;
        let length = fields
            .get("byteLen")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("资源长度无效"))?;
        let media = fields
            .get("mediaType")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("资源 MIME 缺失"))?;
        let essence = media.split(';').next().unwrap_or_default().trim();
        ensure(
            essence.split_once('/').is_some_and(|(a, b)| {
                !a.is_empty()
                    && !b.is_empty()
                    && !b.contains('/')
                    && a.bytes()
                        .chain(b.bytes())
                        .all(|c| c.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&c))
            }),
            "资源 MIME 无效",
        )?;
        let source = self.source.join(key);
        ensure(
            fs::symlink_metadata(&source)?.file_type().is_file(),
            "资源对象不是普通文件",
        )?;
        let bytes = fs::read(source)?;
        ensure(
            bytes.len() as u64 == length && content_hash(&bytes) == format!("sha256:{key}"),
            "实际资源长度或摘要不匹配",
        )?;
        if self.retained.insert(key.to_owned()) {
            fs::write(self.destination.join(key), &bytes)?;
        }
        *reference = json!({"resourceId":id, "bytes":length, "mediaType":media});
        Ok(())
    }
}

fn has_resource(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            fields.contains_key("contentDigest")
                || fields.contains_key("resourceId")
                || fields.values().any(has_resource)
        }
        Value::Array(values) => values.iter().any(has_resource),
        Value::String(text) => {
            text.contains("mai.thread.resource:") || text.contains("contentDigest")
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}
