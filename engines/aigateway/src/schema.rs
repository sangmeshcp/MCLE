//! The smallest document that satisfies a JSON schema, as far as the stub needs one.

use serde_json::{json, Map, Value};

const MAX_DEPTH: usize = 32;
/// Values in one document: nested `minItems` would otherwise multiply without end.
const MAX_NODES: usize = 2000;
const MAX_REPEAT: u64 = 16;
const MAX_STRING: u64 = 1024;

pub(crate) fn minimal(schema: &Value) -> Value {
    let mut budget = MAX_NODES;
    build(schema, schema, 0, &mut budget)
}

fn build(root: &Value, s: &Value, depth: usize, budget: &mut usize) -> Value {
    if depth > MAX_DEPTH || *budget == 0 {
        return Value::Null;
    }
    *budget -= 1;
    if let Some(r) = s["$ref"].as_str().and_then(|r| r.strip_prefix('#')) {
        return match root.pointer(r) {
            Some(target) => build(root, target, depth + 1, budget),
            None => Value::Null,
        };
    }
    if let Some(c) = s.get("const") {
        return c.clone();
    }
    if let Some(first) = s["enum"].as_array().and_then(|a| a.first()) {
        return first.clone();
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(first) = s[key].as_array().and_then(|a| a.first()) {
            return build(root, first, depth + 1, budget);
        }
    }
    // `type` may be a list; vendors also write it in capitals (`OBJECT`).
    let kind = match &s["type"] {
        Value::Array(a) => a.iter().filter_map(Value::as_str).find(|t| *t != "null"),
        t => t.as_str(),
    }
    .map(str::to_ascii_lowercase);
    match kind.as_deref() {
        Some("string") => {
            let n = s["minLength"].as_u64().unwrap_or(0).min(MAX_STRING);
            Value::String("x".repeat(n as usize))
        }
        Some("integer") => json!(s["minimum"].as_f64().map_or(0, |m| m.ceil() as i64)),
        Some("number") => json!(s["minimum"].as_f64().unwrap_or(0.0)),
        Some("boolean") => json!(false),
        Some("null") => Value::Null,
        Some("array") => {
            let n = s["minItems"].as_u64().unwrap_or(0).min(MAX_REPEAT);
            Value::Array(
                (0..n)
                    .map(|_| build(root, &s["items"], depth + 1, budget))
                    .collect(),
            )
        }
        _ => {
            let mut out = Map::new();
            for name in s["required"].as_array().into_iter().flatten().take(256) {
                if let Some(name) = name.as_str() {
                    let p = &s["properties"][name];
                    out.insert(name.to_string(), build(root, p, depth + 1, budget));
                }
            }
            Value::Object(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_properties_only() {
        let s = json!({
            "type": "object",
            "properties": {
                "city": {"type": "string", "minLength": 2},
                "n": {"type": "integer", "minimum": 3},
                "unit": {"enum": ["c", "f"]},
                "skip": {"type": "string"},
                "r": {"$ref": "#/$defs/flag"},
            },
            "required": ["city", "n", "unit", "r"],
            "$defs": {"flag": {"type": "boolean"}},
        });
        assert_eq!(
            minimal(&s),
            json!({"city": "xx", "n": 3, "unit": "c", "r": false})
        );
    }

    #[test]
    fn recursion_and_growth_are_bounded() {
        let cyclic = json!({"$ref": "#"});
        assert_eq!(minimal(&cyclic), Value::Null);
        let mut s = json!({"type": "string"});
        for _ in 0..20 {
            s = json!({"type": "array", "minItems": 1000, "items": s});
        }
        assert!(minimal(&s).to_string().len() < 100_000);
    }
}
