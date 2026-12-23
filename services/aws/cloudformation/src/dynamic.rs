//! Dynamic references, `{{resolve:ssm:…}}` and `{{resolve:secretsmanager:…}}`: read with the
//! stack's principal just before a resource call, and never stored.

use crate::types::{parsed, text, Api};
use mcle_engine_stack::{StackCx, StackError};
use serde_json::{json, Value};

const OPEN: &str = "{{resolve:";
/// AWS's limit per template; here it is also per resource, after functions have run.
const MAX_REFERENCES: usize = 60;

/// The references in `s`, as the byte range and what is between the braces.
fn references(s: &str) -> Result<Vec<(std::ops::Range<usize>, &str)>, StackError> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(start) = s[from..].find(OPEN).map(|i| i + from) {
        let end = s[start..].find("}}").map(|i| i + start).ok_or_else(|| {
            StackError::new("Template format error: unterminated dynamic reference")
        })?;
        out.push((start..end + 2, &s[start + OPEN.len()..end]));
        from = end + 2;
    }
    Ok(out)
}

/// Refuses, before anything is created, the references that cannot be resolved later.
pub fn check(v: &Value) -> Result<(), StackError> {
    if count(v)? > MAX_REFERENCES {
        return Err(too_many());
    }
    match v {
        Value::String(s) => {
            for (_, inner) in references(s)? {
                if !inner.starts_with("ssm:") && !inner.starts_with("secretsmanager:") {
                    return Err(StackError::new(format!(
                        "Template format error: MCLE does not support the dynamic reference {inner}"
                    )));
                }
            }
            Ok(())
        }
        Value::Array(a) => a.iter().try_for_each(check),
        Value::Object(o) => o.values().try_for_each(check),
        _ => Ok(()),
    }
}

fn count(v: &Value) -> Result<usize, StackError> {
    Ok(match v {
        Value::String(s) => references(s)?.len(),
        Value::Array(a) => a.iter().map(count).sum::<Result<_, _>>()?,
        Value::Object(o) => o.values().map(count).sum::<Result<_, _>>()?,
        _ => 0,
    })
}

fn too_many() -> StackError {
    StackError::new(format!(
        "Template format error: more than {MAX_REFERENCES} dynamic references"
    ))
}

async fn value(api: &Api<'_>, inner: &str) -> Result<String, StackError> {
    let failed =
        |why: String| StackError::new(format!("Could not resolve {{{{resolve:{inner}}}}}: {why}"));
    let call = |service: &'static str, op: &'static str, body: Value| async move {
        api.raw(
            service,
            op,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            body,
            Vec::new(),
        )
        .await
        .map(|out| parsed(op, out.body))
        .map_err(|e| failed(e.message))
    };
    if let Some(name) = inner.strip_prefix("ssm:") {
        let out = call("ssm", "GetParameter", json!({ "Name": name })).await?;
        return Ok(text(&out["Parameter"]["Value"]));
    }
    let rest = inner.strip_prefix("secretsmanager:").unwrap_or(inner);
    let parts: Vec<&str> = rest.split(':').collect();
    // An ARN has seven colon-separated parts of its own.
    let id_parts = if rest.starts_with("arn:") { 7 } else { 1 };
    let id = parts[..id_parts.min(parts.len())].join(":");
    let part = |i: usize| parts.get(id_parts + i).copied().filter(|s| !s.is_empty());
    if part(0).is_some_and(|kind| kind != "SecretString") {
        return Err(failed("only SecretString can be referenced".into()));
    }
    let mut body = json!({ "SecretId": id });
    if let Some(stage) = part(2) {
        body["VersionStage"] = json!(stage);
    }
    if let Some(version) = part(3) {
        body["VersionId"] = json!(version);
    }
    let out = call("secretsmanager", "GetSecretValue", body).await?;
    let secret = text(&out["SecretString"]);
    let Some(key) = part(1) else {
        return Ok(secret);
    };
    serde_json::from_str::<Value>(&secret)
        .ok()
        .and_then(|v| v.get(key).map(text))
        .ok_or_else(|| failed(format!("the secret has no key {key}")))
}

pub async fn expand(cx: &StackCx, v: Value) -> Result<Value, StackError> {
    if count(&v)? > MAX_REFERENCES {
        return Err(too_many());
    }
    let api = Api(cx);
    let mut out = v;
    let mut left = vec![&mut out];
    while let Some(v) = left.pop() {
        match v {
            Value::String(s) if s.contains(OPEN) => {
                let mut result = String::new();
                let mut from = 0;
                for (range, inner) in references(s)? {
                    result.push_str(&s[from..range.start]);
                    result.push_str(&value(&api, inner).await?);
                    from = range.end;
                }
                result.push_str(&s[from..]);
                *s = result;
            }
            Value::Array(a) => left.extend(a.iter_mut()),
            Value::Object(o) => left.extend(o.values_mut()),
            _ => {}
        }
    }
    Ok(out)
}
