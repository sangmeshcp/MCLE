//! What the compiled expressions mean.

use super::expr::{self, error, Ex, Scope};
use mcle_engine_workflow::{too_deep, Env, ExecInfo, Expr, Vars, WorkflowError};
use serde_json::{json, Map, Value};

/// The longest list a `for` range expands to.
const MAX_RANGE: i64 = 10_000;

pub struct Dialect;

/// The error a failed HTTP call raises.
pub fn http_error(code: u16, body: Value, tag: &str) -> WorkflowError {
    let message = format!("HTTP server responded with error code {code}");
    WorkflowError {
        value: json!({
            "code": code, "body": body, "headers": {}, "message": message,
            "tags": [tag],
        }),
        ..WorkflowError::new(tag, message)
    }
}

/// The items of `for ... in` or `for ... range`.
fn items(s: &Scope, source: &Value) -> Result<Vec<Value>, WorkflowError> {
    if let Some(list) = source.get("in") {
        return s
            .value(list)?
            .as_array()
            .cloned()
            .ok_or_else(|| error("TypeError", "for needs a list; use keys() for a map"));
    }
    let range = s.value(&source["range"])?;
    let bounds = range
        .as_array()
        .filter(|a| a.len() == 2)
        .and_then(|a| Some((a[0].as_i64()?, a[1].as_i64()?)))
        .ok_or_else(|| error("TypeError", "range needs two integers"))?;
    if bounds.1.saturating_sub(bounds.0) >= MAX_RANGE {
        return Err(error("ResourceLimitError", "the range is too large"));
    }
    Ok((bounds.0..=bounds.1).map(Value::from).collect())
}

/// Writes `value` into the variable or member that `target` names.
fn assign(vars: &mut Vars, s: &[PathPart], value: Value) -> Result<(), WorkflowError> {
    let Some((PathPart::Key(root), rest)) = s.split_first() else {
        return Err(error("TypeError", "cannot assign that"));
    };
    if rest.is_empty() {
        vars.insert(root.clone(), value);
        return Ok(());
    }
    let mut at = vars
        .get_mut(root)
        .ok_or_else(|| error("KeyError", format!("variable '{root}' is not defined")))?;
    let (last, middle) = rest.split_last().unwrap_or((&PathPart::Index(0), rest));
    for part in middle {
        at = match (part, at) {
            (PathPart::Key(k), Value::Object(o)) => o
                .get_mut(k)
                .ok_or_else(|| error("KeyError", format!("key '{k}' was not found")))?,
            (PathPart::Index(i), Value::Array(a)) => a
                .get_mut(*i)
                .ok_or_else(|| error("IndexError", "list index out of range"))?,
            _ => return Err(error("TypeError", "cannot index that value")),
        };
    }
    match (last, at) {
        (PathPart::Key(k), Value::Object(o)) => {
            o.insert(k.clone(), value);
        }
        (PathPart::Index(i), Value::Array(a)) => match i.cmp(&a.len()) {
            std::cmp::Ordering::Less => a[*i] = value,
            std::cmp::Ordering::Equal => a.push(value),
            std::cmp::Ordering::Greater => {
                return Err(error("IndexError", "list index out of range"))
            }
        },
        _ => return Err(error("TypeError", "cannot assign into that value")),
    }
    Ok(())
}

enum PathPart {
    Key(String),
    Index(usize),
}

fn path(s: &Scope, e: &Ex, out: &mut Vec<PathPart>) -> Result<(), WorkflowError> {
    match e {
        Ex::Var(n) => out.push(PathPart::Key(n.clone())),
        Ex::Member(base, n) => {
            path(s, base, out)?;
            out.push(PathPart::Key(n.clone()));
        }
        Ex::Index(base, key) => {
            path(s, base, out)?;
            out.push(match s.eval(key)? {
                Value::String(k) => PathPart::Key(k),
                v => PathPart::Index(
                    v.as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| error("TypeError", "an index must be an integer or key"))?,
                ),
            });
        }
        _ => return Err(error("TypeError", "cannot assign that")),
    }
    Ok(())
}

fn http_retryable(kind: &str, e: &WorkflowError) -> bool {
    let code = e.value["code"].as_u64();
    let tag = e.error.as_str();
    match kind {
        "default" => {
            matches!(code, Some(429 | 502 | 503 | 504))
                || matches!(tag, "ConnectionError" | "TimeoutError")
        }
        _ => matches!(code, Some(429 | 503)) || tag == "ConnectionFailedError",
    }
}

/// Runs a predicate subworkflow: true only if it returns `true`.
fn custom(steps: &Value, param: &str, e: &WorkflowError) -> bool {
    let info = ExecInfo {
        id: String::new(),
        name: String::new(),
        uid: String::new(),
        input: Value::Null,
        role: String::new(),
        start_ms: 0,
        depth: 0,
        meta: Value::Null,
    };
    let mut vars = Map::new();
    vars.insert(param.into(), e.value.clone());
    let list = steps.as_array().cloned().unwrap_or_default();
    let body = |i: usize| list.get(i).and_then(|s| s.as_object()?.values().next());
    let find = |name: &str| {
        list.iter()
            .position(|s| s.as_object().is_some_and(|o| o.contains_key(name)))
    };
    let env_vars = Map::new();
    let env = Env {
        data: &Value::Null,
        result: None,
        error: None,
        vars: &env_vars,
        exec: &info,
        step: "",
        entered_ms: 0,
        retry_count: 0,
        token: None,
        item: None,
        now_ms: 0,
        seed: [0; 32],
    };
    let mut i = 0;
    for _ in 0..200 {
        let Some(step) = body(i) else { break };
        let mut branch = step.clone();
        if let Some(conditions) = step["switch"].as_array() {
            let hit = conditions.iter().find(|c| {
                Scope::new(&env, &vars).value(&c["condition"]).ok() == Some(Value::Bool(true))
            });
            match hit {
                Some(c) => branch = c.clone(),
                None => branch = json!({ "next": step["next"] }),
            }
        }
        for item in branch["assign"].as_array().into_iter().flatten() {
            for (k, v) in item.as_object().into_iter().flatten() {
                let Ok(v) = Scope::new(&env, &vars).value(v) else {
                    return false;
                };
                if too_deep(&v) {
                    return false;
                }
                vars.insert(k.clone(), v);
            }
        }
        if let Some(r) = branch.get("return") {
            return Scope::new(&env, &vars).value(r).ok() == Some(Value::Bool(true));
        }
        i = match branch["next"].as_str() {
            Some("end") => break,
            Some(n) => match find(n) {
                Some(i) => i,
                None => break,
            },
            None => i + 1,
        };
    }
    false
}

impl mcle_engine_workflow::Dialect for Dialect {
    fn eval(&self, e: &Expr, env: &Env<'_>) -> Result<Value, WorkflowError> {
        let s = Scope::new(env, env.vars);
        Ok(match e["op"].as_str().unwrap_or_default() {
            "value" => s.value(&e["v"])?,
            "condition" => match s.value(&e["v"])? {
                v @ Value::Bool(_) => v,
                _ => return Err(error("TypeError", "a condition must be a boolean")),
            },
            "for_more" => {
                let state = &env.vars[e["state"].as_str().unwrap_or_default()];
                let at = state["at"].as_u64().unwrap_or(0);
                json!((at as usize) < state["items"].as_array().map_or(0, Vec::len))
            }
            "args" => {
                let mut vars = Map::new();
                for p in e["params"].as_array().into_iter().flatten() {
                    let (name, default) = match p {
                        Value::Object(o) => o
                            .iter()
                            .next()
                            .map_or((String::new(), Value::Null), |(k, v)| {
                                (k.clone(), v.clone())
                            }),
                        v => (v.as_str().unwrap_or_default().into(), Value::Null),
                    };
                    let value = match e["args"].get(&name) {
                        Some(v) => s.value(v)?,
                        None => default,
                    };
                    vars.insert(name, value);
                }
                Value::Object(vars)
            }
            "raise" => {
                let v = s.value(&e["v"])?;
                let tag = v["tags"][0].as_str().unwrap_or("Error");
                let cause = match &v {
                    Value::String(s) => s.clone(),
                    v => v["message"]
                        .as_str()
                        .map_or_else(|| v.to_string(), str::to_string),
                };
                json!({ "error": tag, "cause": cause, "value": v })
            }
            "sleep" => {
                let seconds = s.value(&e["seconds"])?;
                let n = seconds
                    .as_f64()
                    .filter(|n| (0.0..=31_536_000.0).contains(n))
                    .ok_or_else(|| error("ValueError", "seconds must be between 0 and 31536000"))?;
                json!({ "ms": (n * 1000.0) as u64 })
            }
            "sleep_until" => {
                let time = s.value(&e["time"])?;
                let at = s.call("time.parse", &[time])?;
                json!({ "at_ms": (at.as_f64().unwrap_or(0.0) * 1000.0) as i64 })
            }
            "items" => Value::Array(items(&s, &e["source"])?),
            "select" => env.item.map_or(Value::Null, |(_, v)| v.clone()),
            "noop" => env.data.clone(),
            other => return Err(error("SyntaxError", format!("unknown operation {other}"))),
        })
    }

    fn apply(&self, e: &Expr, env: &Env<'_>, vars: &mut Vars) -> Result<Value, WorkflowError> {
        let text = |k: &str| e[k].as_str().unwrap_or_default().to_string();
        match e["op"].as_str().unwrap_or_default() {
            "noop" => {}
            "assign" => {
                for item in e["items"].as_array().into_iter().flatten() {
                    let target = expr::parse(item[0].as_str().unwrap_or_default())
                        .map_err(|m| error("SyntaxError", m))?;
                    let s = Scope::new(env, vars);
                    let value = s.value(&item[1])?;
                    let mut parts = Vec::new();
                    path(&s, &target, &mut parts)?;
                    assign(vars, &parts, value)?;
                    // Each assignment can wrap the last one's value once more.
                    if let Some(PathPart::Key(root)) = parts.first() {
                        if vars.get(root).is_some_and(too_deep) {
                            return Err(self.limit_error("nesting"));
                        }
                    }
                }
            }
            "store" => {
                vars.insert(text("var"), env.result.cloned().unwrap_or_default());
            }
            "catch" => {
                let value = env.error.map_or(Value::Null, |x| match &x.value {
                    Value::Null => json!({ "message": x.cause, "tags": [x.error] }),
                    v => v.clone(),
                });
                vars.insert(text("as"), value);
            }
            "function" => {
                let s = Scope::new(env, vars);
                let args = e["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| s.value(a))
                    .collect::<Result<Vec<_>, _>>()?;
                let out = s.call(&text("name"), &args)?;
                if let Some(var) = e["var"].as_str() {
                    vars.insert(var.into(), out);
                }
            }
            "log" => {
                let args = Scope::new(env, vars).value(&e["args"])?;
                tracing::info!(execution = %env.exec.id, "sys.log {args}");
            }
            "params" => {
                let value = match &env.exec.input {
                    Value::Null => e["default"].clone(),
                    v => v.clone(),
                };
                vars.insert(text("var"), value);
            }
            "for_init" => {
                let list = items(&Scope::new(env, vars), &e["source"])?;
                vars.insert(text("state"), json!({ "items": list, "at": 0 }));
            }
            "for_take" => {
                let state = text("state");
                let at = vars[&state]["at"].as_u64().unwrap_or(0);
                let item = vars[&state]["items"][at as usize].clone();
                vars.insert(text("value"), item);
                if let Some(i) = e["index"].as_str() {
                    vars.insert(i.into(), json!(at));
                }
                if let Some(s) = vars.get_mut(&state) {
                    s["at"] = json!(at + 1);
                }
            }
            "item" => {
                if let Some((i, v)) = env.item {
                    vars.insert(text("value"), v.clone());
                    if let Some(index) = e["index"].as_str() {
                        vars.insert(index.into(), json!(i));
                    }
                }
            }
            other => return Err(error("SyntaxError", format!("unknown operation {other}"))),
        }
        Ok(env.data.clone())
    }

    fn matches(&self, predicate: &Value, e: &WorkflowError) -> bool {
        if predicate["all"] == true {
            return true;
        }
        if let Some(kind) = predicate["http"].as_str() {
            return http_retryable(kind, e);
        }
        custom(
            &predicate["custom"],
            predicate["param"].as_str().unwrap_or_default(),
            e,
        )
    }

    fn limit_error(&self, what: &str) -> WorkflowError {
        error(
            "ResourceLimitError",
            format!("the {what} limit was reached"),
        )
    }

    fn timeout_error(&self, _heartbeat: bool) -> WorkflowError {
        error("TimeoutError", "the execution timed out")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use mcle_engine_workflow::Dialect as _;

    /// One `assign` step can wrap a value once per assignment.
    #[test]
    fn assignments_that_nest_too_deeply_are_refused() {
        let exec = ExecInfo {
            id: String::new(),
            name: String::new(),
            uid: String::new(),
            input: Value::Null,
            role: String::new(),
            start_ms: 0,
            depth: 0,
            meta: Value::Null,
        };
        let wrap = format!("${{{}x{}}}", "[".repeat(30), "]".repeat(30));
        let mut items = vec![json!(["x", 1])];
        items.extend(std::iter::repeat_n(json!(["x", wrap]), 50));
        let mut vars = Map::new();
        let env_vars = Map::new();
        let env = Env {
            data: &Value::Null,
            result: None,
            error: None,
            vars: &env_vars,
            exec: &exec,
            step: "",
            entered_ms: 0,
            retry_count: 0,
            token: None,
            item: None,
            now_ms: 0,
            seed: [0; 32],
        };
        let step = json!({ "op": "assign", "items": items });
        let e = Dialect.apply(&step, &env, &mut vars).unwrap_err();
        assert_eq!(e.error, "ResourceLimitError");
    }
}
