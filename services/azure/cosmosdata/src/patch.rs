//! Partial document updates: `add`, `set`, `replace`, `remove`, `incr` and `move` at JSON
//! Pointer paths.

use serde_json::{json, Value};

fn segments(path: &str) -> Result<Vec<String>, String> {
    let p = path
        .strip_prefix('/')
        .ok_or_else(|| format!("Invalid path {path}: a path must start with '/'."))?;
    Ok(p.split('/')
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect())
}

fn parent<'a>(doc: &'a mut Value, segs: &[String]) -> Result<&'a mut Value, String> {
    let mut cur = doc;
    for s in segs {
        cur = match cur {
            Value::Object(o) => o.get_mut(s),
            Value::Array(a) => s.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
            _ => None,
        }
        .ok_or_else(|| format!("The path /{} does not exist.", segs.join("/")))?;
    }
    Ok(cur)
}

fn remove(doc: &mut Value, path: &str) -> Result<Value, String> {
    let segs = segments(path)?;
    let (last, init) = segs
        .split_last()
        .ok_or("Cannot remove the document root.")?;
    match parent(doc, init)? {
        Value::Object(o) => o
            .remove(last)
            .ok_or_else(|| format!("The path {path} does not exist.")),
        Value::Array(a) => match last.parse::<usize>() {
            Ok(i) if i < a.len() => Ok(a.remove(i)),
            _ => Err(format!("The path {path} does not exist.")),
        },
        _ => Err(format!("The path {path} does not exist.")),
    }
}

fn put(doc: &mut Value, path: &str, value: Value, op: &str) -> Result<(), String> {
    let segs = segments(path)?;
    let (last, init) = segs
        .split_last()
        .ok_or("Cannot replace the document root.")?;
    match parent(doc, init)? {
        Value::Object(o) => {
            if op == "replace" && !o.contains_key(last) {
                return Err(format!("The path {path} does not exist."));
            }
            o.insert(last.clone(), value);
            Ok(())
        }
        Value::Array(a) => {
            let i = if last == "-" {
                a.len()
            } else {
                last.parse::<usize>()
                    .map_err(|_| format!("Invalid array index in {path}."))?
            };
            match op {
                "add" if i <= a.len() => a.insert(i, value),
                "set" | "replace" if i < a.len() => a[i] = value,
                "set" if i == a.len() => a.push(value),
                _ => return Err(format!("Array index out of range in {path}.")),
            }
            Ok(())
        }
        _ => Err(format!("The path {path} does not exist.")),
    }
}

/// Past the service's limit on nesting. The walk is iterative.
pub fn too_deep(doc: &Value) -> bool {
    const MAX: usize = 120;
    let mut open = vec![(doc, 1)];
    while let Some((v, depth)) = open.pop() {
        if depth > MAX {
            return true;
        }
        match v {
            Value::Array(a) => open.extend(a.iter().map(|v| (v, depth + 1))),
            Value::Object(o) => open.extend(o.values().map(|v| (v, depth + 1))),
            _ => {}
        }
    }
    false
}

pub fn apply(doc: &mut Value, op: &Value) -> Result<(), String> {
    let kind = op["op"].as_str().unwrap_or_default().to_ascii_lowercase();
    let path = op["path"]
        .as_str()
        .ok_or("A patch operation needs a path.")?;
    let value = op.get("value").cloned();
    match kind.as_str() {
        "add" | "set" | "replace" => put(doc, path, value.unwrap_or(Value::Null), &kind),
        "remove" => remove(doc, path).map(|_| ()),
        "incr" => {
            let by = value
                .as_ref()
                .and_then(Value::as_f64)
                .ok_or("incr needs a numeric value.")?;
            let segs = segments(path)?;
            let current = parent(doc, &segs).ok().cloned();
            let next = match current {
                None => value.unwrap_or(json!(0)),
                Some(Value::Number(n)) => {
                    match (n.as_i64(), value.as_ref().and_then(Value::as_i64)) {
                        (Some(a), Some(b)) => json!(a + b),
                        _ => crate::sql::number(n.as_f64().unwrap_or(0.0) + by),
                    }
                }
                Some(_) => return Err(format!("The value at {path} is not a number.")),
            };
            put(doc, path, next, "set")
        }
        "move" => {
            let from = op["from"].as_str().ok_or("move needs a from path.")?;
            let v = remove(doc, from)?;
            put(doc, path, v, "set")
        }
        k => Err(format!("Unknown patch operation {k}.")),
    }
}
