use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

pub type R<T> = Result<T, CloudError>;

pub fn fault(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub fn unknown(message: impl Into<String>) -> CloudError {
    fault("UnknownResourceFault", message)
}

pub fn invalid(message: impl Into<String>) -> CloudError {
    fault("ValidationException", message)
}

/// A required string member of `body` of at most `max` characters.
pub fn text<'a>(body: &'a Value, key: &str, max: usize) -> R<&'a str> {
    let s = body[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{key} is required")))?;
    if s.chars().count() > max {
        return Err(invalid(format!("{key} is longer than {max} characters")));
    }
    Ok(s)
}

/// An optional string member of `body` of at most `max` characters.
pub fn opt<'a>(body: &'a Value, key: &str, max: usize) -> R<Option<&'a str>> {
    match &body[key] {
        Value::Null => Ok(None),
        Value::String(s) if s.chars().count() <= max => Ok(Some(s)),
        _ => Err(invalid(format!(
            "{key} must be a string of at most {max} characters"
        ))),
    }
}

/// Names of domains, types, task lists, workflows and activities.
pub fn check_name(what: &str, name: &str) -> R<()> {
    let bad = name.is_empty()
        || name.chars().count() > 256
        || name.trim() != name
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '/' | '|'))
        || name.contains("arn");
    if bad {
        return Err(invalid(format!("invalid {what}: {name:?}")));
    }
    Ok(())
}

pub fn name<'a>(body: &'a Value, key: &str) -> R<&'a str> {
    let s = text(body, key, 256)?;
    check_name(key, s)?;
    Ok(s)
}

/// A duration in seconds, or `NONE`.
pub fn duration(body: &Value, key: &str) -> R<Option<String>> {
    let Some(s) = opt(body, key, 8)? else {
        return Ok(None);
    };
    if s != "NONE" && !(s.bytes().all(|b| b.is_ascii_digit()) && !s.is_empty()) {
        return Err(invalid(format!(
            "{key} must be a number of seconds or NONE"
        )));
    }
    Ok(Some(s.to_string()))
}

/// The deadline `seconds` after `from`; `None` for `NONE`.
pub fn after(from_ms: i64, seconds: Option<&str>) -> Option<i64> {
    let s: i64 = seconds?.parse().ok()?;
    Some(from_ms.saturating_add(s.saturating_mul(1000)))
}

pub fn epoch(ms: i64) -> Value {
    json!(ms as f64 / 1000.0)
}

/// An object of the members that are not null.
pub fn object<const N: usize>(members: [(&str, Value); N]) -> Value {
    let map: Map<String, Value> = members
        .into_iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    Value::Object(map)
}

/// One page of `items`; the token is the offset of the next one.
pub fn page(body: &Value, member: &str, mut items: Vec<Value>) -> R<Value> {
    let size = match body["maximumPageSize"].as_i64() {
        None | Some(0) => 100,
        Some(n) if (1..=1000).contains(&n) => n as usize,
        Some(_) => return Err(invalid("maximumPageSize must be between 0 and 1000")),
    };
    let start = match body["nextPageToken"].as_str() {
        None => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("invalid nextPageToken"))?,
    };
    let end = start.saturating_add(size).min(items.len());
    let more = end < items.len();
    let chunk: Vec<Value> = items.drain(start.min(end)..end).collect();
    let mut out = json!({ member: chunk });
    if more {
        out["nextPageToken"] = json!(end.to_string());
    }
    Ok(out)
}
