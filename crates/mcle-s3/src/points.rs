//! S3 access points and multi-region access points: S3 Control stores them, S3 serves requests
//! through them, and IAM judges those requests against their policies.

use mcle_sdk::{Host, SandboxId, Store};
use serde_json::Value;

#[derive(Clone)]
pub struct Points {
    /// Key `{account}/{region}/{name}`.
    pub access: Store<Value>,
    /// Key `{account}/{name}`.
    pub multi_region: Store<Value>,
}

/// An access point a request names in place of a bucket.
pub struct Via {
    pub bucket: String,
    /// The bucket's region.
    pub region: String,
    pub arn: String,
    pub multi_region: bool,
    /// The access point's record.
    pub record: Value,
}

fn text(v: &Value, field: &str) -> String {
    v[field].as_str().unwrap_or_default().to_string()
}

impl Points {
    pub fn new(host: &Host) -> Self {
        Points {
            access: Store::new(host.state.clone(), "aws-s3-access-points"),
            multi_region: Store::new(host.state.clone(), "aws-s3-multi-region-access-points"),
        }
    }

    fn via(record: Value) -> Via {
        Via {
            bucket: text(&record, "Bucket"),
            region: text(&record, "Region"),
            arn: text(&record, "Arn"),
            multi_region: false,
            record,
        }
    }

    /// A multi-region access point serves from its bucket in the caller's region, else its first.
    fn via_multi_region(record: Value, region: &str) -> Option<Via> {
        let regions = record["Regions"].as_array()?;
        let at = regions
            .iter()
            .find(|r| r["Region"] == region)
            .or_else(|| regions.first())?;
        Some(Via {
            bucket: text(at, "Bucket"),
            region: text(at, "Region"),
            arn: text(&record, "Arn"),
            multi_region: true,
            record,
        })
    }

    /// `name` as an access point ARN, an alias, or the `{name}-{account}` label of its host.
    pub fn resolve(&self, sb: &SandboxId, account: &str, region: &str, name: &str) -> Option<Via> {
        let mine = format!("{account}/");
        if let Some(arn) = name.strip_prefix("arn:") {
            let parts: Vec<&str> = arn.splitn(5, ':').collect();
            let [_, "s3", at, owner, resource] = parts[..] else {
                return None;
            };
            let point = resource.strip_prefix("accesspoint/")?;
            if at.is_empty() {
                let found = self.multi_region_by_alias(sb, owner, point)?;
                return Self::via_multi_region(found, region);
            }
            return self
                .access
                .get(sb, &format!("{owner}/{at}/{point}"))
                .map(Self::via);
        }
        if name.ends_with("-s3alias") {
            let all = self.access.list(sb, &mine);
            return all
                .into_iter()
                .find(|(_, r)| r["Alias"] == name)
                .map(|(_, r)| Self::via(r));
        }
        if name.ends_with(".mrap") {
            let found = self.multi_region_by_alias(sb, account, name)?;
            return Self::via_multi_region(found, region);
        }
        let point = name.strip_suffix(account)?.strip_suffix('-')?;
        self.access
            .get(sb, &format!("{account}/{region}/{point}"))
            .map(Self::via)
    }

    fn multi_region_by_alias(&self, sb: &SandboxId, account: &str, alias: &str) -> Option<Value> {
        self.multi_region
            .list(sb, &format!("{account}/"))
            .into_iter()
            .find(|(_, r)| r["Alias"] == alias)
            .map(|(_, r)| r)
    }
}

fn values(v: &Value) -> Vec<&str> {
    match v {
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        v => v.as_str().into_iter().collect(),
    }
}

fn narrows(operator: &str, key: &str, value: &Value) -> bool {
    const KEYS: [&str; 12] = [
        "aws:sourcearn",
        "aws:sourceaccount",
        "aws:sourceowner",
        "aws:sourcevpc",
        "aws:sourcevpce",
        "aws:sourceip",
        "aws:userid",
        "aws:principalarn",
        "aws:principalaccount",
        "aws:principalorgid",
        "s3:dataaccesspointarn",
        "s3:dataaccesspointaccount",
    ];
    let key = key.to_ascii_lowercase();
    let values = values(value);
    KEYS.contains(&key.as_str())
        && !operator.contains("Not")
        && !operator.ends_with("IfExists")
        && !values.is_empty()
        && values
            .iter()
            .all(|v| !v.contains(['*', '?']) && !v.ends_with("/0"))
}

/// Whether the policy grants to everyone: an `Allow` to `*` that no condition narrows to fixed
/// values.
pub fn is_public(policy: &str) -> bool {
    let Ok(doc) = serde_json::from_str::<Value>(policy) else {
        return false;
    };
    let statements = match &doc["Statement"] {
        Value::Array(a) => a.iter().collect(),
        v => vec![v],
    };
    statements.into_iter().any(|s| {
        let principal = &s["Principal"];
        let everyone = values(principal).contains(&"*") || values(&principal["AWS"]).contains(&"*");
        s["Effect"] == "Allow"
            && everyone
            && !s["Condition"]
                .as_object()
                .into_iter()
                .flatten()
                .any(|(operator, keys)| {
                    keys.as_object()
                        .into_iter()
                        .flatten()
                        .any(|(k, v)| narrows(operator, k, v))
                })
    })
}

#[cfg(test)]
mod tests {
    use super::is_public;

    #[test]
    fn public_policies() {
        let open = r#"{"Statement":[{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"*"}]}"#;
        assert!(is_public(open));
        let narrowed = r#"{"Statement":{"Effect":"Allow","Principal":{"AWS":"*"},"Condition":{"StringEquals":{"aws:SourceVpc":"vpc-1"}}}}"#;
        assert!(!is_public(narrowed));
        let wild = r#"{"Statement":{"Effect":"Allow","Principal":"*","Condition":{"IpAddress":{"aws:SourceIp":"0.0.0.0/0"}}}}"#;
        assert!(is_public(wild));
        assert!(!is_public(
            r#"{"Statement":{"Effect":"Deny","Principal":"*"}}"#
        ));
    }
}
