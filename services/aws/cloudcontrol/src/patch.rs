//! JSON Patch (RFC 6902).

use serde_json::Value;

fn tokens(path: &str) -> Result<Vec<String>, String> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    path.strip_prefix('/')
        .map(|p| {
            p.split('/')
                .map(|t| t.replace("~1", "/").replace("~0", "~"))
                .collect()
        })
        .ok_or_else(|| format!("invalid path {path}"))
}

fn index(token: &str, length: usize) -> Option<usize> {
    if token.len() > 1 && token.starts_with('0') {
        return None;
    }
    token.parse().ok().filter(|i| *i <= length)
}

fn parent<'a>(doc: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    path.iter().try_fold(doc, |v, t| match v {
        Value::Object(o) => o.get_mut(t),
        Value::Array(a) => {
            let i = index(t, a.len())?;
            a.get_mut(i)
        }
        _ => None,
    })
}

fn add(doc: &mut Value, path: &[String], value: Value) -> Option<()> {
    let (last, head) = path.split_last()?;
    match parent(doc, head)? {
        Value::Object(o) => {
            o.insert(last.clone(), value);
        }
        Value::Array(a) => {
            let at = match last.as_str() {
                "-" => a.len(),
                t => index(t, a.len())?,
            };
            a.insert(at, value);
        }
        _ => return None,
    }
    Some(())
}

fn remove(doc: &mut Value, path: &[String]) -> Option<Value> {
    let (last, head) = path.split_last()?;
    match parent(doc, head)? {
        Value::Object(o) => o.remove(last),
        Value::Array(a) => {
            let i = index(last, a.len()).filter(|i| *i < a.len())?;
            Some(a.remove(i))
        }
        _ => None,
    }
}

/// The operations of a patch document, each with the paths it writes.
pub(crate) fn parse(document: &str) -> Result<Vec<Value>, String> {
    let ops: Vec<Value> = serde_json::from_str(document)
        .map_err(|_| "PatchDocument is not a JSON array".to_string())?;
    for op in &ops {
        let name = op["op"].as_str().unwrap_or_default();
        if !["add", "remove", "replace", "move", "copy", "test"].contains(&name) {
            return Err(format!("unknown patch operation {name}"));
        }
        let path = op["path"].as_str().ok_or("a patch operation has no path")?;
        tokens(path)?;
        if ["add", "replace", "test"].contains(&name) && op.get("value").is_none() {
            return Err(format!("{name} needs a value"));
        }
        if ["move", "copy"].contains(&name) {
            tokens(op["from"].as_str().ok_or("move and copy need from")?)?;
        }
    }
    Ok(ops)
}

/// The top-level properties a patch would change.
pub(crate) fn written(ops: &[Value]) -> Vec<String> {
    ops.iter()
        .filter(|o| o["op"] != "test")
        .flat_map(|o| {
            let from = (o["op"] == "move").then(|| o["from"].as_str()).flatten();
            [o["path"].as_str(), from]
        })
        .flatten()
        .filter_map(|p| tokens(p).ok()?.into_iter().next())
        .collect()
}

pub(crate) fn apply(doc: &mut Value, ops: &[Value]) -> Result<(), String> {
    for op in ops {
        let name = op["op"].as_str().unwrap_or_default();
        let shown = op["path"].as_str().unwrap_or_default();
        let path = tokens(shown)?;
        let from = tokens(op["from"].as_str().unwrap_or_default())?;
        let done = match name {
            "add" => add(doc, &path, op["value"].clone()),
            "remove" => remove(doc, &path).map(drop),
            "replace" => remove(doc, &path).and_then(|_| add(doc, &path, op["value"].clone())),
            "move" => remove(doc, &from).and_then(|v| add(doc, &path, v)),
            "copy" => parent(doc, &from)
                .map(|v| v.clone())
                .and_then(|v| add(doc, &path, v)),
            _ => parent(doc, &path)
                .filter(|v| **v == op["value"])
                .map(|_| ()),
        };
        done.ok_or_else(|| format!("{name} {shown} does not apply to the resource"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn operations_apply_in_order() {
        let mut doc = json!({"a": [1, 2], "b": {"c/d": 3}});
        let ops = parse(
            r#"[{"op":"test","path":"/a/0","value":1},{"op":"add","path":"/a/-","value":4},
                {"op":"replace","path":"/b/c~1d","value":5},{"op":"move","from":"/a/0","path":"/e"},
                {"op":"remove","path":"/a/0"}]"#,
        )
        .unwrap_or_default();
        assert_eq!(apply(&mut doc, &ops), Ok(()));
        assert_eq!(doc, json!({"a": [4], "b": {"c/d": 5}, "e": 1}));
        assert_eq!(written(&ops), ["a", "b", "e", "a", "a"]);
        let missing = parse(r#"[{"op":"remove","path":"/nope"}]"#).unwrap_or_default();
        assert!(apply(&mut doc, &missing).is_err());
    }
}
