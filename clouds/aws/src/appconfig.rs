//! What the two AppConfig data planes share.

use serde_json::{json, Map, Value};

/// A feature-flag document as the data plane serves it: each flag's value, by flag key.
pub fn flag_values(content: &[u8]) -> Vec<u8> {
    let Ok(doc) = serde_json::from_slice::<Value>(content) else {
        return content.to_vec();
    };
    let mut out = Map::new();
    for key in doc["flags"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k)
    {
        let v = doc["values"]
            .get(key)
            .cloned()
            .unwrap_or_else(|| json!({"enabled": false}));
        out.insert(key.clone(), v);
    }
    serde_json::to_vec(&out).unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn flags_become_values() {
        let doc = br#"{"flags":{"a":{"name":"a"},"b":{"name":"b"}},"values":{"a":{"enabled":true,"x":1}},"version":"1"}"#;
        let v: Value = serde_json::from_slice(&flag_values(doc)).unwrap();
        assert_eq!(
            v,
            json!({"a": {"enabled": true, "x": 1}, "b": {"enabled": false}})
        );
    }
}
