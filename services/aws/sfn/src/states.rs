//! JSONata as Step Functions uses it: `{% %}` strings, the `$states` variable, the functions the
//! service adds, and the checks made when a definition is created.

use crate::jsonata::{self, Builtin, Error, Evaluator, Extensions, Kind, Limits, Node, Val};
use mcle_engine_workflow::{Env, Vars, WorkflowError};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

pub const QUERY_ERROR: &str = "States.QueryEvaluationError";

/// Longest one field's expressions may take together.
const TEMPLATE_TIME: Duration = Duration::from_secs(3);
/// Most items `$range` makes.
const MAX_RANGE: f64 = 1000.0;

/// The expression inside `{% %}`.
pub fn expression(s: &str) -> Option<&str> {
    s.strip_prefix("{%")?.strip_suffix("%}")
}

fn bad_argument(function: &str, why: &str) -> Error {
    Error::new("T0410", format!("{function}: {why}"))
}

fn arg(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or_default()
}

fn partition(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let array = arg(&args, 0);
    if array.is_undef() {
        return Ok(Val::Undef);
    }
    let size = arg(&args, 1)
        .as_num()
        .map(f64::floor)
        .filter(|n| *n >= 1.0)
        .ok_or_else(|| bad_argument("$partition", "the chunk size must be a positive integer"))?;
    ev.charge(array.items().len() as u64)?;
    let chunks = array
        .items()
        .chunks(size as usize)
        .map(|c| Val::array(c.to_vec()))
        .collect::<Result<_, _>>()?;
    Val::array(chunks)
}

fn range(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let number = |i| {
        arg(&args, i)
            .as_num()
            .ok_or_else(|| bad_argument("$range", "start, end and step must be numbers"))
    };
    let (from, to, step) = (number(0)?, number(1)?, number(2)?);
    let count = ((to - from) / step).floor() + 1.0;
    if step == 0.0 || !count.is_finite() {
        return Err(bad_argument("$range", "the step must not be zero"));
    }
    if count > MAX_RANGE {
        return Err(bad_argument("$range", "a range holds at most 1000 numbers"));
    }
    let count = count.max(0.0) as u32;
    ev.charge(u64::from(count))?;
    Val::array(
        (0..count)
            .map(|i| Val::Num(from + step * f64::from(i)))
            .collect(),
    )
}

fn hash(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let Some(data) = arg(&args, 0).as_str().map(str::to_string) else {
        return Ok(Val::Undef);
    };
    ev.charge(data.len() as u64 / 16 + 1)?;
    let digest = |a| ring::digest::digest(a, data.as_bytes()).as_ref().to_vec();
    let algorithm = arg(&args, 1);
    let bytes = match algorithm.as_str().unwrap_or("SHA-256") {
        "MD5" => return Ok(Val::str(mcle_cloud_aws::md5::hex(data.as_bytes()))),
        "SHA-1" => digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY),
        "SHA-256" => digest(&ring::digest::SHA256),
        "SHA-384" => digest(&ring::digest::SHA384),
        "SHA-512" => digest(&ring::digest::SHA512),
        _ => return Err(bad_argument("$hash", "unsupported algorithm")),
    };
    Ok(Val::str(
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>(),
    ))
}

/// `$random([seed])`: the same seed gives the same number.
fn random(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let bits = match arg(&args, 0).as_num() {
        Some(seed) => {
            let h = Sha256::digest(seed.to_bits().to_le_bytes());
            u64::from_le_bytes(std::array::from_fn(|i| h[i]))
        }
        None => ev.next_random(),
    };
    Ok(Val::Num((bits >> 11) as f64 / (1u64 << 53) as f64))
}

fn uuid(ev: &mut Evaluator, _: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let n = (u128::from(ev.next_random()) << 64) | u128::from(ev.next_random());
    // Version 4, variant 1.
    let n = (n & !(0xf << 76) & !(0x3 << 62)) | (0x4 << 76) | (0x2 << 62);
    let h = format!("{n:032x}");
    Ok(Val::str(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )))
}

fn parse_json(ev: &mut Evaluator, args: Vec<Val>, _: &Val) -> Result<Val, Error> {
    let Some(text) = arg(&args, 0).as_str().map(str::to_string) else {
        return Ok(Val::Undef);
    };
    ev.charge(text.len() as u64 / 4 + 1)?;
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new("D3137", format!("$parse: not valid JSON: {e}")))?;
    Val::from_json(&v)
}

fn eval_refused(_: &mut Evaluator, _: Vec<Val>, _: &Val) -> Result<Val, Error> {
    Err(Error::new(
        "D3137",
        "$eval is not supported in Step Functions",
    ))
}

macro_rules! functions {
    ($($name:literal $signature:literal $arity:literal $run:ident;)*) => {
        &[$(Builtin { name: $name, signature: $signature, arity: $arity, run: $run }),*]
    };
}

static FUNCTIONS: &[Builtin] = functions![
    "partition" "<an:a>" 2 partition;
    "range" "<nnn:a>" 3 range;
    "hash" "<s-s?:s>" 2 hash;
    "random" "<n?:n>" 1 random;
    "uuid" "<:s>" 0 uuid;
    "parse" "<s-:x>" 1 parse_json;
    "eval" "<x?x?:x>" 1 eval_refused;
];

/// What the expressions of one field can see.
pub struct Scope<'a> {
    pub states: Value,
    pub vars: &'a Vars,
    pub now_ms: i64,
    pub seed: [u8; 32],
    /// The state's name and the field, for messages.
    pub state: &'a str,
}

impl Scope<'_> {
    /// A field's value with every `{% %}` string replaced by what it evaluates to.
    pub fn template(&self, template: &Value, field: &str) -> Result<Value, WorkflowError> {
        let started = Instant::now();
        let mut bindings: Vec<(&str, &Value)> =
            self.vars.iter().map(|(k, v)| (k.as_str(), v)).collect();
        bindings.push(("states", &self.states));
        let mut count = 0u64;
        jsonata::on_deep_stack(|| self.walk(template, field, &bindings, &mut count, started))
            .map_err(|e| self.error(field, "", &e.message))?
    }

    fn error(&self, field: &str, expression: &str, why: &str) -> WorkflowError {
        let shown: String = expression.trim().chars().take(200).collect();
        WorkflowError::new(
            QUERY_ERROR,
            format!(
                "An error occurred while executing the state '{}'. The JSONata expression \
                 '{shown}' specified for the field '{field}' {why}",
                self.state
            ),
        )
    }

    fn walk(
        &self,
        v: &Value,
        field: &str,
        bindings: &[(&str, &Value)],
        count: &mut u64,
        started: Instant,
    ) -> Result<Value, WorkflowError> {
        Ok(match v {
            Value::String(s) => match expression(s) {
                None => v.clone(),
                Some(source) => {
                    *count += 1;
                    let time = TEMPLATE_TIME.saturating_sub(started.elapsed());
                    let mut h = Sha256::new();
                    h.update(self.seed);
                    h.update(count.to_le_bytes());
                    h.update(field.as_bytes());
                    let h = h.finalize();
                    let request = jsonata::Request {
                        input: None,
                        bindings,
                        now_ms: self.now_ms,
                        seed: u64::from_le_bytes(std::array::from_fn(|i| h[i])),
                        functions: Extensions(FUNCTIONS),
                        limits: Limits {
                            time: time.min(Limits::default().time),
                            ..Limits::default()
                        },
                    };
                    jsonata::evaluate_here(source, request)
                        .map_err(|e| self.error(field, source, &format!("failed: {}", e)))?
                        .ok_or_else(|| self.error(field, source, "returned nothing (undefined)."))?
                }
            },
            Value::Array(a) => Value::Array(
                a.iter()
                    .map(|v| self.walk(v, field, bindings, count, started))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, v)| Ok((k.clone(), self.walk(v, field, bindings, count, started)?)))
                    .collect::<Result<_, WorkflowError>>()?,
            ),
            v => v.clone(),
        })
    }

    pub fn fail(&self, field: &str, why: &str) -> WorkflowError {
        WorkflowError::new(
            QUERY_ERROR,
            format!(
                "An error occurred while executing the state '{}'. The field '{field}' {why}",
                self.state
            ),
        )
    }
}

fn scope<'a>(env: &'a Env<'a>, context: Value, result: bool) -> Scope<'a> {
    let mut states = json!({ "input": env.data, "context": context });
    if result {
        if let Some(r) = env.result {
            states["result"] = r.clone();
        }
        if let Some(e) = env.error {
            states["errorOutput"] = json!({ "Error": e.error, "Cause": e.cause });
        }
    }
    Scope {
        states,
        vars: env.vars,
        now_ms: env.now_ms,
        seed: env.seed,
        state: env.step,
    }
}

/// An expression of the engine's program for a JSONata state.
pub fn eval(e: &Value, env: &Env<'_>, context: Value) -> Result<Value, WorkflowError> {
    let s = scope(env, context, false);
    let kind = e["k"].as_str().unwrap_or_default();
    let field = e["f"].as_str().unwrap_or("Arguments");
    let value = |default: Value| match e.get("t") {
        Some(t) => s.template(t, field),
        None => Ok(default),
    };
    let text = |v: Value| match v {
        Value::String(s) => Ok(s),
        _ => Err(s.fail(field, "must be a string")),
    };
    let positive = |v: Value| {
        v.as_f64()
            .filter(|n| *n >= 0.0 && n.fract() == 0.0 && *n <= 99_999_999.0)
            .map(|n| n as u64)
            .ok_or_else(|| s.fail(field, "must be a non-negative integer"))
    };
    Ok(match kind {
        "value" => value(env.data.clone())?,
        "condition" => match value(Value::Bool(false))? {
            b @ Value::Bool(_) => b,
            _ => return Err(s.fail(field, "must evaluate to a boolean")),
        },
        "items" => match value(env.data.clone())? {
            a @ Value::Array(_) => a,
            _ => return Err(s.fail(field, "must evaluate to an array")),
        },
        "selector" => value(env.item.map_or(Value::Null, |(_, v)| v.clone()))?,
        "number" => json!(positive(value(json!(0))?)?),
        "seconds" => {
            let n = positive(value(json!(0))?)?;
            if n == 0 && e["positive"] == true {
                return Err(s.fail(field, "must be a positive integer"));
            }
            json!({ "ms": n.saturating_mul(1000) })
        }
        "until" => {
            let t = text(value(json!(""))?)?;
            let at = crate::expr::parse_time(&t)
                .ok_or_else(|| s.fail(field, "must be an RFC3339 timestamp"))?;
            json!({ "at_ms": at })
        }
        "fail" => {
            let one = |key: &str, field: &str| match e.get(key).filter(|v| !v.is_null()) {
                Some(t) => match s.template(t, field)? {
                    Value::String(x) => Ok(Value::String(x)),
                    _ => Err(s.fail(field, "must be a string")),
                },
                None => Ok(Value::Null),
            };
            json!({ "error": one("e", "Error")?, "cause": one("c", "Cause")? })
        }
        _ => {
            return Err(WorkflowError::fatal(
                "States.Runtime",
                "MCLE: unknown expression",
            ))
        }
    })
}

/// `Assign` and `Output`, which both see the variables and data the state started with.
pub fn apply(
    e: &Value,
    env: &Env<'_>,
    context: Value,
    vars: &mut Vars,
) -> Result<Value, WorkflowError> {
    let s = scope(env, context, true);
    let assigned = match e.get("assign") {
        Some(a) => Some(s.template(a, "Assign")?),
        None => None,
    };
    let output = match (e.get("output"), env.error) {
        (Some(o), _) => s.template(o, "Output")?,
        (None, Some(error)) => json!({ "Error": error.error, "Cause": error.cause }),
        (None, None) => env.result.unwrap_or(env.data).clone(),
    };
    if let Some(Value::Object(o)) = assigned {
        vars.extend(o);
    }
    Ok(output)
}

/// What a field of a JSONata state may refer to.
#[derive(Clone, Copy, Default)]
pub struct Allowed {
    pub result: bool,
    pub error_output: bool,
}

/// Why an expression cannot be in a definition.
fn inspect(source: &str, allowed: Allowed) -> Result<(), String> {
    jsonata::on_deep_stack(|| {
        let node = jsonata::parse(source).map_err(|e| e.to_string())?;
        // Outside a path step, predicate or function there is no context to read.
        let mut top = vec![&node];
        while let Some(n) = top.pop() {
            match &n.kind {
                Kind::Var(v) if v.is_empty() || v == "$" => {
                    return Err(
                        "$ and $$ cannot be used at the top level; use $states.input".into(),
                    );
                }
                Kind::Path { steps, .. } => {
                    if let Some(first) = steps.first() {
                        if matches!(
                            first.expr.kind,
                            Kind::Name(_) | Kind::Wildcard | Kind::Descendant | Kind::Parent
                        ) {
                            return Err("a field name cannot start a path at the top level; use \
                                        $states.input"
                                .into());
                        }
                        top.push(&first.expr);
                    }
                }
                Kind::Lambda(_) | Kind::Transform { .. } => {}
                Kind::Apply(a, b) => top.extend([&**a, &**b]),
                _ => top.extend(n.children()),
            }
        }
        references(&node, allowed)
    })
    .map_err(|e| e.to_string())?
}

fn references(node: &Node, allowed: Allowed) -> Result<(), String> {
    let mut open = vec![node];
    while let Some(n) = open.pop() {
        match &n.kind {
            Kind::Var(v) if v == "eval" => {
                return Err("$eval is not supported in Step Functions".into());
            }
            Kind::Path { steps, .. } => {
                let mut it = steps.iter().map(|s| &s.expr.kind);
                if matches!(it.next(), Some(Kind::Var(v)) if v == "states") {
                    let field = match it.next() {
                        Some(Kind::Name(f)) => f.as_str(),
                        _ => "",
                    };
                    let ok = match field {
                        "result" => allowed.result,
                        "errorOutput" => allowed.error_output,
                        "" | "input" | "context" => true,
                        _ => false,
                    };
                    if !ok {
                        return Err(format!("$states.{field} is not available in this field"));
                    }
                }
            }
            _ => {}
        }
        open.extend(n.children());
    }
    Ok(())
}

/// Checks every `{% %}` string of a field, reporting `(location, problem)`.
pub fn check(v: &Value, at: &str, allowed: Allowed, out: &mut Vec<(String, String)>) {
    match v {
        Value::String(s) => match expression(s) {
            Some(source) => {
                if let Err(why) = inspect(source, allowed) {
                    out.push((at.to_string(), why));
                }
            }
            None if s.starts_with("{%") => {
                out.push((
                    at.to_string(),
                    "a JSONata expression must end with %}".into(),
                ));
            }
            None => {}
        },
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                check(v, &format!("{at}[{i}]"), allowed, out);
            }
        }
        Value::Object(o) => {
            for (k, v) in o {
                check(v, &format!("{at}/{k}"), allowed, out);
            }
        }
        _ => {}
    }
}

/// Whether `name` can be assigned: an identifier of at most 80 characters, not `states`.
pub fn variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_alphabetic())
        && chars.all(|c| c.is_alphanumeric() || c == '_')
        && name.chars().count() <= 80
        && name != "states"
}
