//! SDK 账本到现有产品账单的显式投影；实际费用不能冒充标准估算价。
use mai_protocol::{InferenceTiming, PricingOutcome, RuntimeCostAmount, UnpricedReason};
use mai_sessions::SessionStoreError;
use pl_model::completion::InferenceBillingRecord;
use pl_model::model::{CostUnknownReason, CostValue, Decimal};

type Result<T> = std::result::Result<T, SessionStoreError>;

pub(super) fn project_billing(
    source: &InferenceBillingRecord,
) -> Result<mai_protocol::InferenceBillingRecord> {
    // 持久层保留 SDK 的完整记录，Review API 使用产品字段。
    let mut wire = serde_json::to_value(source)?;
    let fields = wire
        .as_object_mut()
        .ok_or_else(|| SessionStoreError::Invalid("SDK 结算不是 JSON 对象".into()))?;
    fields.insert(
        "providerInstanceId".into(),
        source.account_id.as_str().into(),
    );
    fields.insert(
        "provider".into(),
        source
            .account_display_name
            .as_deref()
            .unwrap_or_default()
            .into(),
    );
    fields.insert(
        "model".into(),
        source.model_id.as_deref().unwrap_or_default().into(),
    );
    if let Some(effort) = fields.remove("effort") {
        fields.insert("reasoningEffort".into(), effort);
    }
    if let Some(timing) = source.timing {
        fields.insert(
            "timing".into(),
            serde_json::to_value(InferenceTiming {
                ttft_millis: timing.ttft_millis,
                decode_millis: timing.decode_millis,
                total_millis: timing.response_millis,
            })?,
        );
    }
    if let Some(legacy) = &source.legacy_accounting {
        // 产品旧接口继续显示原估算与原价快照；不读取或重解释新费用维度。
        fields.insert(
            "accounting".into(),
            serde_json::from_slice(&serde_json::to_vec(legacy)?)?,
        );
        return Ok(serde_json::from_value(wire)?);
    }
    let standard = &source.accounting.costs.standard;
    let pricing = match &standard.value {
        CostValue::Known { amount, .. } => PricingOutcome::Estimated {
            cost: RuntimeCostAmount {
                currency: amount.currency.to_string(),
                amount: product_amount(amount.amount)?,
            },
            cache_savings: standard
                .breakdown
                .as_ref()
                .and_then(|value| value.cache_savings)
                .map(|amount_value| {
                    Ok::<_, SessionStoreError>(RuntimeCostAmount {
                        currency: amount.currency.to_string(),
                        amount: product_amount(amount_value)?,
                    })
                })
                .transpose()?,
        },
        CostValue::Zero { .. } => PricingOutcome::NoCharge,
        CostValue::Unknown {
            reason: CostUnknownReason::Disabled,
        } => PricingOutcome::Disabled,
        CostValue::Unknown { reason } => PricingOutcome::Unpriced {
            reason: match reason {
                CostUnknownReason::MissingUsage => UnpricedReason::MissingUsage,
                CostUnknownReason::InvalidUsage | CostUnknownReason::ArithmeticOverflow => {
                    UnpricedReason::InvalidUsage
                }
                CostUnknownReason::MissingCacheUsage => UnpricedReason::MissingCacheUsage,
                CostUnknownReason::UnsupportedServiceTier => UnpricedReason::UnsupportedServiceTier,
                CostUnknownReason::MissingPrice
                | CostUnknownReason::UnknownModel
                | CostUnknownReason::UnknownBillingPolicy
                | CostUnknownReason::UnknownQuotaConsumption
                | CostUnknownReason::AmbiguousProviderReport
                | CostUnknownReason::LegacyUnknown
                | CostUnknownReason::Disabled => UnpricedReason::MissingPrice,
            },
        },
    };
    fields.insert(
        "accounting".into(),
        serde_json::json!({
            "usage": source.accounting.usage,
            "pricing": pricing,
            // 新 tariff 的多维来源不能伪装成旧单价快照；完整来源仍原样保存在 SDK 账本。
            "priceSnapshot": null,
            "requestStartedAt": source.accounting.request_started_at,
        }),
    );
    Ok(serde_json::from_value(wire)?)
}

fn product_amount(value: Decimal) -> Result<f64> {
    value
        .to_string()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| SessionStoreError::Invalid("SDK 金额无法表示为产品数值".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn billing_preserves_standard_estimate_and_unknown_usage_without_substituting_actual_cost() {
        for (standard, expected) in [
            (
                json!({"kind":"known","amount":{"currency":"USD","amount":"1.25"},"evidence":"officialTariff"}),
                json!({"kind":"estimated","cost":{"currency":"USD","amount":1.25},"cacheSavings":null}),
            ),
            (
                json!({"kind":"unknown","reason":"missingUsage"}),
                json!({"kind":"unpriced","reason":"missingUsage"}),
            ),
            (
                json!({"kind":"zero","currency":null,"reason":"noCharge","evidence":"billingPolicy"}),
                json!({"kind":"noCharge"}),
            ),
            (
                json!({"kind":"unknown","reason":"disabled"}),
                json!({"kind":"disabled"}),
            ),
        ] {
            let source = serde_json::from_value(json!({
                "inferenceId":"original", "accountId":"account", "accountDisplayName":"Account", "modelId":"model",
                "timing":{"firstOutputSource":"unobserved","responseMillis":345},
                "accounting":{"usage":{"outputTokens":17},"costs":{
                    "standard":{"value":standard,"tariffSnapshot":null,"breakdown":null},
                    "actual":{"value":{"kind":"known","amount":{"currency":"USD","amount":"9"},"evidence":"providerConfirmed"},"tariffSnapshot":null,"breakdown":null}
                }},"recordedAt":42
            })).unwrap();
            let result = project_billing(&source).unwrap();
            assert_eq!(
                (
                    result.inference_id.as_str(),
                    result.provider_instance_id.as_str(),
                    result.provider.as_str(),
                    result.model.as_str(),
                    result.timing
                ),
                (
                    "original",
                    "account",
                    "Account",
                    "model",
                    Some(InferenceTiming {
                        ttft_millis: None,
                        decode_millis: None,
                        total_millis: 345
                    })
                )
            );
            assert_eq!(
                serde_json::to_value(result.accounting).unwrap(),
                json!({
                    "usage":{"inputTokens":null,"outputTokens":17,"cacheReadTokens":null,"cacheWriteTokens":null,"reasoningTokens":null,"totalTokens":null}, "pricing":expected,"priceSnapshot":null,"requestStartedAt":null
                })
            );
        }
    }
}
