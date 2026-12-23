//! Input templates: `<$.path>` and `<aws.pipes.*>` placeholders filled from one event.

use serde_json::Value;

pub(crate) const MAX_TEMPLATE: usize = 8192;
/// The most one filled template may hold.
const MAX_OUTPUT: usize = 6 * 1024 * 1024;
const MAX_PATH: usize = 64;

/// The value at `$.a.b[0]` of `doc`, looking into strings that hold JSON.
pub(crate) fn path(doc: &Value, p: &str) -> Option<Value> {
    let rest = p.strip_prefix('$')?;
    let mut at = doc.clone();
    for (step, part) in rest.split('.').enumerate() {
        if step > MAX_PATH {
            return None;
        }
        if part.is_empty() {
            if step == 0 {
                continue;
            }
            return None;
        }
        let (name, indexes) = part.split_once('[').unwrap_or((part, ""));
        if !name.is_empty() {
            at = parsed(at).get(name)?.clone();
        }
        for index in indexes.split_terminator(']') {
            let i: usize = index.trim_start_matches('[').parse().ok()?;
            at = parsed(at).get(i)?.clone();
        }
    }
    Some(at)
}

fn parsed(v: Value) -> Value {
    match &v {
        Value::String(s) => serde_json::from_str(s).unwrap_or(v),
        _ => v,
    }
}

/// Fills `template`. Inside a JSON string a value is written as text; elsewhere as JSON.
pub(crate) fn fill(
    template: &str,
    event: &Value,
    reserved: &[(&str, Value)],
) -> Result<String, String> {
    let mut out = String::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut rest = template;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            if let Some(end) = rest.find('>') {
                let name = &rest[1..end];
                let value = if name.starts_with('$') {
                    Some(path(event, name))
                } else {
                    reserved
                        .iter()
                        .find(|(k, _)| *k == name)
                        .map(|(_, v)| Some(v.clone()))
                };
                if let Some(value) = value {
                    let text = match (value, quoted) {
                        (None, true) => String::new(),
                        (None, false) => "null".into(),
                        (Some(Value::String(s)), true) => {
                            let j = Value::String(s).to_string();
                            j[1..j.len() - 1].to_string()
                        }
                        (Some(v), true) => {
                            let j = Value::String(v.to_string()).to_string();
                            j[1..j.len() - 1].to_string()
                        }
                        // A string that holds a JSON object or array is written as that.
                        (Some(v), false) => match parsed(v.clone()) {
                            p @ (Value::Object(_) | Value::Array(_)) => p.to_string(),
                            _ => v.to_string(),
                        },
                    };
                    out.push_str(&text);
                    if out.len() > MAX_OUTPUT {
                        return Err("the filled input template is too large".into());
                    }
                    rest = &rest[end + 1..];
                    continue;
                }
            }
        }
        quoted ^= c == '"' && !escaped;
        escaped = c == '\\' && !escaped;
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn placeholders() {
        let event = json!({"body": "{\"id\": 7, \"tags\": [\"a\"], \"who\": \"a\\\"nn\"}"});
        let t = r#"{"id": <$.body.id>, "who": "<$.body.who>", "tag": <$.body.tags[0]>, "no": <$.nope>, "pipe": "<aws.pipes.pipe-name>", "x": "<b>"}"#;
        let out = fill(t, &event, &[("aws.pipes.pipe-name", json!("p"))]);
        let v: Value = serde_json::from_str(&out.unwrap_or_default()).unwrap_or_default();
        assert_eq!(
            v,
            json!({"id": 7, "who": "a\"nn", "tag": "a", "no": null, "pipe": "p", "x": "<b>"})
        );
        assert_eq!(path(&event, &"$.a".repeat(100)), None);
    }
}
