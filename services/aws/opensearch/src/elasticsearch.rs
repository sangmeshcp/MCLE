//! The Amazon Elasticsearch Service API (2015-01-01): the older shapes of the same operations,
//! over the same domains.

use crate::{invalid, ELASTICSEARCH};
use mcle_sdk::CloudError;
use serde_json::{json, Value};

const DEFAULT_VERSION: &str = "7.10";
/// Request members both APIs spell the same way.
const SHARED: [&str; 13] = [
    "DomainName",
    "EBSOptions",
    "AccessPolicies",
    "SnapshotOptions",
    "VPCOptions",
    "CognitoOptions",
    "EncryptionAtRestOptions",
    "NodeToNodeEncryptionOptions",
    "AdvancedOptions",
    "LogPublishingOptions",
    "DomainEndpointOptions",
    "AdvancedSecurityOptions",
    "TagList",
];

/// Replaces `from` at the end of each instance type in a cluster configuration with `to`.
fn instance_types(cluster: &mut Value, from: &str, to: &str) {
    for k in ["InstanceType", "DedicatedMasterType", "WarmType"] {
        if let Some(stem) = cluster[k].as_str().and_then(|v| v.strip_suffix(from)) {
            cluster[k] = json!(format!("{stem}{to}"));
        }
    }
}

fn old_version(engine_version: &str) -> &str {
    engine_version
        .strip_prefix(ELASTICSEARCH)
        .unwrap_or(engine_version)
}

/// The OpenSearch request for an Elasticsearch one.
pub(crate) fn request(op: &str, body: &Value) -> Result<Value, CloudError> {
    let mut out = serde_json::Map::new();
    for (k, v) in body.as_object().into_iter().flatten() {
        match k.as_str() {
            "ElasticsearchVersion" => {
                let version = v.as_str().unwrap_or_default();
                out.insert(
                    "EngineVersion".into(),
                    json!(format!("{ELASTICSEARCH}{version}")),
                );
            }
            "ElasticsearchClusterConfig" => {
                let mut cluster = v.clone();
                instance_types(&mut cluster, ".elasticsearch", ".search");
                out.insert("ClusterConfig".into(), cluster);
            }
            "DryRun" if op == "UpdateDomainConfig" => {
                out.insert(k.clone(), v.clone());
            }
            k if SHARED.contains(&k) => {
                out.insert(k.into(), v.clone());
            }
            _ if v.is_null() => {}
            other => return Err(invalid(format!("MCLE does not support {other}."))),
        }
    }
    if op == "CreateDomain" && !out.contains_key("EngineVersion") {
        out.insert(
            "EngineVersion".into(),
            json!(format!("{ELASTICSEARCH}{DEFAULT_VERSION}")),
        );
    }
    Ok(Value::Object(out))
}

/// `ElasticsearchDomainStatus` from `DomainStatus`.
fn domain_status(mut s: Value) -> Value {
    if let Some(o) = s.as_object_mut() {
        o.remove("DomainProcessingStatus");
        o.remove("IPAddressType");
        if let Some(v) = o.remove("EngineVersion") {
            let v = old_version(v.as_str().unwrap_or_default()).to_string();
            o.insert("ElasticsearchVersion".into(), json!(v));
        }
        if let Some(mut c) = o.remove("ClusterConfig") {
            instance_types(&mut c, ".search", ".elasticsearch");
            o.insert("ElasticsearchClusterConfig".into(), c);
        }
    }
    s
}

/// `ElasticsearchDomainConfig` from `DomainConfig`.
fn domain_config(mut c: Value) -> Value {
    if let Some(o) = c.as_object_mut() {
        o.remove("IPAddressType");
        if let Some(mut v) = o.remove("EngineVersion") {
            let old = old_version(v["Options"].as_str().unwrap_or_default()).to_string();
            v["Options"] = json!(old);
            o.insert("ElasticsearchVersion".into(), v);
        }
        if let Some(mut v) = o.remove("ClusterConfig") {
            instance_types(&mut v["Options"], ".search", ".elasticsearch");
            o.insert("ElasticsearchClusterConfig".into(), v);
        }
    }
    c
}

/// The OpenSearch response in the Elasticsearch shape.
pub(crate) fn response(op: &str, mut body: Value) -> Value {
    match op {
        "CreateDomain" | "DescribeDomain" | "DeleteDomain" => {
            body["DomainStatus"] = domain_status(body["DomainStatus"].take());
        }
        "DescribeDomains" => {
            if let Some(list) = body["DomainStatusList"].as_array_mut() {
                for s in list {
                    *s = domain_status(s.take());
                }
            }
        }
        "DescribeDomainConfig" | "UpdateDomainConfig" => {
            body["DomainConfig"] = domain_config(body["DomainConfig"].take());
        }
        "ListVersions" => {
            let old: Vec<Value> = body["Versions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str()?.strip_prefix(ELASTICSEARCH))
                .map(|v| json!(v))
                .collect();
            return json!({ "ElasticsearchVersions": old });
        }
        "GetCompatibleVersions" => {
            let old = |v: &Value| json!(old_version(v.as_str().unwrap_or_default()));
            let list: Vec<Value> = body["CompatibleVersions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let targets: Vec<Value> = c["TargetVersions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(old)
                        .collect();
                    json!({"SourceVersion": old(&c["SourceVersion"]), "TargetVersions": targets})
                })
                .collect();
            return json!({ "CompatibleElasticsearchVersions": list });
        }
        _ => {}
    }
    body
}

/// The OpenSearch operation behind an operation of this API.
pub(crate) fn target(op: &str) -> &str {
    match op {
        "CreateElasticsearchDomain" => "CreateDomain",
        "DescribeElasticsearchDomain" => "DescribeDomain",
        "DescribeElasticsearchDomains" => "DescribeDomains",
        "DescribeElasticsearchDomainConfig" => "DescribeDomainConfig",
        "UpdateElasticsearchDomainConfig" => "UpdateDomainConfig",
        "DeleteElasticsearchDomain" => "DeleteDomain",
        "ListElasticsearchVersions" => "ListVersions",
        "GetCompatibleElasticsearchVersions" => "GetCompatibleVersions",
        same => same,
    }
}
