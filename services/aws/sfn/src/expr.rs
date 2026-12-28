//! How compiled ASL expressions are evaluated: paths, payload templates, the I/O processing
//! fields and Choice rules.

use crate::{intrinsics, jsonpath, states};
use mcle_engine_workflow::{Dialect, Env, Vars, WorkflowError};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub struct Asl;

pub fn rfc3339(ms: i64) -> String {
    let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.millisecond()
    )
}

pub fn parse_time(s: &str) -> Option<i64> {
    let t = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()?;
    i64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok()
}

fn runtime(cause: String) -> WorkflowError {
    WorkflowError::fatal("States.Runtime", cause)
}

pub fn context_object(env: &Env<'_>) -> Value {
    let x = env.exec;
    let mut o = json!({
        "Execution": {
            "Id": x.id, "Input": x.input, "Name": x.name, "RoleArn": x.role,
            "StartTime": rfc3339(x.start_ms),
            "RedriveCount": x.meta["redriveCount"].as_u64().unwrap_or(0),
        },
        "State": {
            "Name": env.step, "EnteredTime": rfc3339(env.entered_ms),
            "RetryCount": env.retry_count,
        },
        "StateMachine": {
            "Id": x.meta["stateMachineArn"], "Name": x.meta["stateMachineName"],
        },
    });
    if let Some(token) = env.token {
        o["Task"] = json!({ "Token": token });
    }
    if let Some((index, value)) = env.item {
        o["Map"] = json!({ "Item": { "Index": index, "Value": value } });
    }
    o
}

/// One evaluation: the environment plus the value `$` stands for.
struct Scope<'a, 'e> {
    env: &'a Env<'e>,
    root: &'a Value,
    vars: &'a Vars,
    /// Salts random intrinsics so two in one template differ.
    calls: std::cell::Cell<u32>,
}

impl<'a, 'e> Scope<'a, 'e> {
    fn new(env: &'a Env<'e>, root: &'a Value) -> Self {
        Scope {
            env,
            root,
            vars: env.vars,
            calls: std::cell::Cell::new(0),
        }
    }

    fn find(&self, path: &str) -> Result<Option<Value>, WorkflowError> {
        let p = jsonpath::parse(path).map_err(runtime)?;
        Ok(match (&p.variable, p.context) {
            (_, true) => p.read(&context_object(self.env)),
            (Some(v), _) => self.vars.get(v).and_then(|v| p.read(v)),
            (None, _) => p.read(self.root),
        })
    }

    fn path(&self, path: &str, field: &str) -> Result<Value, WorkflowError> {
        self.find(path)?.ok_or_else(|| {
            runtime(format!(
                "An error occurred while executing the state '{}'. The JSONPath '{path}' \
                 specified for the field '{field}' could not be found in the input '{}'",
                self.env.step,
                excerpt(self.root)
            ))
        })
    }

    fn term(&self, t: &intrinsics::Term) -> Result<Value, WorkflowError> {
        match t {
            intrinsics::Term::Literal(v) => Ok(v.clone()),
            intrinsics::Term::Path(p) => self.path(p, "intrinsic function"),
            intrinsics::Term::Call(name, args) => {
                let args = args
                    .iter()
                    .map(|a| self.term(a))
                    .collect::<Result<Vec<_>, _>>()?;
                self.calls.set(self.calls.get() + 1);
                let mut h = Sha256::new();
                h.update(self.env.seed);
                h.update(self.calls.get().to_le_bytes());
                intrinsics::call(name, &args, &h.finalize().into()).map_err(|m| {
                    WorkflowError::new(
                        "States.IntrinsicFailure",
                        format!(
                            "An error occurred while executing the state '{}'. The function \
                             '{name}' failed: {m}",
                            self.env.step
                        ),
                    )
                })
            }
        }
    }

    /// A payload template: keys ending `.$` are paths or intrinsic functions.
    fn template(&self, t: &Value) -> Result<Value, WorkflowError> {
        Ok(match t {
            Value::Object(o) => {
                let mut out = Map::new();
                for (k, v) in o {
                    match (k.strip_suffix(".$"), v.as_str()) {
                        (Some(name), Some(expr)) => {
                            let v = if expr.starts_with('$') {
                                self.path(expr, k)?
                            } else {
                                self.term(&intrinsics::parse(expr).map_err(runtime)?)?
                            };
                            out.insert(name.to_string(), v);
                        }
                        _ => {
                            out.insert(k.clone(), self.template(v)?);
                        }
                    }
                }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(
                a.iter()
                    .map(|v| self.template(v))
                    .collect::<Result<_, _>>()?,
            ),
            v => v.clone(),
        })
    }
}

fn excerpt(v: &Value) -> String {
    let s = v.to_string();
    match s.char_indices().nth(1000) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

/// `InputPath` and `OutputPath`: absent means `$`, null means `{}`.
fn filter(spec: &Value, key: &str, root: &Value, env: &Env<'_>) -> Result<Value, WorkflowError> {
    match spec.get(key) {
        None => Ok(root.clone()),
        Some(Value::Null) => Ok(json!({})),
        Some(p) => Scope::new(env, root).path(
            p.as_str().unwrap_or("$"),
            if key == "ip" {
                "InputPath"
            } else {
                "OutputPath"
            },
        ),
    }
}

/// Writes `value` at the reference path `path` of `into`.
fn result_path(into: &Value, path: &str, value: Value) -> Result<Value, WorkflowError> {
    let fail = || {
        WorkflowError::new(
            "States.ResultPathMatchFailure",
            format!(
                "Unable to apply ResultPath '{path}' to the input {}",
                excerpt(into)
            ),
        )
    };
    let p = jsonpath::parse(path).map_err(|_| fail())?;
    let mut out = into.clone();
    let mut at = &mut out;
    for s in &p.segments {
        at = match s {
            jsonpath::Segment::Child(k) => {
                if at.is_null() {
                    *at = json!({});
                }
                at.as_object_mut()
                    .ok_or_else(fail)?
                    .entry(k.clone())
                    .or_insert(Value::Null)
            }
            jsonpath::Segment::Index(i) => {
                let a = at.as_array_mut().ok_or_else(fail)?;
                let i = if *i < 0 { *i + a.len() as i64 } else { *i };
                usize::try_from(i)
                    .ok()
                    .and_then(|i| a.get_mut(i))
                    .ok_or_else(fail)?
            }
            _ => return Err(fail()),
        };
    }
    *at = value;
    Ok(out)
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// One Choice rule against `root`.
fn rule(r: &Value, s: &Scope<'_, '_>) -> Result<bool, WorkflowError> {
    if let Some(all) = r.get("And").and_then(Value::as_array) {
        for x in all {
            if !rule(x, s)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let Some(any) = r.get("Or").and_then(Value::as_array) {
        for x in any {
            if rule(x, s)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if let Some(x) = r.get("Not") {
        return Ok(!rule(x, s)?);
    }
    let var = r["Variable"].as_str().unwrap_or("$");
    let found = s.find(var)?;
    if let Some(want) = r.get("IsPresent") {
        return Ok(found.is_some() == (want == &Value::Bool(true)));
    }
    let Some(v) = found else {
        return Err(runtime(format!(
            "Invalid path '{var}': The choice state's condition path references an invalid value."
        )));
    };
    let Some((op, expected)) = r.as_object().and_then(|o| {
        o.iter()
            .find(|(k, _)| !matches!(k.as_str(), "Variable" | "Next" | "Assign" | "Comment"))
    }) else {
        return Ok(false);
    };
    let (op, expected) = match op.strip_suffix("Path") {
        Some(base) => (base, s.path(expected.as_str().unwrap_or("$"), op)?),
        None => (op.as_str(), expected.clone()),
    };
    let flag = expected == Value::Bool(true);
    let strings = || Some((v.as_str()?, expected.as_str()?));
    let numbers = || Some((number(&v)?, number(&expected)?));
    let times = || Some((parse_time(v.as_str()?)?, parse_time(expected.as_str()?)?));
    Ok(match op {
        "IsNull" => v.is_null() == flag,
        "IsNumeric" => v.is_number() == flag,
        "IsString" => v.is_string() == flag,
        "IsBoolean" => v.is_boolean() == flag,
        "IsTimestamp" => v.as_str().and_then(parse_time).is_some() == flag,
        "BooleanEquals" => v.is_boolean() && v == expected,
        "StringMatches" => strings().is_some_and(|(v, p)| wildcard(p, v)),
        "StringEquals" => strings().is_some_and(|(a, b)| a == b),
        "StringLessThan" => strings().is_some_and(|(a, b)| a < b),
        "StringGreaterThan" => strings().is_some_and(|(a, b)| a > b),
        "StringLessThanEquals" => strings().is_some_and(|(a, b)| a <= b),
        "StringGreaterThanEquals" => strings().is_some_and(|(a, b)| a >= b),
        "NumericEquals" => numbers().is_some_and(|(a, b)| a == b),
        "NumericLessThan" => numbers().is_some_and(|(a, b)| a < b),
        "NumericGreaterThan" => numbers().is_some_and(|(a, b)| a > b),
        "NumericLessThanEquals" => numbers().is_some_and(|(a, b)| a <= b),
        "NumericGreaterThanEquals" => numbers().is_some_and(|(a, b)| a >= b),
        "TimestampEquals" => times().is_some_and(|(a, b)| a == b),
        "TimestampLessThan" => times().is_some_and(|(a, b)| a < b),
        "TimestampGreaterThan" => times().is_some_and(|(a, b)| a > b),
        "TimestampLessThanEquals" => times().is_some_and(|(a, b)| a <= b),
        "TimestampGreaterThanEquals" => times().is_some_and(|(a, b)| a >= b),
        _ => false,
    })
}

/// `StringMatches`: `*` matches any run; `\*` and `\\` are literals.
fn wildcard(pattern: &str, value: &str) -> bool {
    let mut p: Vec<Option<char>> = Vec::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '*' => p.push(None),
            '\\' => p.push(Some(chars.next().unwrap_or('\\'))),
            c => p.push(Some(c)),
        }
    }
    let v: Vec<char> = value.chars().collect();
    let (mut pi, mut vi, mut star, mut mark) = (0, 0, None, 0);
    while vi < v.len() {
        if p.get(pi) == Some(&Some(v[vi])) {
            pi += 1;
            vi += 1;
        } else if p.get(pi) == Some(&None) {
            star = Some(pi);
            mark = vi;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            vi = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(Option::is_none)
}

/// Evaluates `Assign` against `root` and stores the results.
fn assign(spec: &Value, root: &Value, env: &Env<'_>, vars: &mut Vars) -> Result<(), WorkflowError> {
    let Some(a) = spec.get("assign").filter(|a| !a.is_null()) else {
        return Ok(());
    };
    // Every value sees the variables as they were before the step.
    if let Value::Object(o) = Scope::new(env, root).template(a)? {
        vars.extend(o);
    }
    Ok(())
}

fn error_output(e: &WorkflowError) -> Value {
    json!({ "Error": e.error, "Cause": e.cause })
}

impl Dialect for Asl {
    fn eval(&self, e: &Value, env: &Env<'_>) -> Result<Value, WorkflowError> {
        // The input of a distributed Map's task: see `map::task_input`.
        if e["k"] == "map_input" {
            let data = match e["q"] == "n" {
                true => env.data.clone(),
                false => filter(e, "ip", env.data, env)?,
            };
            return Ok(crate::map::task_input(env, data));
        }
        if e["q"] == "n" {
            return states::eval(e, env, context_object(env));
        }
        let scope = Scope::new(env, env.data);
        match e["k"].as_str().unwrap_or_default() {
            // A state's effective input: InputPath, then Parameters.
            "input" => {
                let input = filter(e, "ip", env.data, env)?;
                match e.get("params") {
                    Some(t) => Scope::new(env, &input).template(t),
                    None => Ok(input),
                }
            }
            "rule" => {
                let input = filter(e, "ip", env.data, env)?;
                rule(&e["rule"], &Scope::new(env, &input)).map(Value::Bool)
            }
            "path" => scope.path(e["path"].as_str().unwrap_or("$"), "ItemsPath"),
            "selector" => match e.get("sel") {
                Some(t) => scope.template(t),
                None => Ok(env.item.map_or(Value::Null, |(_, v)| v.clone())),
            },
            "literal" => Ok(e["n"].clone()),
            "number" => {
                let p = e["path"].as_str().unwrap_or("$");
                scope.path(p, "MaxConcurrencyPath")
            }
            // A duration in seconds, as milliseconds.
            "seconds" | "until" => {
                let input = filter(e, "ip", env.data, env)?;
                let scope = Scope::new(env, &input);
                if let Some(s) = e.get("s") {
                    return Ok(json!({ "ms": s.as_u64().unwrap_or(0).saturating_mul(1000) }));
                }
                if let Some(t) = e["t"].as_str() {
                    return Ok(json!({ "at_ms": parse_time(t).unwrap_or(0) }));
                }
                if let Some(p) = e["sp"].as_str() {
                    let v = scope.path(p, "SecondsPath")?;
                    let n = v.as_f64().filter(|n| *n >= 0.0).ok_or_else(|| {
                        runtime(format!("The SecondsPath {p} did not select a number"))
                    })?;
                    return Ok(json!({ "ms": (n * 1000.0) as u64 }));
                }
                let p = e["tp"].as_str().unwrap_or("$");
                let v = scope.path(p, "TimestampPath")?;
                let at = v.as_str().and_then(parse_time).ok_or_else(|| {
                    runtime(format!("The TimestampPath {p} did not select a timestamp"))
                })?;
                Ok(json!({ "at_ms": at }))
            }
            "fail" => {
                let text = |lit: &str, path: &str| -> Result<Value, WorkflowError> {
                    match e[path].as_str() {
                        Some(p) if p.starts_with('$') => scope.path(p, path),
                        Some(f) => scope.term(&intrinsics::parse(f).map_err(runtime)?),
                        None => Ok(e[lit].clone()),
                    }
                };
                Ok(json!({ "error": text("e", "ep")?, "cause": text("c", "cp")? }))
            }
            _ => Err(runtime("MCLE: unknown expression".into())),
        }
    }

    fn apply(&self, e: &Value, env: &Env<'_>, vars: &mut Vars) -> Result<Value, WorkflowError> {
        if e["q"] == "n" {
            return states::apply(e, env, context_object(env), vars);
        }
        if let Some(error) = env.error {
            // A Catch: the error output lands at ResultPath of the state input.
            let out = error_output(error);
            assign(e, &out, env, vars)?;
            return match e.get("rp") {
                Some(Value::Null) => Ok(env.data.clone()),
                Some(p) => result_path(env.data, p.as_str().unwrap_or("$"), out),
                None => Ok(out),
            };
        }
        let input = filter(e, "ip", env.data, env)?;
        // The state's result: a task's, a Pass `Result`, or the effective input itself.
        let result = match env.result {
            Some(r) => match e.get("rs") {
                Some(t) => Scope::new(env, r).template(t)?,
                None => r.clone(),
            },
            None => match e.get("result") {
                Some(r) => r.clone(),
                None => match e.get("params") {
                    Some(t) => Scope::new(env, &input).template(t)?,
                    None => input.clone(),
                },
            },
        };
        assign(e, &result, env, vars)?;
        let combined = match e.get("rp") {
            Some(Value::Null) => env.data.clone(),
            Some(p) => result_path(env.data, p.as_str().unwrap_or("$"), result)?,
            // Choice and Wait have no result: their effective input passes through.
            None => result,
        };
        filter(e, "op", &combined, env)
    }

    fn matches(&self, predicate: &Value, e: &WorkflowError) -> bool {
        predicate
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|name| match name {
                "States.ALL" => e.error != "States.DataLimitExceeded",
                "States.TaskFailed" => {
                    e.error != "States.Timeout" && e.error != "States.DataLimitExceeded"
                }
                n => n == e.error,
            })
    }

    fn limit_error(&self, what: &str) -> WorkflowError {
        match what {
            "events" => WorkflowError::fatal(
                "States.Runtime",
                "The execution reached the maximum number of history events (25000).",
            ),
            "history" => WorkflowError::fatal(
                "States.Runtime",
                "MCLE: the execution reached the history size limit (32 MiB).",
            ),
            "frames" => WorkflowError::fatal(
                "States.Runtime",
                "MCLE: the execution has too many concurrent branches.",
            ),
            _ => WorkflowError::new(
                "States.DataLimitExceeded",
                "The state/task returned a result with a size exceeding the maximum number of \
                 bytes service limit.",
            ),
        }
    }

    fn timeout_error(&self, heartbeat: bool) -> WorkflowError {
        if heartbeat {
            WorkflowError::new("States.HeartbeatTimeout", "")
        } else {
            WorkflowError::new("States.Timeout", "")
        }
    }
}
