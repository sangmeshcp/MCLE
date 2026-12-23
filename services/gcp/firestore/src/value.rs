//! Firestore `Value`s in their JSON form: ordering, field paths and transforms.

use serde_json::{json, Map, Value};
use std::cmp::Ordering;

fn kind(v: &Value) -> &str {
    v.as_object()
        .and_then(|o| o.keys().next())
        .map(String::as_str)
        .unwrap_or("nullValue")
}

fn rank(v: &Value) -> u8 {
    match kind(v) {
        "nullValue" => 0,
        "booleanValue" => 1,
        "integerValue" | "doubleValue" => 2,
        "timestampValue" => 3,
        "stringValue" => 4,
        "bytesValue" => 5,
        "referenceValue" => 6,
        "geoPointValue" => 7,
        "arrayValue" => 8,
        _ => 9,
    }
}

pub fn number(v: &Value) -> Option<f64> {
    match kind(v) {
        "integerValue" => match &v["integerValue"] {
            Value::String(s) => s.parse().ok(),
            n => n.as_f64(),
        },
        "doubleValue" => match &v["doubleValue"] {
            Value::String(s) => match s.as_str() {
                "Infinity" => Some(f64::INFINITY),
                "-Infinity" => Some(f64::NEG_INFINITY),
                _ => Some(f64::NAN),
            },
            n => n.as_f64(),
        },
        _ => None,
    }
}

pub fn integer(v: &Value) -> Option<i64> {
    match &v["integerValue"] {
        Value::String(s) => s.parse().ok(),
        n => n.as_i64(),
    }
}

pub fn is_nan(v: &Value) -> bool {
    kind(v) == "doubleValue" && number(v).is_some_and(f64::is_nan)
}

fn array(v: &Value) -> Vec<Value> {
    v["arrayValue"]["values"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

pub(crate) fn timestamp_key(s: &str) -> (i128, String) {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .map(|t| (t.unix_timestamp_nanos(), String::new()))
        .unwrap_or((0, s.to_string()))
}

fn segments_of_reference(s: &str) -> Vec<&str> {
    s.split('/').collect()
}

/// Firestore's total order over values.
pub fn cmp(a: &Value, b: &Value) -> Ordering {
    let (ra, rb) = (rank(a), rank(b));
    if ra != rb {
        return ra.cmp(&rb);
    }
    match ra {
        1 => a["booleanValue"]
            .as_bool()
            .cmp(&b["booleanValue"].as_bool()),
        2 => {
            let (x, y) = (number(a).unwrap_or(f64::NAN), number(b).unwrap_or(f64::NAN));
            match (x.is_nan(), y.is_nan()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                _ => match (integer(a), integer(b)) {
                    (Some(i), Some(j)) => i.cmp(&j),
                    _ => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
                },
            }
        }
        3 => timestamp_key(a["timestampValue"].as_str().unwrap_or_default()).cmp(&timestamp_key(
            b["timestampValue"].as_str().unwrap_or_default(),
        )),
        4 => a["stringValue"].as_str().cmp(&b["stringValue"].as_str()),
        5 => {
            use base64::Engine as _;
            let d = |v: &Value| {
                base64::engine::general_purpose::STANDARD
                    .decode(v["bytesValue"].as_str().unwrap_or_default())
                    .unwrap_or_default()
            };
            d(a).cmp(&d(b))
        }
        6 => segments_of_reference(a["referenceValue"].as_str().unwrap_or_default()).cmp(
            &segments_of_reference(b["referenceValue"].as_str().unwrap_or_default()),
        ),
        7 => {
            let g = |v: &Value, k: &str| v["geoPointValue"][k].as_f64().unwrap_or(0.0);
            g(a, "latitude")
                .partial_cmp(&g(b, "latitude"))
                .unwrap_or(Ordering::Equal)
                .then(
                    g(a, "longitude")
                        .partial_cmp(&g(b, "longitude"))
                        .unwrap_or(Ordering::Equal),
                )
        }
        8 => {
            let (x, y) = (array(a), array(b));
            for (p, q) in x.iter().zip(&y) {
                let o = cmp(p, q);
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        9 => {
            let f = |v: &Value| {
                let mut e: Vec<(String, Value)> = v["mapValue"]["fields"]
                    .as_object()
                    .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default();
                e.sort_by(|p, q| p.0.cmp(&q.0));
                e
            };
            let (x, y) = (f(a), f(b));
            for ((k1, v1), (k2, v2)) in x.iter().zip(&y) {
                let o = k1.cmp(k2).then_with(|| cmp(v1, v2));
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        _ => Ordering::Equal,
    }
}

pub fn equal(a: &Value, b: &Value) -> bool {
    rank(a) == rank(b) && !is_nan(a) && !is_nan(b) && cmp(a, b) == Ordering::Equal
        || (kind(a) == "nullValue" && kind(b) == "nullValue")
}

/// Splits a field path (`a.b`, `` `x.y`.z ``) into its segments.
pub fn field_path(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = p.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' => quoted = !quoted,
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '.' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

pub fn get<'a>(fields: &'a Map<String, Value>, path: &[String]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let mut v = fields.get(first)?;
    for seg in rest {
        v = v["mapValue"]["fields"].get(seg)?;
    }
    Some(v)
}

pub fn set(fields: &mut Map<String, Value>, path: &[String], value: Value) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        fields.insert(first.clone(), value);
        return;
    }
    let entry = fields
        .entry(first.clone())
        .or_insert_with(|| json!({"mapValue": {"fields": {}}}));
    if kind(entry) != "mapValue" {
        *entry = json!({"mapValue": {"fields": {}}});
    }
    if !entry["mapValue"]["fields"].is_object() {
        entry["mapValue"]["fields"] = json!({});
    }
    if let Some(m) = entry["mapValue"]["fields"].as_object_mut() {
        set(m, rest, value);
    }
}

pub fn remove(fields: &mut Map<String, Value>, path: &[String]) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        fields.remove(first);
        return;
    }
    if let Some(m) = fields
        .get_mut(first)
        .and_then(|v| v["mapValue"]["fields"].as_object_mut())
    {
        remove(m, rest);
    }
}

/// Keeps only the fields under `paths`.
pub fn project(fields: &Map<String, Value>, paths: &[Vec<String>]) -> Map<String, Value> {
    let mut out = Map::new();
    for p in paths {
        if let Some(v) = get(fields, p) {
            set(&mut out, p, v.clone());
        }
    }
    out
}

/// Applies a field transform to the current value; returns the new value.
pub fn transform(current: Option<&Value>, t: &Value, now: &str) -> Result<Value, String> {
    if t.get("setToServerValue").is_some() {
        return Ok(json!({"timestampValue": now}));
    }
    if let Some(by) = t.get("increment") {
        let cur = current.filter(|c| number(c).is_some());
        return Ok(match (cur.and_then(integer), integer(by), cur) {
            (Some(a), Some(b), _) => json!({"integerValue": a.saturating_add(b).to_string()}),
            (_, Some(b), None) => json!({"integerValue": b.to_string()}),
            (_, _, None) => by.clone(),
            (_, _, Some(c)) => {
                json!({"doubleValue": number(c).unwrap_or(0.0) + number(by).unwrap_or(0.0)})
            }
        });
    }
    for (k, pick) in [("maximum", Ordering::Greater), ("minimum", Ordering::Less)] {
        if let Some(v) = t.get(k) {
            return Ok(match current.filter(|c| number(c).is_some()) {
                Some(c) if cmp(c, v) == pick || cmp(c, v) == Ordering::Equal => c.clone(),
                _ => v.clone(),
            });
        }
    }
    if let Some(v) = t.get("appendMissingElements") {
        let mut items = current.map(array).unwrap_or_default();
        for e in v["values"].as_array().into_iter().flatten() {
            if !items.iter().any(|x| equal(x, e)) {
                items.push(e.clone());
            }
        }
        return Ok(json!({"arrayValue": {"values": items}}));
    }
    if let Some(v) = t.get("removeAllFromArray") {
        let drop: Vec<Value> = v["values"].as_array().cloned().unwrap_or_default();
        let items: Vec<Value> = current
            .map(array)
            .unwrap_or_default()
            .into_iter()
            .filter(|x| !drop.iter().any(|d| equal(x, d)))
            .collect();
        return Ok(json!({"arrayValue": {"values": items}}));
    }
    Err("Unknown field transform.".into())
}

/// `true` when `v` is an array containing a value equal to `x`.
pub fn array_contains(v: &Value, x: &Value) -> bool {
    kind(v) == "arrayValue" && array(v).iter().any(|e| equal(e, x))
}

pub fn values_of(list: &Value) -> Vec<Value> {
    array(list)
}

pub fn same_class(a: &Value, b: &Value) -> bool {
    rank(a) == rank(b)
}

pub fn is_null(v: &Value) -> bool {
    kind(v) == "nullValue"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_and_paths() {
        assert_eq!(
            cmp(&json!({"integerValue": "2"}), &json!({"doubleValue": 1.5})),
            Ordering::Greater
        );
        assert_eq!(
            cmp(&json!({"nullValue": null}), &json!({"booleanValue": false})),
            Ordering::Less
        );
        assert!(equal(
            &json!({"integerValue": "1"}),
            &json!({"doubleValue": 1.0})
        ));
        assert_eq!(field_path("a.`b.c`.d"), vec!["a", "b.c", "d"]);
        let mut f = Map::new();
        set(&mut f, &field_path("x.y"), json!({"stringValue": "v"}));
        assert_eq!(
            get(&f, &field_path("x.y")),
            Some(&json!({"stringValue": "v"}))
        );
        let inc = transform(
            Some(&json!({"integerValue": "2"})),
            &json!({"increment": {"integerValue": "3"}}),
            "t",
        )
        .unwrap();
        assert_eq!(inc, json!({"integerValue": "5"}));
    }
}
