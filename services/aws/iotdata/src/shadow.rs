//! Device shadow documents.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Shadow {
    pub desired: Map<String, Value>,
    pub reported: Map<String, Value>,
    pub desired_at: Map<String, Value>,
    pub reported_at: Map<String, Value>,
    pub version: u64,
    /// A deleted shadow keeps only its version.
    pub deleted: bool,
}

/// Merges `patch` into `state`, noting `at` for each value written. `null` removes a member.
pub fn merge(
    state: &mut Map<String, Value>,
    times: &mut Map<String, Value>,
    patch: &Map<String, Value>,
    at: i64,
) {
    for (key, value) in patch {
        match value {
            Value::Null => {
                state.remove(key);
                times.remove(key);
            }
            Value::Object(inner) => {
                let mut below = match state.remove(key) {
                    Some(Value::Object(o)) => o,
                    _ => Map::new(),
                };
                let mut below_at = match times.remove(key) {
                    Some(Value::Object(o)) => o,
                    _ => Map::new(),
                };
                merge(&mut below, &mut below_at, inner, at);
                state.insert(key.clone(), Value::Object(below));
                times.insert(key.clone(), Value::Object(below_at));
            }
            other => {
                state.insert(key.clone(), other.clone());
                times.insert(key.clone(), stamps(other, at));
            }
        }
    }
}

/// The metadata of one value: a timestamp for each leaf.
pub fn stamps(value: &Value, at: i64) -> Value {
    match value {
        Value::Array(a) => Value::Array(a.iter().map(|v| stamps(v, at)).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (k.clone(), stamps(v, at))).collect())
        }
        _ => json!({ "timestamp": at }),
    }
}

/// What `desired` asks for that `reported` does not say, and when it was asked.
pub fn delta(
    desired: &Map<String, Value>,
    times: &Map<String, Value>,
    reported: &Map<String, Value>,
) -> (Map<String, Value>, Map<String, Value>) {
    let mut out = Map::new();
    let mut at = Map::new();
    for (key, want) in desired {
        let when = times.get(key).cloned().unwrap_or(Value::Null);
        match (want, reported.get(key)) {
            (Value::Object(w), Some(Value::Object(have))) => {
                let empty = Map::new();
                let below = when.as_object().unwrap_or(&empty);
                let (d, a) = delta(w, below, have);
                if !d.is_empty() {
                    out.insert(key.clone(), Value::Object(d));
                    at.insert(key.clone(), Value::Object(a));
                }
            }
            (w, Some(have)) if w == have => {}
            _ => {
                out.insert(key.clone(), want.clone());
                at.insert(key.clone(), when);
            }
        }
    }
    (out, at)
}

fn depth(v: &Value) -> usize {
    match v {
        Value::Object(o) => 1 + o.values().map(depth).max().unwrap_or(0),
        Value::Array(a) => 1 + a.iter().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// The `state` of an update request, or why it is refused.
pub fn patch(document: &Value) -> Result<&Map<String, Value>, &'static str> {
    let state = document["state"]
        .as_object()
        .ok_or("Missing required node: state")?;
    for (section, value) in state {
        if !matches!(section.as_str(), "desired" | "reported") {
            return Err("State contains an invalid node");
        }
        if !value.is_object() && !value.is_null() {
            return Err("desired and reported must be objects");
        }
        if depth(value) > 6 {
            return Err("JSON contains too many levels of nesting; maximum is 5");
        }
    }
    Ok(state)
}

impl Shadow {
    pub fn apply(&mut self, state: &Map<String, Value>, at: i64) {
        for (section, value) in state {
            let (values, times) = if section == "desired" {
                (&mut self.desired, &mut self.desired_at)
            } else {
                (&mut self.reported, &mut self.reported_at)
            };
            match value.as_object() {
                Some(patch) => merge(values, times, patch, at),
                None => {
                    values.clear();
                    times.clear();
                }
            }
        }
        self.version += 1;
        self.deleted = false;
    }

    /// The `state` and `metadata` a read answers.
    pub fn view(&self) -> (Value, Value) {
        let mut state = Map::new();
        let mut metadata = Map::new();
        let sections = [
            ("desired", &self.desired, &self.desired_at),
            ("reported", &self.reported, &self.reported_at),
        ];
        for (name, values, times) in sections {
            if !values.is_empty() {
                state.insert(name.into(), Value::Object(values.clone()));
                metadata.insert(name.into(), Value::Object(times.clone()));
            }
        }
        (Value::Object(state), Value::Object(metadata))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn merge_and_delta() {
        let mut s = Shadow::default();
        let first = json!({ "desired": { "a": 1, "b": { "c": 2, "d": 3 } },
                            "reported": { "b": { "c": 2 } } });
        s.apply(first.as_object().unwrap(), 10);
        let (d, at) = delta(&s.desired, &s.desired_at, &s.reported);
        assert_eq!(Value::Object(d), json!({ "a": 1, "b": { "d": 3 } }));
        assert_eq!(at["a"], json!({ "timestamp": 10 }));
        let second = json!({ "desired": { "a": null } });
        s.apply(second.as_object().unwrap(), 11);
        assert!(!s.desired.contains_key("a"));
        assert_eq!(s.version, 2);
    }
}
