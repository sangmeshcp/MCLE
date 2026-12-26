//! `google.storage.v2` messages (proto3 JSON) to and from the JSON API's resources.

use base64::Engine as _;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg)
}

pub(crate) fn unsupported(what: &str) -> CloudError {
    CloudError::not_implemented("storage", what)
}

/// Refuses the request options MCLE would otherwise ignore.
pub(crate) fn refuse(message: &Value, fields: &[&str]) -> Result<(), CloudError> {
    for f in fields {
        let set = match &message[*f] {
            Value::Null | Value::Bool(false) => false,
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            _ => true,
        };
        if set {
            return Err(unsupported(&format!("the gRPC request option `{f}`")));
        }
    }
    Ok(())
}

/// The string field `name`, empty when unset.
pub(crate) fn text<'a>(message: &'a Value, name: &str) -> &'a str {
    message[name].as_str().unwrap_or_default()
}

/// proto3 JSON writes `int64` as a string.
pub(crate) fn number(v: &Value) -> Result<i64, CloudError> {
    match v {
        Value::Null => Ok(0),
        v => v
            .as_i64()
            .or_else(|| v.as_str()?.parse().ok())
            .ok_or_else(|| invalid("a number is malformed")),
    }
}

/// `projects/_/buckets/{bucket}`.
pub(crate) fn bucket_name(resource: &str) -> Result<&str, CloudError> {
    resource
        .strip_prefix("projects/_/buckets/")
        .filter(|b| !b.is_empty() && !b.contains('/'))
        .ok_or_else(|| {
            invalid(format!(
                "`{resource}` is not a bucket name (projects/_/buckets/{{bucket}})"
            ))
        })
}

/// `projects/{project}`, or `None` for `projects/_`.
pub(crate) fn project(parent: &str) -> Result<Option<&str>, CloudError> {
    let p = parent
        .strip_prefix("projects/")
        .filter(|p| !p.is_empty() && !p.contains('/'))
        .ok_or_else(|| {
            invalid(format!(
                "`{parent}` is not a project (projects/{{project}})"
            ))
        })?;
    Ok((p != "_").then_some(p))
}

/// The request's preconditions that are set, as query parameters. `names` pairs a proto field
/// with its JSON API parameter.
pub(crate) fn conditions(
    message: &Value,
    names: &[(&str, &str)],
) -> Result<Vec<(String, String)>, CloudError> {
    names
        .iter()
        .filter(|(field, _)| !message[*field].is_null())
        .map(|(field, query)| Ok((query.to_string(), number(&message[*field])?.to_string())))
        .collect()
}

pub(crate) const PRECONDITIONS: [(&str, &str); 4] = [
    ("ifGenerationMatch", "ifGenerationMatch"),
    ("ifGenerationNotMatch", "ifGenerationNotMatch"),
    ("ifMetagenerationMatch", "ifMetagenerationMatch"),
    ("ifMetagenerationNotMatch", "ifMetagenerationNotMatch"),
];

/// Copies `from[a]` to `to[b]` when present.
fn carry(to: &mut Map<String, Value>, from: &Value, pairs: &[(&str, &str)]) {
    for (a, b) in pairs {
        if let Some(v) = from.get(*a).filter(|v| !v.is_null()) {
            to.insert((*b).to_string(), v.clone());
        }
    }
}

/// The paths of a `FieldMask`, or `None` for every field.
fn mask(message: &Value, field: &str) -> Option<Vec<String>> {
    let paths: Vec<String> = message[field]
        .as_str()?
        .split(',')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    (!paths.is_empty() && !paths.iter().any(|p| p == "*")).then_some(paths)
}

/// Keeps the fields of `resource` that `read_mask` names.
pub(crate) fn pruned(mut resource: Value, request: &Value) -> Value {
    if let (Some(paths), Some(o)) = (mask(request, "readMask"), resource.as_object_mut()) {
        let kept: Vec<&str> = paths.iter().filter_map(|p| p.split('.').next()).collect();
        o.retain(|k, _| kept.contains(&k.as_str()));
    }
    resource
}

/// The JSON API's `crc32c` (base64 of the big-endian bytes) as the proto's `fixed32`.
pub(crate) fn crc_number(encoded: &str) -> Option<u32> {
    let bytes: [u8; 4] = B64.decode(encoded).ok()?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

pub(crate) fn object_to_proto(o: &Value) -> Value {
    let mut out = Map::new();
    out.insert(
        "bucket".into(),
        json!(format!("projects/_/buckets/{}", text(o, "bucket"))),
    );
    carry(
        &mut out,
        o,
        &[
            ("name", "name"),
            ("etag", "etag"),
            ("generation", "generation"),
            ("metageneration", "metageneration"),
            ("storageClass", "storageClass"),
            ("size", "size"),
            ("contentEncoding", "contentEncoding"),
            ("contentDisposition", "contentDisposition"),
            ("cacheControl", "cacheControl"),
            ("contentLanguage", "contentLanguage"),
            ("contentType", "contentType"),
            ("componentCount", "componentCount"),
            ("metadata", "metadata"),
            ("customTime", "customTime"),
            ("temporaryHold", "temporaryHold"),
            ("eventBasedHold", "eventBasedHold"),
            ("timeCreated", "createTime"),
            ("timeCreated", "finalizeTime"),
            ("updated", "updateTime"),
            ("timeDeleted", "deleteTime"),
            ("timeStorageClassUpdated", "updateStorageClassTime"),
        ],
    );
    let mut checksums = Map::new();
    if let Some(c) = o["crc32c"].as_str().and_then(crc_number) {
        checksums.insert("crc32c".into(), json!(c));
    }
    carry(&mut checksums, o, &[("md5Hash", "md5Hash")]);
    out.insert("checksums".into(), Value::Object(checksums));
    Value::Object(out)
}

/// The settable metadata of an `Object` message, under the JSON API's names.
const OBJECT_SETTABLE: [&str; 10] = crate::objects::OBJECT_FIELDS;

pub(crate) fn object_from_proto(o: &Value) -> Result<Map<String, Value>, CloudError> {
    refuse(
        o,
        &[
            "acl",
            "kmsKey",
            "retention",
            "contexts",
            "customerEncryption",
        ],
    )?;
    let mut out = Map::new();
    for f in OBJECT_SETTABLE {
        if let Some(v) = o.get(f).filter(|v| !v.is_null()) {
            out.insert(f.to_string(), v.clone());
        }
    }
    Ok(out)
}

/// An `UpdateObject` as a JSON API patch of the object now holding `current_metadata`.
pub(crate) fn object_patch(request: &Value, current_metadata: &Value) -> Result<Value, CloudError> {
    let object = &request["object"];
    let paths: Vec<String> = text(request, "updateMask")
        .split(',')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    if paths.is_empty() {
        return Err(invalid("update_mask is required"));
    }
    let paths = match paths.iter().any(|p| p == "*") {
        true => OBJECT_SETTABLE
            .iter()
            .filter(|f| **f != "storageClass")
            .map(|f| f.to_string())
            .collect(),
        false => paths,
    };
    let mut patch = Map::new();
    let mut metadata = Map::new();
    for path in &paths {
        let (field, key) = path
            .split_once('.')
            .map_or((path.as_str(), None), |(f, k)| (f, Some(k)));
        match (field, key) {
            ("metadata", Some(key)) => {
                metadata.insert(key.into(), object["metadata"][key].clone());
            }
            ("metadata", None) => {
                for k in current_metadata.as_object().into_iter().flat_map(Map::keys) {
                    metadata.insert(k.clone(), Value::Null);
                }
                for (k, v) in object["metadata"].as_object().into_iter().flatten() {
                    metadata.insert(k.clone(), v.clone());
                }
            }
            (f, None) if f != "storageClass" && OBJECT_SETTABLE.contains(&f) => {
                let unset = match f {
                    "temporaryHold" | "eventBasedHold" => json!(false),
                    _ => Value::Null,
                };
                let value = object.get(f).filter(|v| !v.is_null()).cloned();
                patch.insert(f.into(), value.unwrap_or(unset));
            }
            _ => return Err(unsupported(&format!("updating `{path}` over gRPC"))),
        }
    }
    if !metadata.is_empty() {
        patch.insert("metadata".into(), Value::Object(metadata));
    }
    Ok(Value::Object(patch))
}

/// A lifecycle condition's fields, proto name and JSON API name.
const CONDITIONS: [(&str, &str); 11] = [
    ("ageDays", "age"),
    ("createdBefore", "createdBefore"),
    ("isLive", "isLive"),
    ("numNewerVersions", "numNewerVersions"),
    ("matchesStorageClass", "matchesStorageClass"),
    ("daysSinceCustomTime", "daysSinceCustomTime"),
    ("customTimeBefore", "customTimeBefore"),
    ("daysSinceNoncurrentTime", "daysSinceNoncurrentTime"),
    ("noncurrentTimeBefore", "noncurrentTimeBefore"),
    ("matchesPrefix", "matchesPrefix"),
    ("matchesSuffix", "matchesSuffix"),
];

fn is_date(field: &str) -> bool {
    field.ends_with("Before")
}

fn lifecycle_to_proto(l: &Value) -> Value {
    let rules: Vec<Value> = l["rule"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let mut condition = Map::new();
            for (proto, json_name) in CONDITIONS {
                let Some(v) = r["condition"].get(json_name) else {
                    continue;
                };
                let v = match v.as_str().filter(|_| is_date(proto)) {
                    Some(d) => {
                        let mut p = d.split('-').map(|n| n.parse::<i32>().unwrap_or(0));
                        json!({"year": p.next(), "month": p.next(), "day": p.next()})
                    }
                    None => v.clone(),
                };
                condition.insert(proto.into(), v);
            }
            json!({"action": r["action"], "condition": condition})
        })
        .collect();
    json!({ "rule": rules })
}

fn lifecycle_from_proto(l: &Value) -> Value {
    let rules: Vec<Value> = l["rule"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let mut condition = Map::new();
            for (proto, json_name) in CONDITIONS {
                let Some(v) = r["condition"].get(proto) else {
                    continue;
                };
                let v = match is_date(proto) {
                    true => {
                        let n = |k: &str| v[k].as_i64().unwrap_or(0);
                        json!(format!(
                            "{:04}-{:02}-{:02}",
                            n("year"),
                            n("month"),
                            n("day")
                        ))
                    }
                    false => v.clone(),
                };
                condition.insert(json_name.into(), v);
            }
            json!({"action": r["action"], "condition": condition})
        })
        .collect();
    json!({ "rule": rules })
}

/// Bucket fields both forms write alike.
const BUCKET_SAME: [&str; 11] = [
    "location",
    "storageClass",
    "rpo",
    "cors",
    "labels",
    "website",
    "versioning",
    "logging",
    "billing",
    "autoclass",
    "defaultEventBasedHold",
];

pub(crate) fn bucket_to_proto(b: &Value) -> Value {
    let name = text(b, "name");
    let mut out = Map::new();
    out.insert("name".into(), json!(format!("projects/_/buckets/{name}")));
    out.insert("bucketId".into(), json!(name));
    out.insert(
        "project".into(),
        json!(format!("projects/{}", text(b, "projectNumber"))),
    );
    for f in BUCKET_SAME {
        carry(&mut out, b, &[(f, f)]);
    }
    carry(
        &mut out,
        b,
        &[
            ("etag", "etag"),
            ("metageneration", "metageneration"),
            ("locationType", "locationType"),
            ("timeCreated", "createTime"),
            ("updated", "updateTime"),
            ("hierarchicalNamespace", "hierarchicalNamespace"),
            ("customPlacementConfig", "customPlacementConfig"),
        ],
    );
    if let Some(l) = b.get("lifecycle") {
        out.insert("lifecycle".into(), lifecycle_to_proto(l));
    }
    if let Some(k) = b.pointer("/encryption/defaultKmsKeyName") {
        out.insert("encryption".into(), json!({ "defaultKmsKey": k }));
    }
    if let Some(i) = b.get("iamConfiguration") {
        let mut uniform = Map::new();
        carry(
            &mut uniform,
            &i["uniformBucketLevelAccess"],
            &[("enabled", "enabled"), ("lockedTime", "lockTime")],
        );
        let mut config = Map::new();
        config.insert("uniformBucketLevelAccess".into(), Value::Object(uniform));
        carry(
            &mut config,
            i,
            &[("publicAccessPrevention", "publicAccessPrevention")],
        );
        out.insert("iamConfig".into(), Value::Object(config));
    }
    let seconds = |v: &Value| number(v).ok().map(|s| format!("{s}s"));
    for (from, to, duration) in [
        (
            "softDeletePolicy",
            "softDeletePolicy",
            "retentionDurationSeconds",
        ),
        ("retentionPolicy", "retentionPolicy", "retentionPeriod"),
    ] {
        if let Some(p) = b.get(from) {
            let mut policy = Map::new();
            carry(
                &mut policy,
                p,
                &[("effectiveTime", "effectiveTime"), ("isLocked", "isLocked")],
            );
            if let Some(d) = p.get(duration).and_then(seconds) {
                policy.insert("retentionDuration".into(), json!(d));
            }
            out.insert(to.into(), Value::Object(policy));
        }
    }
    Value::Object(out)
}

/// The JSON API field and value that proto field `field` of `bucket` sets; `null` clears it.
fn bucket_field(bucket: &Value, field: &str) -> Result<(&'static str, Value), CloudError> {
    let v = &bucket[field];
    if let Some(same) = BUCKET_SAME.iter().find(|f| **f == field) {
        return Ok((*same, v.clone()));
    }
    let seconds = |d: &Value| {
        d.as_str()
            .and_then(|d| d.strip_suffix('s'))
            .and_then(|d| d.split('.').next())
            .map(str::to_string)
    };
    let mut out = Map::new();
    Ok(match field {
        "lifecycle" => (
            "lifecycle",
            match v.is_null() {
                true => Value::Null,
                false => lifecycle_from_proto(v),
            },
        ),
        "encryption" => {
            refuse(
                v,
                &[
                    "googleManagedEncryptionEnforcementConfig",
                    "customerManagedEncryptionEnforcementConfig",
                    "customerSuppliedEncryptionEnforcementConfig",
                ],
            )?;
            (
                "encryption",
                match v["defaultKmsKey"].as_str() {
                    Some(k) => json!({ "defaultKmsKeyName": k }),
                    None => Value::Null,
                },
            )
        }
        "iamConfig" => {
            let ubla = json!({"enabled": v["uniformBucketLevelAccess"]["enabled"] == json!(true)});
            out.insert("uniformBucketLevelAccess".into(), ubla.clone());
            out.insert("bucketPolicyOnly".into(), ubla);
            out.insert(
                "publicAccessPrevention".into(),
                json!(v["publicAccessPrevention"].as_str().unwrap_or("inherited")),
            );
            ("iamConfiguration", Value::Object(out))
        }
        "softDeletePolicy" | "retentionPolicy" => {
            let (name, duration) = match field {
                "softDeletePolicy" => ("softDeletePolicy", "retentionDurationSeconds"),
                _ => ("retentionPolicy", "retentionPeriod"),
            };
            if let Some(d) = seconds(&v["retentionDuration"]) {
                out.insert(duration.into(), json!(d));
            }
            let value = match v.is_null() {
                true => Value::Null,
                false => Value::Object(out),
            };
            (name, value)
        }
        "hierarchicalNamespace" => ("hierarchicalNamespace", v.clone()),
        "customPlacementConfig" => ("customPlacementConfig", v.clone()),
        other => return Err(unsupported(&format!("the bucket field `{other}`"))),
    })
}

/// The JSON API body of a new bucket.
pub(crate) fn bucket_from_proto(bucket: &Value) -> Result<Map<String, Value>, CloudError> {
    // Output-only fields are ignored, as any Google API ignores them.
    const OUTPUT: [&str; 9] = [
        "name",
        "bucketId",
        "etag",
        "project",
        "metageneration",
        "locationType",
        "createTime",
        "updateTime",
        "satisfiesPzs",
    ];
    let mut out = Map::new();
    for field in bucket.as_object().into_iter().flat_map(Map::keys) {
        if OUTPUT.contains(&field.as_str()) {
            continue;
        }
        let (name, value) = bucket_field(bucket, field)?;
        out.insert(name.into(), value);
    }
    Ok(out)
}

/// An `UpdateBucket` as a JSON API patch of a bucket now holding `current_labels`.
pub(crate) fn bucket_patch(request: &Value, current_labels: &Value) -> Result<Value, CloudError> {
    let bucket = &request["bucket"];
    let paths = text(request, "updateMask");
    if paths.is_empty() {
        return Err(invalid("update_mask is required"));
    }
    let mut fields: Vec<&str> = paths
        .split(',')
        .filter_map(|p| p.split('.').next())
        .filter(|p| !p.is_empty())
        .collect();
    fields.dedup();
    if fields.contains(&"*") {
        fields = bucket
            .as_object()
            .into_iter()
            .flat_map(Map::keys)
            .map(String::as_str)
            .collect();
        fields.retain(|f| {
            !matches!(
                *f,
                "name" | "bucketId" | "etag" | "project" | "location" | "metageneration"
            )
        });
    }
    let mut patch = Map::new();
    for field in fields {
        if matches!(
            field,
            "location" | "hierarchicalNamespace" | "customPlacementConfig"
        ) {
            return Err(invalid(format!("`{field}` cannot be changed")));
        }
        let (name, mut value) = bucket_field(bucket, field)?;
        if name == "labels" {
            let mut labels = Map::new();
            for k in current_labels.as_object().into_iter().flat_map(Map::keys) {
                labels.insert(k.clone(), Value::Null);
            }
            for (k, v) in value.as_object().into_iter().flatten() {
                labels.insert(k.clone(), v.clone());
            }
            value = Value::Object(labels);
        }
        patch.insert(name.into(), value);
    }
    Ok(Value::Object(patch))
}
