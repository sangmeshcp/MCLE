//! API Gateway `patchOperations`.

use crate::bad_request;
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

/// What a patchable member holds, which decides how the string value is read.
#[derive(Clone, Copy)]
pub enum Kind {
    Text,
    Bool,
    Int,
    /// `/name/<key>` sets one entry of a string map (`bool` values when `true`).
    Map(bool),
    /// `/name/<item>` adds or removes one string of a list.
    List,
}

fn unescape(s: &str) -> String {
    s.replace("~1", "/").replace("~0", "~")
}

/// Applies `patchOperations` to `target`, accepting only the members listed in `allowed`
/// (patch name and the member it is stored as).
pub fn apply(
    target: &mut Value,
    body: &Value,
    allowed: &[(&str, &str, Kind)],
) -> Result<(), CloudError> {
    let ops = body["patchOperations"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for p in &ops {
        let path = p["path"].as_str().unwrap_or_default();
        let op = p["op"].as_str().unwrap_or_default();
        let invalid = || bad_request(format!("Invalid patch operation {op} {path}"));
        let mut parts = path.trim_start_matches('/').splitn(2, '/');
        let (name, rest) = (parts.next().unwrap_or_default(), parts.next());
        let (_, member, kind) = allowed
            .iter()
            .find(|(n, ..)| *n == name)
            .ok_or_else(|| bad_request(format!("MCLE does not support patching {path}")))?;
        let value = p["value"].as_str();
        let o = target.as_object_mut().ok_or_else(invalid)?;
        if !matches!(op, "add" | "replace" | "remove") {
            return Err(invalid());
        }
        match (kind, rest) {
            (Kind::Map(flag), Some(key)) => {
                let entry = o.entry(*member).or_insert_with(|| json!({}));
                let map = entry.as_object_mut().ok_or_else(invalid)?;
                if op == "remove" {
                    map.remove(&unescape(key));
                } else {
                    let v = value.ok_or_else(invalid)?;
                    let v = if *flag { json!(v == "true") } else { json!(v) };
                    map.insert(unescape(key), v);
                }
            }
            (Kind::List, rest) => {
                let entry = o.entry(*member).or_insert_with(|| json!([]));
                let list = entry.as_array_mut().ok_or_else(invalid)?;
                let item = json!(rest.map(unescape).or_else(|| value.map(str::to_string)));
                list.retain(|v| *v != item);
                if op != "remove" {
                    list.push(item);
                }
            }
            (_, Some(_)) | (Kind::Map(_), None) => return Err(invalid()),
            _ if op == "remove" => {
                o.remove(*member);
            }
            (kind, None) => {
                let v = value.ok_or_else(invalid)?;
                let v = match kind {
                    Kind::Bool => json!(v.eq_ignore_ascii_case("true")),
                    Kind::Int => json!(v.parse::<i64>().map_err(|_| invalid())?),
                    _ => json!(v),
                };
                o.insert((*member).to_string(), v);
            }
        }
    }
    Ok(())
}

/// Members of a request body, without the nulls.
pub fn members(body: &Value) -> Map<String, Value> {
    body.as_object()
        .map(|o| {
            o.iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default()
}
