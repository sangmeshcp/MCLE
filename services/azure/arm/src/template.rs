//! ARM deployment templates, bound to their parameters and resource group.

use crate::expr::{invalid, parse, Expr};
use crate::types;
use base64::Engine;
use mcle_engine_stack::nests_deeper;
use mcle_engine_stack::{weight, MAX_VALUE_DEPTH};
use mcle_engine_stack::{DeletionPolicy, Output, Physical, ResourceDecl, StackError};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

const MAX_RESOURCES: usize = 800;
const MAX_NESTING: usize = 5;
/// Bytes of values one evaluation may build, so that templates cannot grow without bound.
const MAX_BUILT: usize = 4 * 1024 * 1024;
/// ARM's own limits; they also bound how far one variable or parameter can lead to the next.
const MAX_DECLARED: usize = 256;
/// Function calls under way at once, across the variables they read.
const MAX_RUNNING: usize = 96;
const MAX_UNION: usize = 10_000;
/// Resources cleared away in `Complete` mode, as one more step of the deployment.
pub const CLEANUP: &str = "_mcle/complete-mode";

const SECTIONS: &[&str] = &[
    "$schema",
    "contentVersion",
    "apiProfile",
    "parameters",
    "variables",
    "resources",
    "outputs",
    "metadata",
];
/// What a resource may say about its deployment; the rest is its request body.
const DIRECTIVES: &[&str] = &[
    "type",
    "apiVersion",
    "name",
    "dependsOn",
    "condition",
    "copy",
    "comments",
    "metadata",
];

/// The deployment a template is evaluated for.
#[derive(Clone, Default)]
pub struct Deployment {
    pub name: String,
    pub subscription: String,
    pub tenant: String,
    pub group: String,
    pub location: String,
    pub tags: Value,
}

impl Deployment {
    pub fn group_id(&self) -> String {
        format!(
            "/subscriptions/{}/resourceGroups/{}",
            self.subscription, self.group
        )
    }

    fn resource_id(
        &self,
        sub: &str,
        group: &str,
        ty: &str,
        names: &[String],
    ) -> Result<String, StackError> {
        let mut segments = ty.split('/');
        let namespace = segments.next().unwrap_or_default();
        let types: Vec<&str> = segments.collect();
        if namespace.is_empty() || types.is_empty() || types.len() != names.len() {
            return Err(invalid(format_args!(
                "the resource type '{ty}' and the number of names do not match"
            )));
        }
        let mut id = format!("/subscriptions/{sub}/resourceGroups/{group}/providers/{namespace}");
        for (t, n) in types.iter().zip(names) {
            // A name is one path segment, so that it cannot leave the resource group.
            if n.is_empty() || n == "." || n == ".." || n.contains(['/', '\\', '?', '#', '%']) {
                return Err(invalid(format_args!("'{n}' is not a valid resource name")));
            }
            id.push('/');
            id.push_str(t);
            id.push('/');
            id.push_str(n);
        }
        Ok(id)
    }
}

/// The loop a resource came from, and its index in it.
type CopyOf = Option<(String, i64)>;

#[derive(Clone)]
struct Resource {
    id: String,
    type_name: String,
    name: String,
    api_version: String,
    copy: CopyOf,
    body: Value,
}

struct OutputDecl {
    name: String,
    type_name: String,
    value: Value,
}

pub struct ArmTemplate {
    deployment: Deployment,
    params: BTreeMap<String, Value>,
    secure: BTreeSet<String>,
    variables: Map<String, Value>,
    evaluated: RefCell<BTreeMap<String, Value>>,
    visiting: RefCell<BTreeSet<String>>,
    built: Cell<usize>,
    running: Cell<usize>,
    resources: Vec<Resource>,
    depends: BTreeMap<String, BTreeSet<String>>,
    outputs: Vec<OutputDecl>,
    cleanup: Vec<String>,
}

/// What an expression can see where it stands.
#[derive(Clone, Copy, Default)]
struct At<'a> {
    copy: Option<(&'a str, i64)>,
    /// Deployed resources, once `reference` can be answered.
    done: Option<&'a BTreeMap<String, Physical>>,
}

fn text(v: &Value) -> Result<&str, StackError> {
    v.as_str()
        .ok_or_else(|| invalid(format_args!("'{v}' is not a string")))
}

fn int(v: &Value) -> Result<i64, StackError> {
    v.as_i64()
        .ok_or_else(|| invalid(format_args!("'{v}' is not an integer")))
}

fn flag(v: &Value) -> Result<bool, StackError> {
    v.as_bool()
        .ok_or_else(|| invalid(format_args!("'{v}' is not a boolean")))
}

/// A value as `concat` and `format` write it.
fn scalar(v: &Value) -> Result<String, StackError> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(if *b { "True" } else { "False" }.into()),
        v => Ok(v.to_string()),
    }
}

fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::String(_) => "string",
        Value::Number(n) if n.is_i64() || n.is_u64() => "int",
        Value::Bool(_) => "bool",
        Value::Object(_) => "object",
        Value::Array(_) => "array",
        _ => "null",
    }
}

/// Thirteen letters and digits for the arguments. Stable, but not the value Azure computes.
fn unique(parts: &[String]) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    Sha256::digest(parts.join("-"))
        .iter()
        .take(13)
        .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
        .collect()
}

/// Looks `key` up as ARM does, ignoring case.
pub fn member<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    o.get(key).or_else(|| {
        o.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    })
}

impl ArmTemplate {
    /// Binds `template` to the supplied `parameters`, rejecting whatever is not supported.
    pub fn new(
        template: &Value,
        parameters: &Value,
        deployment: Deployment,
        cleanup: Vec<String>,
    ) -> Result<Self, StackError> {
        let sections = template
            .as_object()
            .ok_or_else(|| invalid("the template must be an object"))?;
        if let Some(k) = sections.keys().find(|k| !SECTIONS.contains(&k.as_str())) {
            return Err(unsupported(format_args!("the template section '{k}'")));
        }
        if nests_deeper(template, MAX_VALUE_DEPTH) || nests_deeper(parameters, MAX_VALUE_DEPTH) {
            return Err(invalid(
                "the template or its parameters are nested too deeply",
            ));
        }
        for section in ["parameters", "variables", "outputs"] {
            if template[section]
                .as_object()
                .is_some_and(|o| o.len() > MAX_DECLARED)
            {
                return Err(invalid(format_args!(
                    "a template may have at most {MAX_DECLARED} {section}"
                )));
            }
        }
        let mut t = ArmTemplate {
            deployment,
            params: BTreeMap::new(),
            secure: BTreeSet::new(),
            variables: template["variables"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
            evaluated: Default::default(),
            visiting: Default::default(),
            built: Cell::new(0),
            running: Cell::new(0),
            resources: Vec::new(),
            depends: BTreeMap::new(),
            outputs: Vec::new(),
            cleanup,
        };
        t.bind(&template["parameters"], parameters)?;
        for name in t.variables.keys().cloned().collect::<Vec<_>>() {
            if name.eq_ignore_ascii_case("copy") {
                return Err(unsupported("copy loops in variables"));
            }
            t.variable(&name)?;
        }
        let empty = Vec::new();
        let declared = match &template["resources"] {
            Value::Array(a) => a,
            Value::Null => &empty,
            _ => return Err(unsupported("symbolic names (languageVersion 2.0)")),
        };
        t.declare(declared)?;
        for (name, o) in template["outputs"].as_object().into_iter().flatten() {
            let o = o
                .as_object()
                .ok_or_else(|| invalid(format_args!("output '{name}' must be an object")))?;
            if let Some(k) = o
                .keys()
                .find(|k| !matches!(k.as_str(), "type" | "value" | "metadata" | "condition"))
            {
                return Err(unsupported(format_args!("'{k}' in an output")));
            }
            if let Some(c) = o.get("condition") {
                if !flag(&t.eval(c, At::default())?)? {
                    continue;
                }
            }
            let value = o.get("value").cloned().unwrap_or_default();
            t.check(&value, true)?;
            t.outputs.push(OutputDecl {
                name: name.clone(),
                type_name: o
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("string")
                    .into(),
                value,
            });
        }
        Ok(t)
    }

    fn bind(&mut self, declared: &Value, supplied: &Value) -> Result<(), StackError> {
        let empty = Map::new();
        let declared = declared.as_object().unwrap_or(&empty);
        let supplied = supplied.as_object().unwrap_or(&empty);
        if let Some(k) = supplied
            .keys()
            .find(|k| !declared.keys().any(|d| d.eq_ignore_ascii_case(k)))
        {
            return Err(invalid(format_args!(
                "the parameter '{k}' is not in the original template"
            )));
        }
        let mut defaults = Vec::new();
        for (name, decl) in declared {
            let ty = decl["type"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !matches!(
                ty.as_str(),
                "string" | "securestring" | "int" | "bool" | "object" | "secureobject" | "array"
            ) {
                return Err(unsupported(format_args!("the parameter type of '{name}'")));
            }
            if ty.starts_with("secure") {
                self.secure.insert(name.to_ascii_lowercase());
            }
            let given = supplied
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v);
            match given {
                Some(v) if !v["reference"].is_null() => {
                    return Err(unsupported("Key Vault references in parameters"))
                }
                Some(v) if v.get("value").is_some() => {
                    self.params
                        .insert(name.to_ascii_lowercase(), v["value"].clone());
                }
                _ => defaults.push(name.clone()),
            }
        }
        for name in defaults {
            self.parameter(declared, &name)?;
        }
        for (name, decl) in declared {
            let v = &self.params[&name.to_ascii_lowercase()];
            let ty = decl["type"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let want = ty.strip_prefix("secure").unwrap_or(&ty);
            if kind_of(v) != want {
                return Err(invalid(format_args!(
                    "the value of parameter '{name}' is not of type '{ty}'"
                )));
            }
            if let Some(allowed) = decl["allowedValues"].as_array() {
                let one = |v: &Value| allowed.contains(v);
                let ok = match v {
                    Value::Array(a) => a.iter().all(one),
                    v => one(v),
                };
                if !ok {
                    return Err(invalid(format_args!(
                        "the value of parameter '{name}' is not one of the allowed values"
                    )));
                }
            }
            let length = match v {
                Value::String(s) => Some(s.chars().count() as i64),
                Value::Array(a) => Some(a.len() as i64),
                _ => None,
            };
            for (limit, value, above) in [
                ("minLength", length, false),
                ("maxLength", length, true),
                ("minValue", v.as_i64(), false),
                ("maxValue", v.as_i64(), true),
            ] {
                if let (Some(l), Some(n)) = (decl[limit].as_i64(), value) {
                    if (above && n > l) || (!above && n < l) {
                        return Err(invalid(format_args!(
                            "the value of parameter '{name}' is outside its {limit}"
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// A parameter left to its default, which may read other parameters.
    fn parameter(&mut self, declared: &Map<String, Value>, name: &str) -> Result<(), StackError> {
        let key = name.to_ascii_lowercase();
        if self.params.contains_key(&key) {
            return Ok(());
        }
        let (name, decl) = declared
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .ok_or_else(|| invalid(format_args!("the parameter '{name}' is not defined")))?;
        let default = decl.get("defaultValue").cloned().ok_or_else(|| {
            invalid(format_args!(
                "the value for the template parameter '{name}' is not provided"
            ))
        })?;
        if !self.visiting.borrow_mut().insert(format!("p:{key}")) {
            return Err(invalid(format_args!(
                "parameter '{name}' depends on itself"
            )));
        }
        let mut reads = Vec::new();
        parameter_reads(&default, &mut reads)?;
        for r in reads {
            self.parameter(declared, &r)?;
        }
        let value = self.eval(&default, At::default())?;
        self.params.insert(key, value);
        Ok(())
    }

    fn variable(&self, name: &str) -> Result<Value, StackError> {
        let (key, raw) = self
            .variables
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .ok_or_else(|| invalid(format_args!("the variable '{name}' is not defined")))?;
        if let Some(v) = self.evaluated.borrow().get(key) {
            return Ok(v.clone());
        }
        if !self.visiting.borrow_mut().insert(format!("v:{key}")) {
            return Err(invalid(format_args!("variable '{name}' depends on itself")));
        }
        let v = self.eval(raw, At::default())?;
        self.evaluated.borrow_mut().insert(key.clone(), v.clone());
        Ok(v)
    }

    fn charge_bytes(&self, bytes: usize) -> Result<(), StackError> {
        let total = self.built.get().saturating_add(bytes);
        self.built.set(total);
        if total > MAX_BUILT {
            return Err(invalid("the template builds more than 4 MB of values"));
        }
        Ok(())
    }

    /// Evaluates every expression in `v`.
    fn eval(&self, v: &Value, at: At<'_>) -> Result<Value, StackError> {
        Ok(match v {
            Value::String(s) => match parse(s)? {
                Some(e) => self.run(&e, at)?,
                None if s.starts_with("[[") => json!(s[1..]),
                None => v.clone(),
            },
            Value::Array(a) => Value::Array(
                a.iter()
                    .map(|v| self.eval(v, at))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(o) => {
                if o.contains_key("copy") && o["copy"].is_array() {
                    return Err(unsupported("copy loops on properties"));
                }
                let mut out = Map::new();
                for (k, v) in o {
                    out.insert(k.clone(), self.eval(v, at)?);
                }
                Value::Object(out)
            }
            v => v.clone(),
        })
    }

    /// The declared resource a name or resource id stands for.
    fn resolve_target(&self, target: &str) -> Vec<&Resource> {
        let by = |f: &dyn Fn(&Resource) -> bool| -> Vec<&Resource> {
            self.resources.iter().filter(|r| f(r)).collect()
        };
        let found = by(&|r| r.id.eq_ignore_ascii_case(target));
        if !found.is_empty() {
            return found;
        }
        let found = by(&|r| r.name.eq_ignore_ascii_case(target));
        if !found.is_empty() {
            return found;
        }
        by(&|r| {
            r.copy
                .as_ref()
                .is_some_and(|(n, _)| n.eq_ignore_ascii_case(target))
        })
    }

    /// Evaluates one expression. Every value a function builds is counted and measured, so
    /// that no chain of calls can grow one past the limits.
    fn run(&self, e: &Expr, at: At<'_>) -> Result<Value, StackError> {
        if !matches!(e, Expr::Call(..)) {
            return self.run_one(e, at);
        }
        if self.running.get() >= MAX_RUNNING {
            return Err(invalid("expressions are nested too deeply"));
        }
        self.running.set(self.running.get() + 1);
        let out = self.run_one(e, at);
        self.running.set(self.running.get() - 1);
        let out = out?;
        if nests_deeper(&out, MAX_VALUE_DEPTH) {
            return Err(invalid("an expression builds a value nested too deeply"));
        }
        self.charge_bytes(weight(&out))?;
        Ok(out)
    }

    fn run_one(&self, e: &Expr, at: At<'_>) -> Result<Value, StackError> {
        Ok(match e {
            Expr::Lit(v) => v.clone(),
            Expr::Member(of, key) => {
                let of = self.run(of, at)?;
                member(&of, key)
                    .cloned()
                    .ok_or_else(|| invalid(format_args!("the property '{key}' doesn't exist")))?
            }
            Expr::Index(of, i) => {
                let of = self.run(of, at)?;
                let i = self.run(i, at)?;
                let found = match &i {
                    Value::String(k) => member(&of, k),
                    i => usize::try_from(int(i)?).ok().and_then(|i| of.get(i)),
                };
                found
                    .cloned()
                    .ok_or_else(|| invalid(format_args!("there is no element {i}")))?
            }
            Expr::Call(name, args) => self.call(name, args, at)?,
        })
    }

    fn call(&self, name: &str, args: &[Expr], at: At<'_>) -> Result<Value, StackError> {
        // `if` must not evaluate the branch it does not take.
        if name == "if" {
            let [c, a, b] = args else {
                return Err(invalid("'if' takes three arguments"));
            };
            let taken = if flag(&self.run(c, at)?)? { a } else { b };
            return self.run(taken, at);
        }
        if name == "reference" {
            return self.reference(args, at);
        }
        let mut values = Vec::with_capacity(args.len());
        for a in args {
            values.push(self.run(a, at)?);
        }
        // Reading a variable evaluates it, so this stays apart from the other functions: the
        // frames on the path of a recursion must be small.
        if name == "variables" {
            let [key] = values.as_slice() else {
                return Err(invalid("'variables' takes one argument"));
            };
            return self.variable(text(key)?);
        }
        self.apply(name, values, at)
    }

    #[inline(never)]
    fn apply(&self, name: &str, values: Vec<Value>, at: At<'_>) -> Result<Value, StackError> {
        let arity = |low: usize, high: usize| {
            if (low..=high).contains(&values.len()) {
                Ok(())
            } else {
                Err(invalid(format_args!(
                    "'{name}' does not take {} arguments",
                    values.len()
                )))
            }
        };
        let numbers = || -> Result<(i64, i64), StackError> {
            arity(2, 2)?;
            Ok((int(&values[0])?, int(&values[1])?))
        };
        let number = |n: Option<i64>| {
            n.map(Value::from)
                .ok_or_else(|| invalid(format_args!("'{name}' is out of range")))
        };
        let d = &self.deployment;
        Ok(match name {
            "parameters" => {
                arity(1, 1)?;
                let key = text(&values[0])?;
                self.params
                    .get(&key.to_ascii_lowercase())
                    .cloned()
                    .ok_or_else(|| invalid(format_args!("the parameter '{key}' is not defined")))?
            }
            "resourcegroup" => {
                arity(0, 0)?;
                json!({
                    "id": d.group_id(),
                    "name": d.group,
                    "type": "Microsoft.Resources/resourceGroups",
                    "location": d.location,
                    "tags": d.tags,
                    "properties": {"provisioningState": "Succeeded"},
                })
            }
            "subscription" => {
                arity(0, 0)?;
                json!({
                    "id": format!("/subscriptions/{}", d.subscription),
                    "subscriptionId": d.subscription,
                    "tenantId": d.tenant,
                    "displayName": "MCLE",
                })
            }
            "deployment" => {
                arity(0, 0)?;
                json!({"name": d.name, "properties": {}})
            }
            "resourceid" => {
                let parts: Vec<String> = values
                    .iter()
                    .map(|v| text(v).map(str::to_string))
                    .collect::<Result<_, _>>()?;
                // Optional subscription and resource group come before the type.
                let ty = parts
                    .iter()
                    .position(|p| p.contains('/'))
                    .filter(|i| *i <= 2)
                    .ok_or_else(|| invalid("'resourceId' needs a resource type"))?;
                let sub = if ty == 2 { &parts[0] } else { &d.subscription };
                let group = if ty >= 1 { &parts[ty - 1] } else { &d.group };
                json!(d.resource_id(sub, group, &parts[ty], &parts[ty + 1..])?)
            }
            "concat" => {
                if values.first().is_some_and(Value::is_array) {
                    let mut out = Vec::new();
                    for v in &values {
                        out.extend(
                            v.as_array()
                                .ok_or_else(|| invalid("'concat' mixes arrays and strings"))?
                                .clone(),
                        );
                    }
                    Value::Array(out)
                } else {
                    let mut out = String::new();
                    for v in &values {
                        out.push_str(&scalar(v)?);
                        if out.len() > MAX_BUILT {
                            return Err(invalid("'concat' builds too long a string"));
                        }
                    }
                    json!(out)
                }
            }
            "format" => {
                arity(1, 64)?;
                json!(format_string(text(&values[0])?, &values[1..])?)
            }
            "uniquestring" => {
                arity(1, 64)?;
                json!(unique(
                    &values.iter().map(scalar).collect::<Result<Vec<_>, _>>()?
                ))
            }
            "guid" => {
                arity(1, 64)?;
                let parts: Vec<String> = values.iter().map(scalar).collect::<Result<_, _>>()?;
                let digest = Sha256::digest(parts.join("-"));
                let mut bytes = [0u8; 16];
                bytes.copy_from_slice(&digest[..16]);
                json!(uuid::Builder::from_sha1_bytes(bytes)
                    .into_uuid()
                    .to_string())
            }
            "copyindex" => {
                arity(0, 2)?;
                let (loop_name, offset) = match values.as_slice() {
                    [Value::String(n)] => (Some(n.as_str()), 0),
                    [v] => (None, int(v)?),
                    [n, v] => (Some(text(n)?), int(v)?),
                    _ => (None, 0),
                };
                let (current, index) = at
                    .copy
                    .ok_or_else(|| invalid("'copyIndex' is only valid in a copy loop"))?;
                if loop_name.is_some_and(|n| !n.eq_ignore_ascii_case(current)) {
                    return Err(invalid("'copyIndex' names another loop"));
                }
                number(index.checked_add(offset))?
            }
            "tolower" => {
                arity(1, 1)?;
                json!(text(&values[0])?.to_lowercase())
            }
            "toupper" => {
                arity(1, 1)?;
                json!(text(&values[0])?.to_uppercase())
            }
            "trim" => {
                arity(1, 1)?;
                json!(text(&values[0])?.trim())
            }
            "replace" => {
                arity(3, 3)?;
                let (s, from, to) = (text(&values[0])?, text(&values[1])?, text(&values[2])?);
                if from.is_empty() || s.matches(from).count().saturating_mul(to.len()) > MAX_BUILT {
                    return Err(invalid("'replace' cannot be applied"));
                }
                json!(s.replace(from, to))
            }
            "substring" => {
                arity(2, 3)?;
                let s: Vec<char> = text(&values[0])?.chars().collect();
                let from = usize::try_from(int(&values[1])?).ok();
                let len = match values.get(2) {
                    Some(v) => usize::try_from(int(v)?).ok(),
                    None => from.and_then(|f| s.len().checked_sub(f)),
                };
                let part = from
                    .zip(len)
                    .and_then(|(f, l)| s.get(f..f.checked_add(l)?))
                    .ok_or_else(|| invalid("'substring' is outside the string"))?;
                json!(part.iter().collect::<String>())
            }
            "split" => {
                arity(2, 2)?;
                let s = text(&values[0])?;
                let sep = text(&values[1])?;
                if sep.is_empty() {
                    return Err(invalid("'split' needs a delimiter"));
                }
                json!(s.split(sep).collect::<Vec<_>>())
            }
            "join" => {
                arity(2, 2)?;
                let items: Vec<String> = values[0]
                    .as_array()
                    .ok_or_else(|| invalid("'join' needs an array"))?
                    .iter()
                    .map(scalar)
                    .collect::<Result<_, _>>()?;
                let separator = text(&values[1])?;
                if separator.len().saturating_mul(items.len()) > MAX_BUILT {
                    return Err(invalid("'join' builds too long a string"));
                }
                json!(items.join(separator))
            }
            "length" => {
                arity(1, 1)?;
                match &values[0] {
                    Value::String(s) => json!(s.chars().count()),
                    Value::Array(a) => json!(a.len()),
                    Value::Object(o) => json!(o.len()),
                    _ => return Err(invalid("'length' needs a string, array or object")),
                }
            }
            "empty" => {
                arity(1, 1)?;
                json!(match &values[0] {
                    Value::Null => true,
                    Value::String(s) => s.is_empty(),
                    Value::Array(a) => a.is_empty(),
                    Value::Object(o) => o.is_empty(),
                    _ => false,
                })
            }
            "contains" => {
                arity(2, 2)?;
                json!(match &values[0] {
                    Value::String(s) => s.contains(&scalar(&values[1])?),
                    Value::Array(a) => a.contains(&values[1]),
                    o @ Value::Object(_) => member(o, text(&values[1])?).is_some(),
                    _ => return Err(invalid("'contains' needs a string, array or object")),
                })
            }
            "first" | "last" => {
                arity(1, 1)?;
                let found = match &values[0] {
                    Value::Array(a) if name == "first" => a.first().cloned(),
                    Value::Array(a) => a.last().cloned(),
                    Value::String(s) if name == "first" => {
                        s.chars().next().map(|c| json!(c.to_string()))
                    }
                    Value::String(s) => s.chars().last().map(|c| json!(c.to_string())),
                    _ => None,
                };
                found.ok_or_else(|| invalid(format_args!("'{name}' of nothing")))?
            }
            "createarray" => Value::Array(values.clone()),
            "createobject" => {
                if !values.chunks_exact(2).remainder().is_empty() {
                    return Err(invalid("'createObject' needs pairs"));
                }
                let mut o = Map::new();
                for pair in values.chunks(2) {
                    o.insert(text(&pair[0])?.to_string(), pair[1].clone());
                }
                Value::Object(o)
            }
            "union" => {
                arity(2, 64)?;
                // Removing duplicates compares every pair.
                let items: usize = values
                    .iter()
                    .map(|v| v.as_array().map_or(0, Vec::len))
                    .sum();
                if items > MAX_UNION {
                    return Err(invalid("'union' is given too many items"));
                }
                match &values[0] {
                    Value::Array(_) => {
                        let mut out: Vec<Value> = Vec::new();
                        for v in &values {
                            for x in v.as_array().ok_or_else(|| invalid("'union' mixes types"))? {
                                if !out.contains(x) {
                                    out.push(x.clone());
                                }
                            }
                        }
                        Value::Array(out)
                    }
                    Value::Object(_) => {
                        let mut out = Map::new();
                        for v in &values {
                            out.extend(
                                v.as_object()
                                    .ok_or_else(|| invalid("'union' mixes types"))?
                                    .clone(),
                            );
                        }
                        Value::Object(out)
                    }
                    _ => return Err(invalid("'union' needs arrays or objects")),
                }
            }
            "coalesce" => values
                .iter()
                .find(|v| !v.is_null())
                .cloned()
                .unwrap_or_default(),
            "json" => {
                arity(1, 1)?;
                serde_json::from_str(text(&values[0])?)
                    .map_err(|_| invalid("'json' was given text that is not JSON"))?
            }
            "string" => {
                arity(1, 1)?;
                json!(scalar(&values[0])?)
            }
            "int" => {
                arity(1, 1)?;
                match &values[0] {
                    Value::String(s) => number(s.trim().parse().ok())?,
                    v => json!(int(v)?),
                }
            }
            "bool" => {
                arity(1, 1)?;
                match &values[0] {
                    Value::Bool(b) => json!(b),
                    Value::Number(n) => json!(n.as_i64() != Some(0)),
                    v => match text(v)?.to_ascii_lowercase().as_str() {
                        "true" | "1" => json!(true),
                        "false" | "0" => json!(false),
                        _ => return Err(invalid("'bool' cannot convert that value")),
                    },
                }
            }
            "base64" => {
                arity(1, 1)?;
                json!(base64::engine::general_purpose::STANDARD.encode(text(&values[0])?))
            }
            "true" | "false" => {
                arity(0, 0)?;
                json!(name == "true")
            }
            "null" => {
                arity(0, 0)?;
                Value::Null
            }
            "equals" => {
                arity(2, 2)?;
                json!(values[0] == values[1])
            }
            "not" => {
                arity(1, 1)?;
                json!(!flag(&values[0])?)
            }
            "and" | "or" => {
                arity(2, 64)?;
                let flags: Vec<bool> = values.iter().map(flag).collect::<Result<_, _>>()?;
                json!(if name == "and" {
                    flags.iter().all(|f| *f)
                } else {
                    flags.iter().any(|f| *f)
                })
            }
            "greater" | "greaterorequals" | "less" | "lessorequals" => {
                arity(2, 2)?;
                let order = match (&values[0], &values[1]) {
                    (Value::String(a), Value::String(b)) => a.cmp(b),
                    (a, b) => int(a)?.cmp(&int(b)?),
                };
                json!(match name {
                    "greater" => order.is_gt(),
                    "greaterorequals" => order.is_ge(),
                    "less" => order.is_lt(),
                    _ => order.is_le(),
                })
            }
            "add" => {
                let (a, b) = numbers()?;
                number(a.checked_add(b))?
            }
            "sub" => {
                let (a, b) = numbers()?;
                number(a.checked_sub(b))?
            }
            "mul" => {
                let (a, b) = numbers()?;
                number(a.checked_mul(b))?
            }
            "div" => {
                let (a, b) = numbers()?;
                number(a.checked_div(b))?
            }
            "mod" => {
                let (a, b) = numbers()?;
                number(a.checked_rem(b))?
            }
            _ => return Err(unsupported(format_args!("the template function '{name}'"))),
        })
    }

    fn reference(&self, args: &[Expr], at: At<'_>) -> Result<Value, StackError> {
        if args.is_empty() || args.len() > 3 {
            return Err(invalid("'reference' takes one to three arguments"));
        }
        let target = self.run(&args[0], at)?;
        let target = text(&target)?;
        let full = match args.get(2) {
            Some(a) => text(&self.run(a, at)?)?.eq_ignore_ascii_case("full"),
            None => false,
        };
        let found = self.resolve_target(target);
        let [r] = found.as_slice() else {
            return Err(unsupported(format_args!(
                "reference() to '{target}', which is not one resource of this template"
            )));
        };
        let done = at.done.ok_or_else(|| {
            invalid("'reference' cannot be used where the value is needed before deployment")
        })?;
        let physical = done
            .get(&r.id)
            .ok_or_else(|| invalid(format_args!("'{target}' is not deployed")))?;
        Ok(if full {
            physical.attributes.clone()
        } else {
            physical.attributes["properties"].clone()
        })
    }

    /// Verifies every expression without evaluating it, and returns what `v` refers to.
    fn check(&self, v: &Value, references: bool) -> Result<BTreeSet<String>, StackError> {
        let mut out = BTreeSet::new();
        self.check_value(v, references, &mut out)?;
        Ok(out)
    }

    fn check_value(
        &self,
        v: &Value,
        references: bool,
        out: &mut BTreeSet<String>,
    ) -> Result<(), StackError> {
        match v {
            Value::String(s) => {
                if let Some(e) = parse(s)? {
                    self.check_expr(&e, references, out)?;
                }
            }
            Value::Array(a) => {
                for v in a {
                    self.check_value(v, references, out)?;
                }
            }
            Value::Object(o) => {
                if o.get("copy").is_some_and(Value::is_array) {
                    return Err(unsupported("copy loops on properties"));
                }
                for v in o.values() {
                    self.check_value(v, references, out)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn check_expr(
        &self,
        e: &Expr,
        references: bool,
        out: &mut BTreeSet<String>,
    ) -> Result<(), StackError> {
        match e {
            Expr::Lit(_) => {}
            Expr::Member(of, _) => self.check_expr(of, references, out)?,
            Expr::Index(of, i) => {
                self.check_expr(of, references, out)?;
                self.check_expr(i, references, out)?;
            }
            Expr::Call(name, args) => {
                if !types::FUNCTIONS.contains(&name.as_str()) {
                    return Err(unsupported(format_args!("the template function '{name}'")));
                }
                if name == "reference" {
                    if !references {
                        return Err(invalid("'reference' cannot be used here"));
                    }
                    let target = args
                        .first()
                        .ok_or_else(|| invalid("'reference' needs a resource"))?;
                    let target = self.run(target, At::default())?;
                    let target = text(&target)?;
                    let found = self.resolve_target(target);
                    let [r] = found.as_slice() else {
                        return Err(unsupported(format_args!(
                            "reference() to '{target}', which is not one resource of this template"
                        )));
                    };
                    out.insert(r.id.clone());
                    return Ok(());
                }
                for a in args {
                    self.check_expr(a, references, out)?;
                }
            }
        }
        Ok(())
    }

    fn declare(&mut self, declared: &[Value]) -> Result<(), StackError> {
        let mut unknown = BTreeSet::new();
        let mut waits: Vec<(String, Vec<String>)> = Vec::new();
        let mut bodies: Vec<(String, Value, CopyOf)> = Vec::new();
        for raw in declared {
            let o = raw
                .as_object()
                .ok_or_else(|| invalid("a resource must be an object"))?;
            let ty = o
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("a resource has no type"))?;
            let Some(known) = types::lookup(ty) else {
                unknown.insert(ty.to_string());
                continue;
            };
            if let Some(k) = o
                .keys()
                .find(|k| !DIRECTIVES.contains(&k.as_str()) && !known.accepts(k))
            {
                return Err(unsupported(format_args!(
                    "'{k}' on a resource of type '{ty}'"
                )));
            }
            let api_version = o
                .get("apiVersion")
                .and_then(Value::as_str)
                .filter(|v| {
                    !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
                .ok_or_else(|| {
                    invalid(format_args!("a resource of type '{ty}' has no apiVersion"))
                })?;
            let loop_ = match o.get("copy") {
                Some(c) => {
                    let c = c
                        .as_object()
                        .ok_or_else(|| invalid("'copy' must be an object"))?;
                    if let Some(k) = c.keys().find(|k| !matches!(k.as_str(), "name" | "count")) {
                        return Err(unsupported(format_args!("copy '{k}'")));
                    }
                    let name = c.get("name").and_then(Value::as_str).unwrap_or_default();
                    let count =
                        int(&self.eval(c.get("count").unwrap_or(&Value::Null), At::default())?)?;
                    if name.is_empty() || !(0..=MAX_RESOURCES as i64).contains(&count) {
                        return Err(invalid("'copy' needs a name and a count from 0 to 800"));
                    }
                    Some((name.to_string(), count))
                }
                None => None,
            };
            let count = loop_.as_ref().map_or(1, |(_, n)| *n);
            for index in 0..count {
                let copy = loop_.as_ref().map(|(n, _)| (n.clone(), index));
                let at = At {
                    copy: copy.as_ref().map(|(n, i)| (n.as_str(), *i)),
                    done: None,
                };
                if let Some(c) = o.get("condition") {
                    if !flag(&self.eval(c, at)?)? {
                        continue;
                    }
                }
                let name = self.eval(o.get("name").unwrap_or(&Value::Null), at)?;
                let name = text(&name)?;
                let names: Vec<String> = name.split('/').map(str::to_string).collect();
                let id = self.deployment.resource_id(
                    &self.deployment.subscription,
                    &self.deployment.group,
                    known.name,
                    &names,
                )?;
                if self
                    .resources
                    .iter()
                    .any(|r| r.id.eq_ignore_ascii_case(&id))
                {
                    return Err(invalid(format_args!(
                        "the resource '{id}' is defined more than once"
                    )));
                }
                if self.resources.len() >= MAX_RESOURCES {
                    return Err(invalid("a template may declare at most 800 resources"));
                }
                let body: Map<String, Value> = o
                    .iter()
                    .filter(|(k, _)| !DIRECTIVES.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                // A loop repeats the body.
                self.charge_bytes(body.iter().map(|(k, v)| k.len() + weight(v)).sum::<usize>())?;
                let mut depends = Vec::new();
                for d in o
                    .get("dependsOn")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    depends.push(text(&self.eval(d, at)?)?.to_string());
                }
                waits.push((id.clone(), depends));
                bodies.push((id.clone(), Value::Object(body), copy.clone()));
                self.resources.push(Resource {
                    id,
                    type_name: known.name.to_string(),
                    name: name.to_string(),
                    api_version: api_version.to_string(),
                    copy,
                    body: Value::Null,
                });
            }
        }
        if !unknown.is_empty() {
            let list: Vec<String> = unknown.into_iter().collect();
            return Err(unsupported(format_args!(
                "the resource type(s) {}",
                list.join(", ")
            )));
        }
        for ((id, body, copy), (_, depends)) in bodies.into_iter().zip(waits) {
            let nested = self
                .resources
                .iter()
                .any(|r| r.id == id && r.type_name == types::DEPLOYMENT);
            let mut checked = body.clone();
            if nested {
                nested_properties(&mut checked)?;
            }
            let mut on = self.check(&checked, true)?;
            // A resource reading itself would never start.
            if on.contains(&id) {
                return Err(invalid(format_args!(
                    "the resource '{id}' refers to itself"
                )));
            }
            for d in depends {
                let found = self.resolve_target(&d);
                // A dependency a condition left out of the template is not one.
                on.extend(found.iter().map(|r| r.id.clone()));
            }
            // A child waits for its parent.
            if let Some((parent, _)) = id.rsplit_once('/').and_then(|(p, _)| p.rsplit_once('/')) {
                if self
                    .resources
                    .iter()
                    .any(|r| r.id.eq_ignore_ascii_case(parent))
                {
                    on.insert(parent.to_string());
                }
            }
            on.remove(&id);
            self.depends.insert(id.clone(), on);
            if let Some(r) = self.resources.iter_mut().find(|r| r.id == id) {
                r.body = body;
                r.copy = copy;
            }
        }
        Ok(())
    }
}

/// Checks a nested deployment as far as that can be done before its parameters are known, and
/// takes its template out of `body`.
fn nested_properties(body: &mut Value) -> Result<(), StackError> {
    let properties = body["properties"]
        .as_object_mut()
        .ok_or_else(|| invalid("a nested deployment needs properties"))?;
    let template = properties
        .remove("template")
        .ok_or_else(|| unsupported("a nested deployment without an inline template"))?;
    if let Some(k) = properties.keys().find(|k| {
        !matches!(
            k.as_str(),
            "mode" | "parameters" | "expressionEvaluationOptions"
        )
    }) {
        return Err(unsupported(format_args!("'{k}' on a nested deployment")));
    }
    if properties
        .get("mode")
        .is_some_and(|m| m.as_str() != Some("Incremental"))
    {
        return Err(unsupported("Complete mode in a nested deployment"));
    }
    let scope = properties
        .get("expressionEvaluationOptions")
        .and_then(|o| o["scope"].as_str())
        .unwrap_or("outer");
    if scope.eq_ignore_ascii_case("outer") && has_expressions(&template) {
        return Err(unsupported(
            "outer-scope evaluation of a nested template (set expressionEvaluationOptions.scope \
             to inner)",
        ));
    }
    check_nested(&template, 1)
}

fn has_expressions(v: &Value) -> bool {
    match v {
        Value::String(s) => !matches!(parse(s), Ok(None)),
        Value::Array(a) => a.iter().any(has_expressions),
        Value::Object(o) => o.values().any(has_expressions),
        _ => false,
    }
}

fn check_functions(v: &Value) -> Result<(), StackError> {
    fn walk(e: &Expr) -> Result<(), StackError> {
        match e {
            Expr::Lit(_) => Ok(()),
            Expr::Member(of, _) => walk(of),
            Expr::Index(of, i) => walk(of).and_then(|()| walk(i)),
            Expr::Call(name, args) => {
                if !types::FUNCTIONS.contains(&name.as_str()) {
                    return Err(unsupported(format_args!("the template function '{name}'")));
                }
                args.iter().try_for_each(walk)
            }
        }
    }
    match v {
        Value::String(s) => parse(s)?.map_or(Ok(()), |e| walk(&e)),
        Value::Array(a) => a.iter().try_for_each(check_functions),
        Value::Object(o) => o.values().try_for_each(check_functions),
        _ => Ok(()),
    }
}

/// Types, members, sections and functions of a nested template, so that an unsupported one
/// fails before the outer deployment creates anything.
fn check_nested(template: &Value, depth: usize) -> Result<(), StackError> {
    if depth > MAX_NESTING {
        return Err(invalid("deployments are nested more than 5 deep"));
    }
    let sections = template
        .as_object()
        .ok_or_else(|| invalid("a nested template must be an object"))?;
    if let Some(k) = sections.keys().find(|k| !SECTIONS.contains(&k.as_str())) {
        return Err(unsupported(format_args!("the template section '{k}'")));
    }
    let resources = match &template["resources"] {
        Value::Array(a) => a.clone(),
        Value::Null => Vec::new(),
        _ => return Err(unsupported("symbolic names (languageVersion 2.0)")),
    };
    for r in &resources {
        let ty = r["type"]
            .as_str()
            .ok_or_else(|| invalid("a resource has no type"))?;
        let known = types::lookup(ty)
            .ok_or_else(|| unsupported(format_args!("the resource type(s) {ty}")))?;
        for k in r.as_object().into_iter().flatten().map(|(k, _)| k) {
            if !DIRECTIVES.contains(&k.as_str()) && !known.accepts(k) {
                return Err(unsupported(format_args!(
                    "'{k}' on a resource of type '{ty}'"
                )));
            }
        }
        if known.name == types::DEPLOYMENT {
            let mut body = r.clone();
            let inner = body["properties"]["template"].take();
            check_nested(&inner, depth + 1)?;
        }
    }
    for section in ["variables", "resources", "outputs"] {
        let mut v = template[section].clone();
        // Deeper templates were checked above.
        for r in v.as_array_mut().into_iter().flatten() {
            if let Some(p) = r["properties"].as_object_mut() {
                p.remove("template");
            }
        }
        check_functions(&v)?;
    }
    Ok(())
}

pub fn unsupported(what: impl std::fmt::Display) -> StackError {
    StackError::new(format!(
        "MCLE does not support {what} in a template deployment"
    ))
    .with_code("InvalidTemplateDeployment")
}

fn parameter_reads(v: &Value, out: &mut Vec<String>) -> Result<(), StackError> {
    fn walk(e: &Expr, out: &mut Vec<String>) {
        match e {
            Expr::Lit(_) => {}
            Expr::Member(of, _) => walk(of, out),
            Expr::Index(of, i) => {
                walk(of, out);
                walk(i, out);
            }
            Expr::Call(name, args) => {
                if let ("parameters", [Expr::Lit(Value::String(p))]) =
                    (name.as_str(), args.as_slice())
                {
                    out.push(p.clone());
                }
                args.iter().for_each(|a| walk(a, out));
            }
        }
    }
    match v {
        Value::String(s) => {
            if let Some(e) = parse(s)? {
                walk(&e, out);
            }
        }
        Value::Array(a) => {
            for v in a {
                parameter_reads(v, out)?;
            }
        }
        Value::Object(o) => {
            for v in o.values() {
                parameter_reads(v, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `{0}`-style formatting, without format specifiers.
fn format_string(pattern: &str, args: &[Value]) -> Result<String, StackError> {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let brace = &rest[i..=i];
        rest = &rest[i + 1..];
        if let Some(r) = rest.strip_prefix(brace) {
            out.push_str(brace);
            rest = r;
            continue;
        }
        let end = rest.find('}').filter(|_| brace == "{");
        let index: Option<usize> = end.and_then(|e| rest[..e].parse().ok());
        let (Some(end), Some(value)) = (end, index.and_then(|i| args.get(i))) else {
            return Err(invalid("'format' has a placeholder it cannot fill"));
        };
        out.push_str(&scalar(value)?);
        rest = &rest[end + 1..];
        if out.len() > MAX_BUILT {
            return Err(invalid("'format' builds too long a string"));
        }
    }
    out.push_str(rest);
    Ok(out)
}

#[async_trait::async_trait]
impl mcle_engine_stack::Template for Bound {
    fn resources(&self) -> Vec<ResourceDecl> {
        self.decls.clone()
    }

    fn resolve(&self, v: &Value, done: &BTreeMap<String, Physical>) -> Result<Value, StackError> {
        let id = v["id"].as_str().unwrap_or_default();
        if id == CLEANUP {
            return Ok(v.clone());
        }
        let t = self.template()?;
        let r = t
            .resources
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| invalid("the resource is no longer in the template"))?;
        let at = At {
            copy: r.copy.as_ref().map(|(n, i)| (n.as_str(), *i)),
            done: Some(done),
        };
        let mut raw = r.body.clone();
        // A nested template is evaluated by the nested deployment.
        let nested = (r.type_name == types::DEPLOYMENT)
            .then(|| raw["properties"].as_object_mut()?.remove("template"))
            .flatten();
        let mut body = t.eval(&raw, at)?;
        if let Some(template) = nested {
            body["properties"]["template"] = template;
        }
        Ok(json!({"id": r.id, "apiVersion": r.api_version, "body": body}))
    }

    fn outputs(&self, done: &BTreeMap<String, Physical>) -> Result<Vec<Output>, StackError> {
        let t = self.template()?;
        let at = At {
            copy: None,
            done: Some(done),
        };
        t.outputs
            .iter()
            .map(|o| {
                let value = if o.type_name.to_ascii_lowercase().starts_with("secure") {
                    Value::Null
                } else {
                    t.eval(&o.value, at)?
                };
                Ok(Output {
                    key: o.name.clone(),
                    value,
                    description: Some(o.type_name.clone()),
                    export: None,
                })
            })
            .collect()
    }
}

/// A template ready for the engine. The engine's templates are shared between threads, so this
/// keeps the inputs and evaluates a private [`ArmTemplate`] for each use.
pub struct Bound {
    pub source: Value,
    pub deployment: Deployment,
    decls: Vec<ResourceDecl>,
}

impl Bound {
    pub fn new(source: Value, deployment: Deployment) -> Result<Self, StackError> {
        let mut bound = Bound {
            source,
            deployment,
            decls: Vec::new(),
        };
        let t = bound.template()?;
        let mut decls: Vec<ResourceDecl> = t
            .resources
            .iter()
            .map(|r| ResourceDecl {
                logical_id: r.id.clone(),
                type_name: r.type_name.clone(),
                properties: json!({ "id": r.id }),
                depends_on: t
                    .depends
                    .get(&r.id)
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect(),
                // Nothing a deployment made is deleted with its history.
                deletion: DeletionPolicy::Retain,
                update_replace: DeletionPolicy::Retain,
            })
            .collect();
        if !t.cleanup.is_empty() {
            decls.push(ResourceDecl {
                logical_id: CLEANUP.into(),
                type_name: CLEANUP.into(),
                properties: json!({"id": CLEANUP, "delete": t.cleanup}),
                depends_on: decls.iter().map(|d| d.logical_id.clone()).collect(),
                deletion: DeletionPolicy::Retain,
                update_replace: DeletionPolicy::Retain,
            });
        }
        bound.decls = decls;
        Ok(bound)
    }

    pub fn template(&self) -> Result<ArmTemplate, StackError> {
        let cleanup = self.source["delete"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        ArmTemplate::new(
            &self.source["template"],
            &self.source["parameters"],
            self.deployment.clone(),
            cleanup,
        )
    }

    pub fn declared(&self) -> &[ResourceDecl] {
        &self.decls
    }

    /// The parameters as the deployment shows them: secure values are withheld.
    pub fn parameters(&self) -> Result<Value, StackError> {
        let t = self.template()?;
        let declared = self.source["template"]["parameters"].as_object();
        Ok(Value::Object(
            declared
                .into_iter()
                .flatten()
                .map(|(name, d)| {
                    let key = name.to_ascii_lowercase();
                    let ty = d["type"].as_str().unwrap_or_default();
                    let mut shown = json!({ "type": ty });
                    if !t.secure.contains(&key) {
                        shown["value"] = t.params.get(&key).cloned().unwrap_or_default();
                    }
                    (name.clone(), shown)
                })
                .collect(),
        ))
    }
}

/// The id of the operation that deploys `resource` in the deployment `id`.
pub fn operation_id(id: &str, resource: &str) -> String {
    Sha256::digest(format!("{id}\n{resource}"))
        .iter()
        .take(8)
        .map(|b| format!("{b:02X}"))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn build(template: Value) -> Result<(), StackError> {
        let deployment = Deployment {
            name: "d".into(),
            group: "g".into(),
            ..Default::default()
        };
        ArmTemplate::new(&template, &json!({}), deployment, Vec::new()).map(|_| ())
    }

    /// Hostile templates must be refused, not exhaust the stack, which is small here to show
    /// it (a server thread has twice this).
    fn refused(templates: Vec<Value>) {
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                for t in templates {
                    let text: String = t.to_string().chars().take(120).collect();
                    assert!(build(t).is_err(), "{text}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    fn variables(n: usize, of: impl Fn(usize) -> Value) -> Value {
        let variables: Map<String, Value> = (0..n).map(|i| (format!("v{i:03}"), of(i))).collect();
        json!({ "variables": variables })
    }

    fn call(i: usize, f: &str) -> String {
        format!("[{f}(variables('v{:03}'))]", i + 1)
    }

    #[test]
    fn refuses_references_that_go_round_or_too_far() {
        let chain = |n: usize| {
            variables(n, move |i| {
                if i + 1 == n {
                    json!("x")
                } else {
                    json!(format!(
                        "{}{}{}",
                        "[".to_owned() + &"concat(".repeat(50),
                        format_args!("variables('v{:03}')", i + 1),
                        ")".repeat(50) + "]"
                    ))
                }
            })
        };
        let parameters: Map<String, Value> = (0..200)
            .map(|i| {
                let next = format!("[parameters('p{}')]", (i + 1) % 200);
                (
                    format!("p{i}"),
                    json!({"type": "string", "defaultValue": next}),
                )
            })
            .collect();
        refused(vec![
            variables(1, |_| json!("[variables('v000')]")),
            chain(256),
            chain(257),
            json!({ "parameters": parameters }),
        ]);
        std::thread::spawn(move || build(chain(2)).unwrap())
            .join()
            .unwrap();
    }

    #[test]
    fn refuses_values_that_grow_without_bound() {
        let last = json!("x".repeat(1000));
        let doubling = |f: &'static str| {
            let last = last.clone();
            variables(40, move |i| match i {
                39 => last.clone(),
                _ => json!(format!(
                    "[{f}(variables('v{0:03}'), variables('v{0:03}'))]",
                    i + 1
                )),
            })
        };
        let deeper = variables(200, |i| match i {
            199 => json!("x"),
            _ => json!(call(i, "createArray")),
        });
        let repeated = format!("[createArray({})]", vec!["variables('a')"; 5000].join(","));
        let join = json!({"variables": {
            "s": "x".repeat(100_000),
            "a": format!("[split('{}', ',')]", ",".repeat(1000)),
            "j": "[join(variables('a'), variables('s'))]",
        }});
        let union = json!({"variables": {
            "a": format!("[split('{}', ',')]", ",".repeat(20_000)),
            "u": "[union(variables('a'), variables('a'))]",
        }});
        let copies = json!({"resources": [{
            "type": "Microsoft.ManagedIdentity/userAssignedIdentities", "apiVersion": "1",
            "name": "[concat('n', copyIndex())]", "tags": {"t": "x".repeat(10_000)},
            "copy": {"name": "c", "count": 800},
        }]});
        let mut nested = json!("x");
        for _ in 0..70 {
            nested = json!([nested]);
        }
        refused(vec![
            doubling("concat"),
            doubling("createArray"),
            deeper,
            json!({"variables": {"a": "x".repeat(10_000), "b": repeated}}),
            join,
            union,
            copies,
            json!({ "variables": { "a": nested } }),
        ]);
    }

    #[test]
    fn refuses_resources_that_wait_for_each_other_or_themselves() {
        let identity = |name: &str, on: &str| {
            json!({"type": "Microsoft.ManagedIdentity/userAssignedIdentities", "apiVersion": "1",
                   "name": name, "location": format!("[reference('{on}').x]")})
        };
        refused(vec![json!({"resources": [identity("a", "a")]})]);
    }
}
