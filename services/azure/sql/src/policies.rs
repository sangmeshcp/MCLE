//! The policies of a database: their defaults, what they accept and what they change.

use mcle_sdk::CloudError;
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

pub const LONG_TERM: &str = "long_term_retention_policy";
pub const SHORT_TERM: &str = "short_term_retention_policy";
const GEO: &str = "geo_backup_policy";
const ALERT: &str = "security_alert_policy";
pub const TDE: &str = "transparent_data_encryption";

/// `(record type, child path, default body)` of every policy a database is born with.
pub fn defaults(location: &Value) -> [(&'static str, &'static str, Value); 5] {
    [
        (
            LONG_TERM,
            "backupLongTermRetentionPolicies/default",
            json!({"properties": {"weeklyRetention": "PT0S", "monthlyRetention": "PT0S",
                "yearlyRetention": "PT0S", "weekOfYear": 0}}),
        ),
        (
            SHORT_TERM,
            "backupShortTermRetentionPolicies/default",
            json!({"properties": {"retentionDays": 7, "diffBackupIntervalInHours": 12}}),
        ),
        (
            GEO,
            "geoBackupPolicies/Default",
            json!({"location": location, "kind": null,
                "properties": {"state": "Enabled", "storageType": "Premium"}}),
        ),
        (
            ALERT,
            "securityAlertPolicies/Default",
            json!({"properties": {"state": "Disabled", "disabledAlerts": [""],
                "emailAddresses": [""], "emailAccountAdmins": false, "retentionDays": 0,
                "storageEndpoint": "", "creationTime": "0001-01-01T00:00:00Z"}}),
        ),
        (
            TDE,
            "transparentDataEncryption/Current",
            json!({"properties": {"state": "Enabled"}}),
        ),
    ]
}

pub fn is_policy(resource: &str) -> bool {
    [LONG_TERM, SHORT_TERM, GEO, ALERT, TDE].contains(&resource)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidParameterValue")
}

/// A retention period: `PT0S`, or a whole number of days, weeks, months or years.
fn period(v: &str) -> Option<(u32, char)> {
    if v.eq_ignore_ascii_case("PT0S") {
        return Some((0, 'D'));
    }
    let body = v.strip_prefix(['P', 'p'])?;
    let unit = body.chars().last()?.to_ascii_uppercase();
    if !"DWMY".contains(unit) {
        return None;
    }
    Some((body[..body.len() - 1].parse().ok()?, unit))
}

fn state(p: &Value) -> Result<(), CloudError> {
    match p["state"].as_str() {
        Some(s) if s.eq_ignore_ascii_case("Enabled") || s.eq_ignore_ascii_case("Disabled") => {
            Ok(())
        }
        _ => Err(invalid(
            "The property 'state' must be 'Enabled' or 'Disabled'.",
        )),
    }
}

/// `p` is the policy's properties as they would be stored; `sku` the database's SKU name.
pub fn validate(resource: &str, p: &Value, sku: &str) -> Result<(), CloudError> {
    match resource {
        SHORT_TERM => {
            let max = if sku.eq_ignore_ascii_case("Basic") {
                7
            } else {
                35
            };
            let days = p["retentionDays"].as_u64();
            if !days.is_some_and(|d| (1..=max).contains(&d)) {
                return Err(invalid(format!(
                    "The retention of backups must be between 1 and {max} days."
                )));
            }
            match p["diffBackupIntervalInHours"].as_u64() {
                Some(12 | 24) => Ok(()),
                _ => Err(invalid("'diffBackupIntervalInHours' must be 12 or 24.")),
            }
        }
        LONG_TERM => {
            let mut yearly = 0;
            for field in ["weeklyRetention", "monthlyRetention", "yearlyRetention"] {
                let (n, unit) = p[field].as_str().and_then(period).ok_or_else(|| {
                    invalid(format!(
                        "'{field}' must be an ISO 8601 duration such as P4W."
                    ))
                })?;
                let max = match unit {
                    'D' => 3650,
                    'W' => 520,
                    'M' => 120,
                    _ => 10,
                };
                if n > max {
                    return Err(invalid(format!("'{field}' cannot exceed ten years.")));
                }
                if field == "yearlyRetention" {
                    yearly = n;
                }
            }
            let week = p["weekOfYear"].as_u64().unwrap_or(0);
            if week > 52 || (yearly > 0 && week == 0) {
                return Err(invalid("'weekOfYear' must be between 1 and 52."));
            }
            Ok(())
        }
        ALERT => {
            state(p)?;
            const KINDS: [&str; 7] = [
                "",
                "Sql_Injection",
                "Sql_Injection_Vulnerability",
                "Access_Anomaly",
                "Data_Exfiltration",
                "Unsafe_Action",
                "Brute_Force",
            ];
            let unknown = p["disabledAlerts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .find(|a| !KINDS.iter().any(|k| k.eq_ignore_ascii_case(a)));
            if let Some(a) = unknown {
                return Err(invalid(format!(
                    "'{a}' is not an alert that can be disabled."
                )));
            }
            if p["retentionDays"].as_i64().is_some_and(|d| d < 0) {
                return Err(invalid("'retentionDays' cannot be negative."));
            }
            Ok(())
        }
        _ => state(p),
    }
}

/// The earliest point in time a database can be restored to.
pub fn earliest_restore(created: OffsetDateTime, now: OffsetDateTime, days: u64) -> String {
    let window = now.saturating_sub(Duration::days(days.min(3650) as i64));
    window.max(created).format(&Rfc3339).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods() {
        assert_eq!(period("PT0S"), Some((0, 'D')));
        assert_eq!(period("P4W"), Some((4, 'W')));
        assert_eq!(period("P1Y"), Some((1, 'Y')));
        assert_eq!(period("4 weeks"), None);
        assert_eq!(period("P"), None);
    }
}
