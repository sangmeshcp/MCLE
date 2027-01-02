//! Event selectors, basic and advanced, and Insights selectors.

use crate::error;
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

const FIELDS: [&str; 9] = [
    "readOnly",
    "eventSource",
    "eventName",
    "eventCategory",
    "eventType",
    "resources.type",
    "resources.ARN",
    "userIdentity.arn",
    "sessionCredentialFromConsole",
];
const OPERATORS: [&str; 6] = [
    "Equals",
    "StartsWith",
    "EndsWith",
    "NotEquals",
    "NotStartsWith",
    "NotEndsWith",
];
const CATEGORIES: [&str; 5] = [
    "Management",
    "Data",
    "NetworkActivity",
    "ActivityAuditLog",
    "ConfigurationItem",
];

fn bad(message: impl Into<String>) -> CloudError {
    error("InvalidEventSelectorsException", message)
}

/// The selectors of a trail that was never given any.
pub(crate) fn default_basic() -> Value {
    json!([{
        "ReadWriteType": "All", "IncludeManagementEvents": true,
        "DataResources": [], "ExcludeManagementEventSources": [],
    }])
}

pub(crate) fn default_advanced() -> Value {
    json!([{
        "Name": "Default management events",
        "FieldSelectors": [{"Field": "eventCategory", "Equals": ["Management"]}],
    }])
}

fn strings(v: &Value) -> Result<Vec<String>, CloudError> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            s.as_str()
                .map(str::to_string)
                .ok_or_else(|| bad("expected a list of strings"))
        })
        .collect()
}

/// The basic selectors as they are stored and reported.
pub(crate) fn basic(v: &Value) -> Result<Value, CloudError> {
    let list = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if !(1..=5).contains(&list.len()) {
        return Err(bad("a trail takes 1 to 5 event selectors"));
    }
    let mut values = 0;
    let mut out = Vec::new();
    for s in list {
        let rw = s["ReadWriteType"].as_str().unwrap_or("All");
        if !["ReadOnly", "WriteOnly", "All"].contains(&rw) {
            return Err(bad("ReadWriteType is ReadOnly, WriteOnly or All"));
        }
        let mut data = Vec::new();
        for d in s["DataResources"].as_array().into_iter().flatten() {
            let kind = d["Type"].as_str().unwrap_or_default();
            if ![
                "AWS::S3::Object",
                "AWS::Lambda::Function",
                "AWS::DynamoDB::Table",
            ]
            .contains(&kind)
            {
                return Err(bad(format!(
                    "{kind:?} is not a data resource type of a basic selector"
                )));
            }
            let v = strings(&d["Values"])?;
            values += v.len();
            data.push(json!({"Type": kind, "Values": v}));
        }
        let excluded = strings(&s["ExcludeManagementEventSources"])?;
        if excluded
            .iter()
            .any(|e| !["kms.amazonaws.com", "rdsdata.amazonaws.com"].contains(&e.as_str()))
        {
            return Err(bad(
                "only kms.amazonaws.com and rdsdata.amazonaws.com can be excluded",
            ));
        }
        out.push(json!({
            "ReadWriteType": rw,
            "IncludeManagementEvents": s["IncludeManagementEvents"].as_bool().unwrap_or(true),
            "DataResources": data,
            "ExcludeManagementEventSources": excluded,
        }));
    }
    if values > 250 {
        return Err(bad("at most 250 data resource values across all selectors"));
    }
    Ok(Value::Array(out))
}

pub(crate) fn advanced(v: &Value) -> Result<Value, CloudError> {
    let list = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if list.is_empty() {
        return Err(bad("AdvancedEventSelectors must not be empty"));
    }
    let mut conditions = 0;
    let mut out = Vec::new();
    for s in list {
        let mut category = false;
        let mut fields = Vec::new();
        for f in s["FieldSelectors"].as_array().into_iter().flatten() {
            let field = f["Field"].as_str().unwrap_or_default();
            if !FIELDS.contains(&field) {
                return Err(bad(format!("{field:?} is not a selector field")));
            }
            let mut kept = Map::new();
            kept.insert("Field".into(), json!(field));
            for op in OPERATORS {
                let v = strings(&f[op])?;
                if v.is_empty() {
                    continue;
                }
                conditions += v.len();
                if field == "eventCategory" {
                    if op != "Equals" || v.len() != 1 || !CATEGORIES.contains(&v[0].as_str()) {
                        return Err(bad("eventCategory takes Equals with one category"));
                    }
                    category = true;
                }
                if field == "readOnly" && (op != "Equals" || v != ["true"] && v != ["false"]) {
                    return Err(bad("readOnly takes Equals true or false"));
                }
                kept.insert(op.into(), json!(v));
            }
            if kept.len() == 1 {
                return Err(bad(format!("the selector on {field} has no condition")));
            }
            fields.push(Value::Object(kept));
        }
        if !category {
            return Err(bad(
                "each advanced event selector needs an eventCategory field",
            ));
        }
        let mut kept = json!({ "FieldSelectors": fields });
        if let Some(name) = s["Name"].as_str() {
            if name.len() > 1000 {
                return Err(bad("a selector name is at most 1000 characters"));
            }
            kept["Name"] = json!(name);
        }
        out.push(kept);
    }
    if conditions > 500 {
        return Err(bad("at most 500 conditions across all selectors"));
    }
    Ok(Value::Array(out))
}

pub(crate) fn insights(v: &Value) -> Result<Value, CloudError> {
    let bad = |m: &str| error("InvalidInsightSelectorsException", m);
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for s in v.as_array().into_iter().flatten() {
        let kind = s["InsightType"].as_str().unwrap_or_default();
        if !["ApiCallRateInsight", "ApiErrorRateInsight"].contains(&kind) || seen.contains(&kind) {
            return Err(bad(
                "InsightType is ApiCallRateInsight or ApiErrorRateInsight, each once",
            ));
        }
        seen.push(kind);
        let mut kept = json!({ "InsightType": kind });
        if !s["EventCategories"].is_null() {
            let c = strings(&s["EventCategories"])?;
            if c.is_empty() || c.iter().any(|c| c != "Management" && c != "Data") {
                return Err(bad("EventCategories holds Management or Data"));
            }
            kept["EventCategories"] = json!(c);
        }
        out.push(kept);
    }
    Ok(Value::Array(out))
}
