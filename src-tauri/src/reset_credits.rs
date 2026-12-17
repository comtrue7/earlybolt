//! Display-only reset coupons. No redemption identifiers or actions are exposed.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credit {
    pub expires_at: Option<i64>,
    pub expiry_label: Option<String>,
    pub no_expiry: bool,
    /// Which limit the reset refills, as the service names it (Claude only)
    #[serde(default)]
    pub kind_label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Summary {
    pub available_count: u32,
    pub credits: Option<Vec<Credit>>,
}

impl Summary {
    pub fn codex(value: &Value) -> Option<Self> {
        let count = u32::try_from(value.get("availableCount")?.as_u64()?).ok()?;
        let credits = value.get("credits").and_then(Value::as_array).map(|rows| rows.iter()
            .filter(|row| row["status"] == "available" && row["resetType"] == "codexRateLimits")
            .take(100).map(|row| Credit {
                expires_at: row["expiresAt"].as_i64().filter(|v| *v > 0),
                expiry_label: None,
                no_expiry: row.get("expiresAt").is_some_and(Value::is_null),
                kind_label: None,
            }).collect());
        Some(Self { available_count: count, credits })
    }

    /// Accept only the small display schema from the isolated Claude usage page.
    pub fn claude(value: &Value) -> Option<Self> {
        let count = u32::try_from(value.get("available_count")?.as_u64()?).ok()?;
        if count > 1000 { return None; }
        let credits = value.get("credits").and_then(Value::as_array).map(|rows| rows.iter().take(100)
            .map(|row| Credit {
                expires_at: row["expires_at"].as_i64().filter(|v| *v > 0),
                expiry_label: row["expiry_label"].as_str().map(|s| s.chars().filter(|c| !c.is_control()).take(140).collect::<String>())
                    .filter(|s| !s.is_empty()),
                no_expiry: row["no_expiry"].as_bool() == Some(true),
                kind_label: row["kind_label"].as_str().and_then(crate::claude_usage::clean_label),
            }).collect());
        Some(Self { available_count: count, credits })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_count_is_authoritative_when_detail_rows_are_capped() {
        let summary = Summary::codex(&json!({"availableCount":2,"credits":[
            {"id":"DO-NOT-COPY","resetType":"codexRateLimits","status":"available","expiresAt":1900000000i64},
            {"resetType":"codexRateLimits","status":"redeemed","expiresAt":1900000001i64}
        ]})).unwrap();
        assert_eq!(summary.available_count, 2);
        let rows = summary.credits.as_ref().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].expires_at, Some(1900000000));
        assert!(!serde_json::to_string(&summary).unwrap().contains("DO-NOT-COPY"));
    }

    #[test]
    fn unknown_details_zero_and_nonexpiring_coupons_are_distinct() {
        assert!(Summary::codex(&Value::Null).is_none());
        assert!(Summary::codex(&json!({"availableCount":-1})).is_none());
        let unknown = Summary::codex(&json!({"availableCount":2,"credits":null})).unwrap();
        assert!(unknown.credits.is_none());
        let zero = Summary::codex(&json!({"availableCount":0,"credits":[]})).unwrap();
        assert_eq!(zero.available_count, 0);
        assert!(zero.credits.unwrap().is_empty());
        let rows = Summary::codex(&json!({"availableCount":2,"credits":[
            {"resetType":"codexRateLimits","status":"available","expiresAt":null},
            {"resetType":"codexRateLimits","status":"available"}
        ]})).unwrap().credits.unwrap();
        assert!(rows[0].no_expiry);
        assert!(!rows[1].no_expiry);
    }

    #[test]
    fn claude_copies_only_count_and_safe_expiry_labels() {
        let summary = Summary::claude(&json!({"available_count":1,"token":"PRIVATE","credits":[{
            "expires_at":1900000000i64,"expiry_label":"2026년 10월 30일 만료","cookie":"PRIVATE","kind_label":"Fable 리셋"
        }]})).unwrap();
        assert_eq!(summary.available_count, 1);
        assert_eq!(summary.credits.as_ref().unwrap()[0].kind_label.as_deref(), Some("Fable 리셋"));
        assert!(!serde_json::to_string(&summary).unwrap().contains("PRIVATE"));
        assert!(Summary::claude(&json!({"available_count":null})).is_none());
    }
}
