//! List filters and paging.

use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput};
use serde_json::{json, Value};

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, message)
}

fn camel(name: &str) -> String {
    let mut parts = name.split('_');
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let mut chars = part.chars();
        out.extend(chars.next().map(|c| c.to_ascii_uppercase()));
        out.push_str(chars.as_str());
    }
    out
}

/// `field:text` (contains) and `field=text` (equals) terms joined by `AND`. Anything else is
/// refused rather than ignored.
pub fn matches(item: &Value, filter: &str) -> Result<bool, CloudError> {
    let unsupported = || {
        invalid(format!(
            "MCLE supports filters of `field:value` and `field=value` terms joined by AND, not {filter:?}."
        ))
    };
    let flat = filter.replace(['(', ')'], " ");
    let mut all = true;
    for term in flat.split(" AND ").map(str::trim).filter(|t| !t.is_empty()) {
        let at = term.find([':', '=']).ok_or_else(unsupported)?;
        let (field, rest) = term.split_at(at);
        let exact = rest.starts_with('=');
        let wanted = rest[1..].trim().trim_matches('"');
        let field = field.trim();
        if field.is_empty()
            || field.contains(['<', '>', '!', ' '])
            || wanted.contains(' ')
            || wanted.is_empty()
        {
            return Err(unsupported());
        }
        // Filters name proto fields; the items are in their JSON names.
        let found = field
            .split('.')
            .try_fold(item, |v, key| v.get(key).or_else(|| v.get(camel(key))))
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
        all &= found.is_some_and(|v| {
            if wanted == "*" {
                true
            } else if exact {
                v.eq_ignore_ascii_case(wanted)
            } else {
                v.to_lowercase().contains(&wanted.to_lowercase())
            }
        });
    }
    Ok(all)
}

/// The page of `items` that passes the request's `filter`, as `{field: [...]}`.
pub fn page(input: &OpInput, field: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let filter = input.query("filter").unwrap_or_default();
    let mut kept = Vec::new();
    for item in items {
        if filter.is_empty() || matches(&item, filter)? {
            kept.push(item);
        }
    }
    let size = crate::query(input, "pageSize")
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(100)
        .min(1000);
    let start = match crate::query(input, "pageToken").filter(|t| !t.is_empty()) {
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("Invalid page token."))?,
        None => 0,
    };
    let end = start.saturating_add(size).min(kept.len());
    let mut body = json!({ field: kept.get(start.min(end)..end).unwrap_or_default() });
    if end < kept.len() {
        body["nextPageToken"] = json!(end.to_string());
    }
    Ok(body)
}
