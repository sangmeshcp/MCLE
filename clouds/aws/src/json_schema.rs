//! The subset of JSON Schema that services check documents against. A schema with any other
//! keyword is refused where it is stored, so nothing is silently unchecked.

use serde_json::{Map, Value};

/// The JSON schema keywords [`conforms`] checks, and those that only describe.
const CHECKED: &[&str] = &[
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "additionalProperties",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "$schema",
    "title",
    "description",
    "example",
    "default",
    "format",
];

/// The first keyword of `schema` that validation could not honour.
pub fn unchecked(schema: &Value) -> Option<String> {
    let o = schema.as_object()?;
    if let Some(k) = o.keys().find(|k| !CHECKED.contains(&k.as_str())) {
        return Some(k.clone());
    }
    let properties = o.get("properties").and_then(Value::as_object);
    properties
        .into_iter()
        .flat_map(Map::values)
        .chain(o.get("items"))
        .chain(o.get("additionalProperties"))
        .find_map(unchecked)
}

/// Whether `v` satisfies the keywords of `schema` that [`unchecked`] accepts.
pub fn conforms(v: &Value, schema: &Value) -> bool {
    let is = |t: &str| match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        _ => false,
    };
    let typed = match &schema["type"] {
        Value::String(t) => is(t),
        Value::Array(a) => a.iter().filter_map(Value::as_str).any(is),
        _ => true,
    };
    let bound = |k: &str, n: f64, least: bool| {
        schema[k]
            .as_f64()
            .is_none_or(|b| if least { n >= b } else { n <= b })
    };
    typed
        && schema["enum"].as_array().is_none_or(|e| e.contains(v))
        && match v {
            Value::String(s) => {
                let n = s.chars().count() as f64;
                bound("minLength", n, true) && bound("maxLength", n, false)
            }
            Value::Number(x) => x
                .as_f64()
                .is_none_or(|n| bound("minimum", n, true) && bound("maximum", n, false)),
            Value::Array(a) => {
                let n = a.len() as f64;
                bound("minItems", n, true)
                    && bound("maxItems", n, false)
                    && a.iter().all(|x| conforms(x, &schema["items"]))
            }
            Value::Object(o) => {
                let mut required = schema["required"].as_array().into_iter().flatten();
                required.all(|k| k.as_str().is_some_and(|k| o.contains_key(k)))
                    && o.iter().all(|(k, x)| match schema["properties"].get(k) {
                        Some(s) => conforms(x, s),
                        None => match &schema["additionalProperties"] {
                            Value::Bool(allowed) => *allowed,
                            s => conforms(x, s),
                        },
                    })
            }
            _ => true,
        }
}
