//! S3 lifecycle configurations (`Expiration`, `NoncurrentVersionExpiration`,
//! `AbortIncompleteMultipartUpload`) applied on the object engine. Transitions change nothing,
//! since every storage class is the same store here.

use crate::Change;
use mcle_engine_object::{Candidate, ObjectEngine, Version, Versioning};
use mcle_sdk::SandboxId;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime, Time};

fn list(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        v => vec![v],
    }
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn int(v: &Value) -> Option<i64> {
    text(v).and_then(|s| s.trim().parse().ok())
}

/// S3 counts days from `t` and rounds up to the next midnight UTC.
fn after_days(t: OffsetDateTime, days: i64) -> OffsetDateTime {
    let due = t + Duration::days(days);
    if due.time() == Time::MIDNIGHT {
        due
    } else {
        due.replace_time(Time::MIDNIGHT) + Duration::days(1)
    }
}

struct Filter {
    prefix: String,
    tags: Vec<(String, String)>,
    larger: Option<u64>,
    smaller: Option<u64>,
}

impl Filter {
    fn of(rule: &Value) -> Filter {
        let f = &rule["Filter"];
        let and = &f["And"];
        let scope = if and.is_object() { and } else { f };
        let tags = list(&scope["Tag"])
            .into_iter()
            .map(|t| {
                (
                    text(&t["Key"]).unwrap_or_default(),
                    text(&t["Value"]).unwrap_or_default(),
                )
            })
            .collect();
        Filter {
            prefix: text(&scope["Prefix"])
                .or_else(|| text(&rule["Prefix"]))
                .unwrap_or_default(),
            tags,
            larger: int(&scope["ObjectSizeGreaterThan"]).map(|n| n.max(0) as u64),
            smaller: int(&scope["ObjectSizeLessThan"]).map(|n| n.max(0) as u64),
        }
    }

    fn matches(&self, key: &str, v: &Version) -> bool {
        let tags = v.meta["Tags"].as_array();
        key.starts_with(&self.prefix)
            && self.tags.iter().all(|(k, val)| {
                tags.into_iter()
                    .flatten()
                    .any(|t| t["Key"] == k.as_str() && t["Value"] == val.as_str())
            })
            && (v.delete_marker || self.larger.is_none_or(|n| v.size() > n))
            && (v.delete_marker || self.smaller.is_none_or(|n| v.size() < n))
    }
}

fn rules(config: &Value) -> Vec<&Value> {
    let root = config.get("LifecycleConfiguration").unwrap_or(config);
    list(
        root.get("Rule")
            .or_else(|| root.get("Rules"))
            .unwrap_or(&Value::Null),
    )
    .into_iter()
    .filter(|r| r["Status"] == "Enabled")
    .collect()
}

fn expires(rule: &Value, c: &Candidate) -> bool {
    if !Filter::of(rule).matches(c.key, c.version) {
        return false;
    }
    let exp = &rule["Expiration"];
    if c.current && !c.version.delete_marker {
        if let Some(d) = int(&exp["Days"]) {
            return c.now >= after_days(c.version.modified, d);
        }
        return text(&exp["Date"])
            .and_then(|d| OffsetDateTime::parse(&d, &Rfc3339).ok())
            .is_some_and(|d| c.now >= d);
    }
    if c.lone_marker {
        return text(&exp["ExpiredObjectDeleteMarker"]).as_deref() == Some("true");
    }
    let nc = &rule["NoncurrentVersionExpiration"];
    let (Some(days), Some(since)) = (int(&nc["NoncurrentDays"]), c.noncurrent_since) else {
        return false;
    };
    let keep = int(&nc["NewerNoncurrentVersions"]).unwrap_or(0).max(0) as usize;
    !c.current && c.now >= after_days(since, days) && c.newer > keep
}

/// Applies the enabled rules of a bucket's lifecycle configuration, returning the changes.
pub fn sweep(
    engine: &ObjectEngine,
    sb: &SandboxId,
    bucket: &str,
    versioning: Versioning,
    config: &Value,
) -> Vec<Change> {
    let rules = rules(config);
    if rules.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Change> = engine
        .expire(sb, bucket, versioning, |c| {
            (c.current || !crate::protect::locked(c.version, c.now, false))
                && rules.iter().any(|r| expires(r, c))
        })
        .unwrap_or_default()
        .into_iter()
        .map(|e| Change {
            event: if e.current && e.delete_marker {
                "LifecycleExpiration:DeleteMarkerCreated"
            } else {
                "LifecycleExpiration:Delete"
            },
            key: e.key,
            version: e.version,
            size: None,
            etag: None,
        })
        .collect();
    let aborts: Vec<(String, i64)> = rules
        .iter()
        .filter_map(|r| {
            let days = int(&r["AbortIncompleteMultipartUpload"]["DaysAfterInitiation"])?;
            Some((Filter::of(r).prefix, days))
        })
        .collect();
    if !aborts.is_empty() {
        engine.expire_uploads(sb, bucket, |u, now| {
            aborts
                .iter()
                .any(|(p, d)| u.key.starts_with(p.as_str()) && now >= after_days(u.initiated, *d))
        });
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn days_round_to_midnight() {
        assert_eq!(
            after_days(datetime!(2026-01-01 10:30 UTC), 1),
            datetime!(2026-01-03 00:00 UTC)
        );
        assert_eq!(
            after_days(datetime!(2026-01-01 00:00 UTC), 1),
            datetime!(2026-01-02 00:00 UTC)
        );
    }

    #[test]
    fn filters() {
        let rule = serde_json::json!({"Filter": {"And": {"Prefix": "logs/", "Tag": [{"Key": "t", "Value": "1"}], "ObjectSizeGreaterThan": "2"}}});
        let f = Filter::of(&rule);
        let v = |tags: Value, data: &str| Version {
            id: "null".into(),
            delete_marker: false,
            etag: String::new(),
            data: data.as_bytes().to_vec(),
            modified: OffsetDateTime::UNIX_EPOCH,
            parts: Vec::new(),
            meta: serde_json::json!({ "Tags": tags }),
        };
        let tagged = serde_json::json!([{"Key": "t", "Value": "1"}]);
        assert!(f.matches("logs/a", &v(tagged.clone(), "abc")));
        assert!(!f.matches("logs/a", &v(tagged.clone(), "ab")));
        assert!(!f.matches("other", &v(tagged, "abc")));
        assert!(!f.matches("logs/a", &v(serde_json::json!([]), "abc")));
    }
}
