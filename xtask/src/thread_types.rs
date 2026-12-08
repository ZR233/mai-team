//! 从 Rust 协议导出递归依赖；调用者自行决定输出文件，不写 Web 工作树。

use std::collections::BTreeMap;

use mai_protocol::{ThreadSubscriptionUpdate, ThreadTurnPage};
use ts_rs::{Config, TS, TypeVisitor};

pub(crate) fn generate() -> String {
    let mut declarations = Declarations {
        config: Config::default().with_large_int("number"),
        types: BTreeMap::new(),
    };
    declarations.visit::<ThreadSubscriptionUpdate>();
    declarations.visit::<ThreadTurnPage>();

    let mut output =
        String::from("// 由 `cargo xtask generate thread-types` 从 mai-protocol 生成。\n");
    output.push_str("\n// 协议 schema 版本：严格校验必须引用本常量，不得另写版本值。\n");
    output.push_str(&format!(
        "export const THREAD_SCHEMA_VERSION: number = {};\n",
        mai_protocol::THREAD_SCHEMA_VERSION
    ));
    for declaration in declarations.types.values() {
        output.push_str("\nexport ");
        for line in declaration.lines() {
            output.push_str(line.trim_end());
            output.push('\n');
        }
    }
    output
}

struct Declarations {
    config: Config,
    types: BTreeMap<String, String>,
}

impl TypeVisitor for Declarations {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        if T::output_path().is_none() {
            return;
        }
        let name = T::ident(&self.config);
        if !self.types.contains_key(&name) {
            self.types.insert(name, T::decl(&self.config));
            T::visit_dependencies(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_wire_types_include_versioned_presentation_and_activity() {
        let output = generate();
        for field in [
            "presentationContract?: string",
            "summary?: string",
            "parentToolCallId?: string",
            "timelineRole?: TimelineRole",
            "\"threadStatusChanged\"",
            "\"activityChanged\"",
        ] {
            assert!(output.contains(field), "缺少协议声明：{field}");
        }
        assert!(!output.contains("bigint"));
        assert!(output.lines().all(|line| line == line.trim_end()));
    }
}
