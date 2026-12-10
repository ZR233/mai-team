use serde::{Deserialize, Deserializer, Serialize};

/// 项目同时执行的 Review Job 上限，在线协议使用 1 到 16 的 JSON 整数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct ReviewConcurrency(u8);

impl ReviewConcurrency {
    pub const MAX: u8 = 16;

    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for ReviewConcurrency {
    fn default() -> Self {
        Self(1)
    }
}

impl TryFrom<u8> for ReviewConcurrency {
    type Error = &'static str;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if (1..=Self::MAX).contains(&value) {
            Ok(Self(value))
        } else {
            Err("max_concurrent_reviews must be an integer between 1 and 16")
        }
    }
}

impl From<ReviewConcurrency> for u8 {
    fn from(value: ReviewConcurrency) -> Self {
        value.get()
    }
}

pub(super) fn deserialize_patch<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ReviewConcurrency>, D::Error> {
    ReviewConcurrency::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use crate::{CreateProjectRequest, UpdateProjectRequest};

    #[test]
    fn review_concurrency_json_accepts_only_in_range_integers() {
        assert_eq!(
            serde_json::from_str::<CreateProjectRequest>("{}")
                .unwrap()
                .max_concurrent_reviews
                .get(),
            1
        );
        assert_eq!(
            serde_json::from_str::<UpdateProjectRequest>("{}")
                .unwrap()
                .max_concurrent_reviews,
            None
        );
        for value in [1, 16] {
            let input = format!("{{\"max_concurrent_reviews\":{value}}}");
            let patch: UpdateProjectRequest = serde_json::from_str(&input).unwrap();
            assert_eq!(patch.max_concurrent_reviews.unwrap().get(), value);
            assert_eq!(
                serde_json::to_value(patch).unwrap()["max_concurrent_reviews"],
                value
            );
        }
        for value in ["null", "0", "-1", "1.5", "1.0", "\"\"", "\"2\"", "17"] {
            let input = format!("{{\"max_concurrent_reviews\":{value}}}");
            assert!(
                serde_json::from_str::<UpdateProjectRequest>(&input).is_err(),
                "{input}"
            );
            assert!(
                serde_json::from_str::<CreateProjectRequest>(&input).is_err(),
                "{input}"
            );
        }
    }
}
