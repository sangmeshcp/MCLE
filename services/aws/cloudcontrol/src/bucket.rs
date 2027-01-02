//! S3 buckets, whose settings each have an operation of their own.

use crate::call::{items, optional, Api};
use crate::types::Found;
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

async fn setting(api: &Api, op: &str, name: &str, root: &str) -> Result<Option<Value>, CloudError> {
    let got = optional(api.rest("s3", op, &[("Bucket", name)], &[]).await)?;
    Ok(got.map(|v| match v.get(root) {
        Some(inner) => inner.clone(),
        None => v,
    }))
}

/// `v` under the names CloudFormation gives it, or `None` when it says something more.
fn renamed(v: &Value, names: &[(&str, &str)]) -> Option<Map<String, Value>> {
    v.as_object()?
        .iter()
        .map(|(k, v)| {
            let (_, to) = names.iter().find(|(from, _)| from == k)?;
            Some((to.to_string(), v.clone()))
        })
        .collect()
}

fn flag(v: &Value) -> Value {
    json!(v.as_bool().unwrap_or_else(|| v.as_str() == Some("true")))
}

fn number(v: &Value) -> Value {
    match v.as_str().and_then(|s| s.parse::<i64>().ok()) {
        Some(n) => json!(n),
        None => v.clone(),
    }
}

fn encryption(v: &Value) -> Option<Value> {
    let rules: Vec<Value> = items(&v["Rules"])
        .into_iter()
        .chain(items(&v["Rule"]))
        .map(|r| {
            let mut out = Map::new();
            if let Some(d) = r.get("ApplyServerSideEncryptionByDefault") {
                let d = renamed(
                    d,
                    &[
                        ("SSEAlgorithm", "SSEAlgorithm"),
                        ("KMSMasterKeyID", "KMSMasterKeyID"),
                    ],
                )?;
                out.insert("ServerSideEncryptionByDefault".into(), Value::Object(d));
            }
            if let Some(b) = r.get("BucketKeyEnabled") {
                out.insert("BucketKeyEnabled".into(), flag(b));
            }
            Some(Value::Object(out))
        })
        .collect::<Option<_>>()?;
    (!rules.is_empty()).then(|| json!({"ServerSideEncryptionConfiguration": rules}))
}

fn cors(v: &Value) -> Option<Value> {
    let rules: Vec<Value> = items(&v["CORSRules"])
        .into_iter()
        .chain(items(&v["CORSRule"]))
        .map(|r| {
            let mut out = renamed(
                &r,
                &[
                    ("ID", "Id"),
                    ("AllowedHeader", "AllowedHeaders"),
                    ("AllowedHeaders", "AllowedHeaders"),
                    ("AllowedMethod", "AllowedMethods"),
                    ("AllowedMethods", "AllowedMethods"),
                    ("AllowedOrigin", "AllowedOrigins"),
                    ("AllowedOrigins", "AllowedOrigins"),
                    ("ExposeHeader", "ExposedHeaders"),
                    ("ExposeHeaders", "ExposedHeaders"),
                    ("MaxAgeSeconds", "MaxAge"),
                ],
            )?;
            for (k, v) in &mut out {
                match k.as_str() {
                    "MaxAge" => *v = number(v),
                    "Id" => {}
                    _ => *v = Value::Array(items(v)),
                }
            }
            Some(Value::Object(out))
        })
        .collect::<Option<_>>()?;
    (!rules.is_empty()).then(|| json!({"CorsRules": rules}))
}

/// Rules with transitions or tag filters have no place in the schema.
fn lifecycle(v: &Value) -> Option<Value> {
    let rules: Vec<Value> = items(&v["Rules"])
        .into_iter()
        .chain(items(&v["Rule"]))
        .map(|r| {
            let mut out = Map::new();
            for (k, value) in r.as_object()? {
                match k.as_str() {
                    "ID" => drop(out.insert("Id".into(), value.clone())),
                    "Status" => drop(out.insert("Status".into(), value.clone())),
                    "Prefix" => drop(out.insert("Prefix".into(), value.clone())),
                    "Filter" => {
                        let filter = value.as_object();
                        if filter.is_some_and(|f| f.keys().any(|k| k != "Prefix")) {
                            return None;
                        }
                        if let Some(p) = value["Prefix"].as_str().filter(|p| !p.is_empty()) {
                            out.insert("Prefix".into(), json!(p));
                        }
                    }
                    "Expiration" => {
                        let e = renamed(
                            value,
                            &[
                                ("Days", "ExpirationInDays"),
                                ("ExpiredObjectDeleteMarker", "ExpiredObjectDeleteMarker"),
                            ],
                        )?;
                        for (k, v) in e {
                            let v = match k.as_str() {
                                "ExpirationInDays" => number(&v),
                                _ => flag(&v),
                            };
                            out.insert(k, v);
                        }
                    }
                    "NoncurrentVersionExpiration" => {
                        let mut n = renamed(value, &[("NoncurrentDays", "NoncurrentDays")])?;
                        n.values_mut().for_each(|v| *v = number(v));
                        out.insert(k.clone(), Value::Object(n));
                    }
                    "AbortIncompleteMultipartUpload" => {
                        let mut n =
                            renamed(value, &[("DaysAfterInitiation", "DaysAfterInitiation")])?;
                        n.values_mut().for_each(|v| *v = number(v));
                        out.insert(k.clone(), Value::Object(n));
                    }
                    _ => return None,
                }
            }
            Some(Value::Object(out))
        })
        .collect::<Option<_>>()?;
    (!rules.is_empty()).then(|| json!({"Rules": rules}))
}

fn notification(v: &Value) -> Option<Value> {
    let mut out = Map::new();
    for (member, target, sent) in [
        ("LambdaConfigurations", "Function", "CloudFunction"),
        ("QueueConfigurations", "Queue", "Queue"),
        ("TopicConfigurations", "Topic", "Topic"),
    ] {
        let mut entries = Vec::new();
        for element in [
            "CloudFunctionConfiguration",
            "LambdaFunctionConfigurations",
            "QueueConfiguration",
            "QueueConfigurations",
            "TopicConfiguration",
            "TopicConfigurations",
        ] {
            let ours = element.starts_with(match target {
                "Function" => "CloudFunction",
                other => other,
            }) || (target == "Function" && element.starts_with("Lambda"));
            if !ours {
                continue;
            }
            for c in items(&v[element]) {
                let arn = [sent, "LambdaFunctionArn", "QueueArn", "TopicArn"]
                    .iter()
                    .find_map(|k| c.get(*k))?;
                let events: Vec<Value> = items(&c["Event"])
                    .into_iter()
                    .chain(items(&c["Events"]))
                    .collect();
                let rules = items(&c["Filter"]["S3Key"]["FilterRule"])
                    .into_iter()
                    .chain(items(&c["Filter"]["Key"]["FilterRules"]))
                    .collect::<Vec<_>>();
                for event in events {
                    let mut entry = json!({"Event": event, (target): arn});
                    if !rules.is_empty() {
                        entry["Filter"] = json!({"S3Key": {"Rules": rules}});
                    }
                    entries.push(entry);
                }
            }
        }
        if !entries.is_empty() {
            out.insert(member.into(), Value::Array(entries));
        }
    }
    (!out.is_empty() && v.get("EventBridgeConfiguration").is_none()).then_some(Value::Object(out))
}

pub(crate) async fn read(api: &Api, name: &str) -> Result<Found, CloudError> {
    api.rest("s3", "HeadBucket", &[("Bucket", name)], &[])
        .await?;
    let mut f = Found {
        physical: mcle_engine_stack::Physical {
            id: name.to_string(),
            ..Default::default()
        },
        properties: Map::new(),
        read_only: Map::new(),
    };
    f.properties.insert("BucketName".into(), json!(name));
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(v) = value {
            f.properties.insert(key.into(), v);
        }
    };
    let versioning = setting(api, "GetBucketVersioning", name, "VersioningConfiguration").await?;
    put(
        "VersioningConfiguration",
        versioning
            .and_then(|v| v["Status"].as_str().map(str::to_string))
            .map(|s| json!({"Status": s})),
    );
    let encrypted = setting(
        api,
        "GetBucketEncryption",
        name,
        "ServerSideEncryptionConfiguration",
    )
    .await?;
    put("BucketEncryption", encrypted.as_ref().and_then(encryption));
    let block = setting(
        api,
        "GetPublicAccessBlock",
        name,
        "PublicAccessBlockConfiguration",
    )
    .await?;
    put(
        "PublicAccessBlockConfiguration",
        block.and_then(|b| {
            let o = b.as_object()?;
            (!o.is_empty())
                .then(|| Value::Object(o.iter().map(|(k, v)| (k.clone(), flag(v))).collect()))
        }),
    );
    let ownership = setting(api, "GetBucketOwnershipControls", name, "OwnershipControls").await?;
    put(
        "OwnershipControls",
        ownership.and_then(|o| {
            let rules: Vec<Value> = items(&o["Rules"])
                .into_iter()
                .chain(items(&o["Rule"]))
                .collect();
            (!rules.is_empty()).then(|| json!({"Rules": rules}))
        }),
    );
    let rules = setting(api, "GetBucketCors", name, "CORSConfiguration").await?;
    put("CorsConfiguration", rules.as_ref().and_then(cors));
    let rules = setting(
        api,
        "GetBucketLifecycleConfiguration",
        name,
        "LifecycleConfiguration",
    )
    .await?;
    put("LifecycleConfiguration", rules.as_ref().and_then(lifecycle));
    let events = setting(
        api,
        "GetBucketNotificationConfiguration",
        name,
        "NotificationConfiguration",
    )
    .await?;
    put(
        "NotificationConfiguration",
        events.as_ref().and_then(notification),
    );
    let tags = setting(api, "GetBucketTagging", name, "Tagging").await?;
    put(
        "Tags",
        tags.and_then(|t| {
            let set = &t["TagSet"];
            let list: Vec<Value> = match set.get("Tag") {
                Some(tag) => items(tag),
                None => items(set),
            };
            let list: Vec<Value> = list
                .into_iter()
                .filter(|t| !t["Key"].as_str().unwrap_or_default().starts_with("aws:"))
                .collect();
            (!list.is_empty()).then_some(Value::Array(list))
        }),
    );
    for (key, value) in [
        ("Arn", format!("arn:aws:s3:::{name}")),
        ("DomainName", format!("{name}.s3.amazonaws.com")),
        (
            "RegionalDomainName",
            format!("{name}.s3.{}.amazonaws.com", api.region),
        ),
        (
            "DualStackDomainName",
            format!("{name}.s3.dualstack.{}.amazonaws.com", api.region),
        ),
    ] {
        f.read_only.insert(key.into(), json!(value));
    }
    Ok(f)
}
