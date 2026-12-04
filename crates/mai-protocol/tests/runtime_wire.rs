use mai_protocol::{
    InferenceBillingRecord, RuntimeUsageSnapshot, THREAD_SCHEMA_VERSION, ThreadSnapshot,
    ThreadSubscriptionUpdate, ThreadTurnPage,
};
use pretty_assertions::assert_eq;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

const LEGACY_WIRE: &str = include_str!("fixtures/legacy-runtime-wire.json");

fn assert_wire<T: DeserializeOwned + Serialize>(expected: &Value) -> T {
    let dto = serde_json::from_value::<T>(expected.clone()).expect("读取旧协议样本");
    assert_eq!(
        serde_json::to_value(&dto).expect("序列化 Mai DTO"),
        *expected,
    );
    dto
}

#[test]
fn runtime_dtos_preserve_legacy_rest_and_sse_shapes() {
    // 使用 8fd235ac 的序列化器与合成数据采集，覆盖当前 REST 和 SSE 的 DTO。
    let wire: Value = serde_json::from_str(LEGACY_WIRE).expect("解析黄金样本");
    let snapshot = assert_wire::<ThreadSnapshot>(&wire["snapshot"]);
    assert_eq!(snapshot.schema_version, THREAD_SCHEMA_VERSION);
    assert_wire::<ThreadTurnPage>(&wire["turnPage"]);
    assert_wire::<Vec<ThreadSubscriptionUpdate>>(&wire["sse"]);
    assert_wire::<InferenceBillingRecord>(&wire["billing"]);
    assert_wire::<RuntimeUsageSnapshot>(&wire["usage"]);
}
