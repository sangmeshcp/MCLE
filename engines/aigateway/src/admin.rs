//! `/_mcle/ai/rules` and `/_mcle/ai/calls`.

use crate::{rules, AiEngine, Rule};
use mcle_sdk::{Host, SandboxId};
use serde_json::{json, Value};

/// Answers `method /_mcle/ai/<rest>`, or `None` for a path this does not serve.
pub fn admin(
    host: &Host,
    method: &str,
    rest: &[&str],
    sb: &SandboxId,
    body: &[u8],
) -> Option<(u16, Value)> {
    Some(match (method, rest) {
        ("GET", ["rules"]) => (200, json!({"rules": rules::list(host, sb)})),
        ("DELETE", ["rules"]) => {
            rules::clear(host, sb);
            (200, json!({"rules": []}))
        }
        ("POST", ["rules"]) => {
            match parse(body).and_then(|new| rules::add(host, sb, new).map_err(|e| e.message)) {
                Ok(n) => (200, json!({"count": n})),
                Err(e) => (400, json!({"error": e})),
            }
        }
        ("DELETE", ["calls"]) => {
            AiEngine::clear_calls(host, sb);
            (200, json!({"calls": []}))
        }
        ("GET", ["calls"]) => (200, json!({"calls": AiEngine::calls(host, sb)})),
        _ => return None,
    })
}

/// One rule, a list of rules, or `{"rules": [...]}`.
fn parse(body: &[u8]) -> Result<Vec<Rule>, String> {
    let v: Value =
        serde_json::from_slice(body).map_err(|e| format!("the body is not JSON: {e}"))?;
    let v = match v {
        Value::Object(mut o) if o.contains_key("rules") => o.remove("rules").unwrap_or_default(),
        v => v,
    };
    let list = match v {
        Value::Array(a) => a,
        v => vec![v],
    };
    list.into_iter()
        .map(|r| serde_json::from_value(r).map_err(|e| format!("invalid rule: {e}")))
        .collect()
}
