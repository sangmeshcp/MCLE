//! Parses and validates Amazon States Language (JSONPath) into the engine's program.

use crate::{intrinsics, jsonpath, tasks};
use mcle_engine_workflow::{too_deep, Block, Catch, Handlers, Node, Program, Retry, Step};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashSet};

/// The largest definition `CreateStateMachine` accepts.
pub const MAX_DEFINITION: usize = 1_048_576;
/// Parallel and Map states nested deeper than this are refused.
const MAX_NESTING: usize = 16;

pub const UNSUPPORTED_JSONATA: &str = "MCLE does not support JSONata: QueryLanguage \"JSONata\" \
     definitions cannot run here. Use JSONPath (the default query language).";

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub message: String,
    pub location: String,
}

#[derive(Default)]
struct Parser {
    blocks: Vec<Block>,
    names: HashSet<String>,
    problems: Vec<Diagnostic>,
}

pub fn parse(definition: &str) -> Result<Program, Vec<Diagnostic>> {
    let one = |code, message: String| {
        vec![Diagnostic {
            code,
            message,
            location: "/".into(),
        }]
    };
    if definition.len() > MAX_DEFINITION {
        return Err(one(
            "SCHEMA_VALIDATION_FAILED",
            "the definition is larger than 1048576 bytes".into(),
        ));
    }
    let doc: Value = serde_json::from_str(definition)
        .map_err(|e| one("INVALID_JSON_DESCRIPTION", e.to_string()))?;
    // The compiled program is stored a few levels deeper than the definition.
    if too_deep(&doc) {
        return Err(one(
            "SCHEMA_VALIDATION_FAILED",
            "the definition is nested too deeply".into(),
        ));
    }
    let mut p = Parser::default();
    p.query_language(&doc, "");
    let timeout_ms = match doc.get("TimeoutSeconds") {
        None => None,
        Some(v) => match v.as_u64() {
            Some(n) => Some(n.saturating_mul(1000)),
            None => {
                p.schema(
                    "/TimeoutSeconds",
                    "TimeoutSeconds must be a positive integer",
                );
                None
            }
        },
    };
    p.machine(&doc, "", 0);
    if p.problems.is_empty() {
        Ok(Program {
            blocks: p.blocks,
            timeout_ms,
        })
    } else {
        Err(p.problems)
    }
}

/// What each state type may carry, beyond `Type` and `Comment`.
fn fields(ty: &str) -> Option<&'static [&'static str]> {
    Some(match ty {
        "Pass" => &[
            "InputPath",
            "OutputPath",
            "ResultPath",
            "Parameters",
            "Result",
            "Next",
            "End",
            "Assign",
        ],
        "Task" => &[
            "InputPath",
            "OutputPath",
            "ResultPath",
            "Parameters",
            "ResultSelector",
            "Next",
            "End",
            "Resource",
            "Retry",
            "Catch",
            "TimeoutSeconds",
            "TimeoutSecondsPath",
            "HeartbeatSeconds",
            "HeartbeatSecondsPath",
            "Credentials",
            "Assign",
        ],
        "Choice" => &["InputPath", "OutputPath", "Choices", "Default", "Assign"],
        "Wait" => &[
            "InputPath",
            "OutputPath",
            "Next",
            "End",
            "Seconds",
            "SecondsPath",
            "Timestamp",
            "TimestampPath",
            "Assign",
        ],
        "Succeed" => &["InputPath", "OutputPath"],
        "Fail" => &["Error", "ErrorPath", "Cause", "CausePath"],
        "Parallel" => &[
            "InputPath",
            "OutputPath",
            "ResultPath",
            "Parameters",
            "ResultSelector",
            "Next",
            "End",
            "Branches",
            "Retry",
            "Catch",
            "Assign",
        ],
        "Map" => &[
            "InputPath",
            "OutputPath",
            "ResultPath",
            "Parameters",
            "ResultSelector",
            "Next",
            "End",
            "Iterator",
            "ItemProcessor",
            "ItemsPath",
            "ItemSelector",
            "MaxConcurrency",
            "MaxConcurrencyPath",
            "Retry",
            "Catch",
            "Assign",
        ],
        _ => return None,
    })
}

impl Parser {
    fn problem(&mut self, code: &'static str, location: &str, message: impl Into<String>) {
        if self.problems.len() < 100 {
            self.problems.push(Diagnostic {
                code,
                message: message.into(),
                location: location.into(),
            });
        }
    }

    fn schema(&mut self, location: &str, message: impl Into<String>) {
        self.problem("SCHEMA_VALIDATION_FAILED", location, message);
    }

    fn query_language(&mut self, v: &Value, location: &str) {
        match v.get("QueryLanguage").and_then(Value::as_str) {
            None | Some("JSONPath") => {}
            Some("JSONata") => {
                self.schema(&format!("{location}/QueryLanguage"), UNSUPPORTED_JSONATA)
            }
            Some(other) => self.schema(
                &format!("{location}/QueryLanguage"),
                format!("unknown QueryLanguage {other}"),
            ),
        }
    }

    fn path(&mut self, v: &Value, location: &str) {
        let ok = v.as_str().is_some_and(|s| jsonpath::parse(s).is_ok());
        if !ok {
            self.schema(location, format!("{v} is not a valid JSONPath"));
        }
    }

    /// A reference path: child and index access only.
    fn reference(&mut self, v: &Value, location: &str) {
        let ok = v
            .as_str()
            .and_then(|s| jsonpath::parse(s).ok())
            .is_some_and(|p| p.definite() && !p.context && p.variable.is_none());
        if !ok {
            self.schema(location, format!("{v} is not a valid Reference Path"));
        }
    }

    fn template(&mut self, v: &Value, location: &str) {
        match v {
            Value::Object(o) => {
                for (k, v) in o {
                    let at = format!("{location}/{k}");
                    match k.strip_suffix(".$") {
                        Some(_) => {
                            let ok = v.as_str().is_some_and(|s| {
                                if s.starts_with('$') {
                                    jsonpath::parse(s).is_ok()
                                } else {
                                    intrinsics::parse(s).is_ok()
                                }
                            });
                            if !ok {
                                self.schema(
                                    &at,
                                    "The value for the field must be a valid JSONPath or \
                                     intrinsic function",
                                );
                            }
                        }
                        None => self.template(v, &at),
                    }
                }
            }
            Value::Array(a) => {
                for (i, v) in a.iter().enumerate() {
                    self.template(v, &format!("{location}[{i}]"));
                }
            }
            _ => {}
        }
    }

    /// The I/O processing fields of a state, as the dialect reads them.
    fn io(&mut self, s: &Map<String, Value>, at: &str) -> Value {
        let mut o = Map::new();
        for (field, key) in [
            ("InputPath", "ip"),
            ("OutputPath", "op"),
            ("ResultPath", "rp"),
        ] {
            if let Some(v) = s.get(field) {
                if !v.is_null() {
                    let at = format!("{at}/{field}");
                    if field == "ResultPath" {
                        self.reference(v, &at);
                    } else {
                        self.path(v, &at);
                    }
                }
                o.insert(key.into(), v.clone());
            }
        }
        for (field, key) in [
            ("Parameters", "params"),
            ("ResultSelector", "rs"),
            ("Assign", "assign"),
        ] {
            if let Some(v) = s.get(field) {
                self.template(v, &format!("{at}/{field}"));
                o.insert(key.into(), v.clone());
            }
        }
        if let Some(r) = s.get("Result") {
            o.insert("result".into(), r.clone());
        }
        Value::Object(o)
    }

    /// Parses `{StartAt, States}` into a new block and returns its index.
    fn machine(&mut self, doc: &Value, at: &str, depth: usize) -> usize {
        let index = self.blocks.len();
        self.blocks.push(Block::default());
        if depth > MAX_NESTING {
            self.schema(at, "states are nested too deeply");
            return index;
        }
        let Some(states) = doc.get("States").and_then(Value::as_object) else {
            self.schema(&format!("{at}/States"), "the field 'States' is required");
            return index;
        };
        let start = doc
            .get("StartAt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !states.contains_key(start) {
            self.problem(
                "MISSING_TRANSITION_TARGET",
                &format!("{at}/StartAt"),
                format!("StartAt '{start}' is not a state of this machine"),
            );
        }
        let mut steps = std::collections::BTreeMap::new();
        for (name, state) in states {
            let here = format!("{at}/States/{name}");
            if name.chars().count() > 80 {
                self.schema(&here, "state names are at most 80 characters");
            }
            if !self.names.insert(name.clone()) {
                self.problem(
                    "DUPLICATE_STATE_NAME",
                    &here,
                    format!("duplicate state '{name}'"),
                );
            }
            if let Some(step) = self.state(state, &here, depth) {
                steps.insert(name.clone(), step);
            }
        }
        // Every state is a target of StartAt, Next, Default or Catch.
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut todo = vec![start];
        while let Some(n) = todo.pop() {
            let Some(step) = steps.get(n) else { continue };
            if seen.insert(n) {
                for t in targets(step) {
                    todo.push(t);
                }
            }
        }
        for (name, step) in &steps {
            let here = format!("{at}/States/{name}");
            for t in targets(step) {
                if !states.contains_key(t) {
                    self.problem(
                        "MISSING_TRANSITION_TARGET",
                        &here,
                        format!("'{t}' is not a state of this machine"),
                    );
                }
            }
            if !seen.contains(name.as_str()) && states.contains_key(start) {
                self.problem(
                    "MISSING_TRANSITION_TARGET",
                    &here,
                    format!("State '{name}' is not reachable"),
                );
            }
        }
        self.blocks[index] = Block {
            start: start.to_string(),
            steps,
        };
        index
    }

    fn state(&mut self, state: &Value, at: &str, depth: usize) -> Option<Step> {
        let Some(s) = state.as_object() else {
            self.schema(at, "a state must be an object");
            return None;
        };
        let ty = s.get("Type").and_then(Value::as_str).unwrap_or_default();
        let Some(allowed) = fields(ty) else {
            self.schema(&format!("{at}/Type"), format!("unknown state type '{ty}'"));
            return None;
        };
        self.query_language(state, at);
        for k in s.keys() {
            if !allowed.contains(&k.as_str())
                && !matches!(k.as_str(), "Type" | "Comment" | "QueryLanguage")
            {
                self.schema(
                    &format!("{at}/{k}"),
                    format!("Field '{k}' is not supported"),
                );
            }
        }
        let next = s.get("Next").and_then(Value::as_str).map(str::to_string);
        if allowed.contains(&"End") {
            let end = s.get("End") == Some(&Value::Bool(true));
            if next.is_some() == end {
                self.schema(at, "exactly one of 'Next' and 'End' is required");
            }
        }
        let mut io = self.io(s, at);
        let node = match ty {
            "Pass" => Node::Assign { output: io },
            "Succeed" => Node::Succeed { output: io },
            "Fail" => {
                let mut o = json!({ "k": "fail" });
                for (lit, path, k, kp) in [
                    ("Error", "ErrorPath", "e", "ep"),
                    ("Cause", "CausePath", "c", "cp"),
                ] {
                    if s.contains_key(lit) && s.contains_key(path) {
                        self.schema(at, format!("'{lit}' and '{path}' are exclusive"));
                    }
                    o[k] = s.get(lit).cloned().unwrap_or(Value::Null);
                    o[kp] = s.get(path).cloned().unwrap_or(Value::Null);
                }
                Node::Fail { error: o }
            }
            "Wait" => {
                let given: Vec<&str> = ["Seconds", "SecondsPath", "Timestamp", "TimestampPath"]
                    .into_iter()
                    .filter(|k| s.contains_key(*k))
                    .collect();
                let mut until = json!({ "k": "until" });
                if let Some(v) = s.get("InputPath") {
                    until["ip"] = v.clone();
                }
                match given.as_slice() {
                    ["Seconds"] => match s["Seconds"].as_u64() {
                        Some(n) => until["s"] = json!(n),
                        None => self.schema(at, "Seconds must be a non-negative integer"),
                    },
                    ["Timestamp"] => {
                        let t = s["Timestamp"].as_str().unwrap_or_default();
                        if crate::expr::parse_time(t).is_none() {
                            self.schema(at, "Timestamp must be an RFC3339 timestamp");
                        }
                        until["t"] = json!(t);
                    }
                    ["SecondsPath"] => {
                        self.path(&s["SecondsPath"], at);
                        until["sp"] = s["SecondsPath"].clone();
                    }
                    ["TimestampPath"] => {
                        self.path(&s["TimestampPath"], at);
                        until["tp"] = s["TimestampPath"].clone();
                    }
                    _ => self.schema(at, "a Wait state needs exactly one time field"),
                }
                Node::Wait { until, output: io }
            }
            "Choice" => self.choice(s, at, &io),
            "Task" => {
                let resource = s
                    .get("Resource")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let task = match tasks::resolve_resource(resource) {
                    Ok(t) => t,
                    Err(m) => {
                        self.schema(&format!("{at}/Resource"), m);
                        Value::Null
                    }
                };
                if s.contains_key("Credentials") {
                    self.schema(
                        at,
                        "MCLE: task Credentials (cross-account roles) are not supported",
                    );
                }
                let timeout = self.seconds(s, "Timeout", at);
                let heartbeat = self.seconds(s, "Heartbeat", at);
                io["k"] = json!("input");
                Node::Task {
                    task,
                    input: io.clone(),
                    output: io,
                    timeout,
                    heartbeat,
                    handlers: self.handlers(s, at),
                }
            }
            "Parallel" => {
                let branches: Vec<usize> = match s.get("Branches").and_then(Value::as_array) {
                    Some(b) if !b.is_empty() => b
                        .iter()
                        .enumerate()
                        .map(|(i, b)| self.machine(b, &format!("{at}/Branches[{i}]"), depth + 1))
                        .collect(),
                    _ => {
                        self.schema(at, "'Branches' must be a non-empty array");
                        Vec::new()
                    }
                };
                io["k"] = json!("input");
                Node::Parallel {
                    input: io.clone(),
                    branches,
                    output: io,
                    handlers: self.handlers(s, at),
                    shared: Vec::new(),
                    concurrency: Value::Null,
                }
            }
            "Map" => {
                let processor = s.get("ItemProcessor").or_else(|| s.get("Iterator"));
                let body = match processor {
                    Some(p) => {
                        if p["ProcessorConfig"]["Mode"].as_str() == Some("DISTRIBUTED") {
                            self.schema(at, "MCLE: distributed Map is not supported");
                        }
                        self.machine(p, &format!("{at}/ItemProcessor"), depth + 1)
                    }
                    None => {
                        self.schema(at, "a Map state needs 'ItemProcessor'");
                        0
                    }
                };
                let items = s.get("ItemsPath").cloned().unwrap_or_else(|| json!("$"));
                self.path(&items, &format!("{at}/ItemsPath"));
                // `Parameters` is the older name of `ItemSelector`.
                let selector = match (s.get("ItemSelector"), s.get("Parameters")) {
                    (Some(sel), _) => {
                        self.template(sel, &format!("{at}/ItemSelector"));
                        Some(sel.clone())
                    }
                    (None, p) => p.cloned(),
                };
                let mut input = io.clone();
                input["k"] = json!("input");
                if let Some(o) = input.as_object_mut() {
                    o.remove("params");
                }
                let mut sel = json!({ "k": "selector" });
                if let Some(t) = selector {
                    sel["sel"] = t;
                }
                let concurrency = match (s.get("MaxConcurrency"), s.get("MaxConcurrencyPath")) {
                    (Some(n), None) if n.is_u64() => json!({ "k": "literal", "n": n }),
                    (None, Some(p)) => {
                        self.path(p, at);
                        json!({ "k": "number", "path": p })
                    }
                    (None, None) => Value::Null,
                    _ => {
                        self.schema(at, "MaxConcurrency must be a non-negative integer");
                        Value::Null
                    }
                };
                Node::Map {
                    input,
                    items: json!({ "k": "path", "path": items }),
                    selector: sel,
                    body,
                    concurrency,
                    output: io,
                    handlers: self.handlers(s, at),
                    shared: Vec::new(),
                }
            }
            _ => return None,
        };
        Some(Step {
            ty: ty.into(),
            node,
            next,
        })
    }

    fn seconds(&mut self, s: &Map<String, Value>, what: &str, at: &str) -> Option<Value> {
        let (literal, path) = (format!("{what}Seconds"), format!("{what}SecondsPath"));
        match (s.get(&literal), s.get(&path)) {
            (Some(n), None) => {
                if n.as_u64().is_none_or(|n| n == 0) {
                    self.schema(at, format!("{literal} must be a positive integer"));
                }
                Some(json!({ "k": "seconds", "s": n }))
            }
            (None, Some(p)) => {
                self.path(p, at);
                Some(json!({ "k": "seconds", "sp": p }))
            }
            (None, None) => None,
            _ => {
                self.schema(at, format!("'{literal}' and '{path}' are exclusive"));
                None
            }
        }
    }

    fn choice(&mut self, s: &Map<String, Value>, at: &str, io: &Value) -> Node {
        let mut branches = Vec::new();
        let choices = s.get("Choices").and_then(Value::as_array);
        if choices.is_none_or(Vec::is_empty) {
            self.schema(at, "'Choices' must be a non-empty array");
        }
        for (i, c) in choices.into_iter().flatten().enumerate() {
            let here = format!("{at}/Choices[{i}]");
            self.rule(c, &here, true);
            let mut condition = json!({ "k": "rule", "rule": c });
            if let Some(ip) = s.get("InputPath") {
                condition["ip"] = ip.clone();
            }
            let mut output = io.clone();
            if let Some(o) = output.as_object_mut() {
                match c.get("Assign") {
                    Some(a) => {
                        self.template(a, &format!("{here}/Assign"));
                        o.insert("assign".into(), a.clone());
                    }
                    None => {
                        o.remove("assign");
                    }
                }
            }
            let next = c["Next"].as_str().map(str::to_string);
            branches.push((condition, next, output));
        }
        let default = s
            .get("Default")
            .and_then(Value::as_str)
            .map(|d| (Some(d.to_string()), io.clone()));
        Node::Choice {
            branches,
            default,
            no_match: Some("States.NoChoiceMatched".into()),
        }
    }

    fn rule(&mut self, r: &Value, at: &str, top: bool) {
        const TYPED: [(&str, &[&str]); 4] = [
            (
                "String",
                &[
                    "Equals",
                    "LessThan",
                    "GreaterThan",
                    "LessThanEquals",
                    "GreaterThanEquals",
                ],
            ),
            (
                "Numeric",
                &[
                    "Equals",
                    "LessThan",
                    "GreaterThan",
                    "LessThanEquals",
                    "GreaterThanEquals",
                ],
            ),
            (
                "Timestamp",
                &[
                    "Equals",
                    "LessThan",
                    "GreaterThan",
                    "LessThanEquals",
                    "GreaterThanEquals",
                ],
            ),
            ("Boolean", &["Equals"]),
        ];
        let Some(o) = r.as_object() else {
            return self.schema(at, "a choice rule must be an object");
        };
        if top != o.contains_key("Next") {
            self.schema(at, "only top-level choice rules have 'Next'");
        }
        for k in ["And", "Or"] {
            if let Some(a) = o.get(k).and_then(Value::as_array) {
                for (i, x) in a.iter().enumerate() {
                    self.rule(x, &format!("{at}/{k}[{i}]"), false);
                }
                return;
            }
        }
        if let Some(x) = o.get("Not") {
            return self.rule(x, &format!("{at}/Not"), false);
        }
        match o.get("Variable") {
            Some(v) => self.path(v, &format!("{at}/Variable")),
            None => return self.schema(at, "'Variable' is required"),
        }
        let ops: Vec<&String> = o
            .keys()
            .filter(|k| !matches!(k.as_str(), "Variable" | "Next" | "Assign" | "Comment"))
            .collect();
        let known = |op: &str| {
            let base = op.strip_suffix("Path").unwrap_or(op);
            matches!(
                op,
                "IsNull"
                    | "IsPresent"
                    | "IsNumeric"
                    | "IsString"
                    | "IsBoolean"
                    | "IsTimestamp"
                    | "StringMatches"
            ) || TYPED
                .iter()
                .any(|(t, cmps)| base.strip_prefix(t).is_some_and(|c| cmps.contains(&c)))
        };
        if ops.len() != 1 || !known(ops[0]) {
            self.schema(at, "a choice rule needs exactly one comparison operator");
        }
    }

    fn handlers(&mut self, s: &Map<String, Value>, at: &str) -> Handlers {
        let mut h = Handlers::default();
        for (field, is_retry) in [("Retry", true), ("Catch", false)] {
            let Some(list) = s.get(field) else { continue };
            let Some(list) = list.as_array() else {
                self.schema(at, format!("'{field}' must be an array"));
                continue;
            };
            for (i, item) in list.iter().enumerate() {
                let here = format!("{at}/{field}[{i}]");
                let errors = item["ErrorEquals"].as_array();
                let all = errors.is_some_and(|e| e.iter().any(|e| e == "States.ALL"));
                if errors.is_none_or(|e| e.is_empty() || !e.iter().all(Value::is_string)) {
                    self.schema(&here, "'ErrorEquals' must be a non-empty array of strings");
                }
                if all && (i + 1 != list.len() || errors.is_some_and(|e| e.len() != 1)) {
                    self.schema(&here, "States.ALL must appear alone in the last entry");
                }
                if is_retry {
                    let number = |k: &str, default: f64| item[k].as_f64().unwrap_or(default);
                    let backoff = number("BackoffRate", 2.0);
                    if backoff < 1.0 {
                        self.schema(&here, "BackoffRate must be at least 1.0");
                    }
                    let jitter = item["JitterStrategy"].as_str().unwrap_or("NONE");
                    if !matches!(jitter, "FULL" | "NONE") {
                        self.schema(&here, "JitterStrategy must be FULL or NONE");
                    }
                    h.retry.push(Retry {
                        matches: item["ErrorEquals"].clone(),
                        max_attempts: number("MaxAttempts", 3.0).clamp(0.0, 99_999_999.0) as u32,
                        interval_ms: (number("IntervalSeconds", 1.0).max(0.0) * 1000.0) as u64,
                        backoff,
                        max_delay_ms: item["MaxDelaySeconds"]
                            .as_u64()
                            .map(|s| s.saturating_mul(1000)),
                        jitter: jitter == "FULL",
                    });
                } else {
                    let next = item["Next"].as_str().map(str::to_string);
                    if next.is_none() {
                        self.schema(&here, "'Next' is required");
                    }
                    let mut output = Map::new();
                    if let Some(rp) = item.get("ResultPath") {
                        if !rp.is_null() {
                            self.reference(rp, &here);
                        }
                        output.insert("rp".into(), rp.clone());
                    }
                    if let Some(a) = item.get("Assign") {
                        self.template(a, &format!("{here}/Assign"));
                        output.insert("assign".into(), a.clone());
                    }
                    h.catch.push(Catch {
                        matches: item["ErrorEquals"].clone(),
                        output: Value::Object(output),
                        next,
                    });
                }
            }
        }
        h
    }
}

fn targets(step: &Step) -> Vec<&str> {
    let mut out: Vec<&str> = step.next.as_deref().into_iter().collect();
    match &step.node {
        Node::Choice {
            branches, default, ..
        } => {
            out.extend(branches.iter().filter_map(|b| b.1.as_deref()));
            out.extend(default.as_ref().and_then(|d| d.0.as_deref()));
        }
        Node::Task { handlers, .. }
        | Node::Parallel { handlers, .. }
        | Node::Map { handlers, .. } => {
            out.extend(handlers.catch.iter().filter_map(|c| c.next.as_deref()));
        }
        _ => {}
    }
    out
}

/// The message of `InvalidDefinition` for the first problem.
pub fn message(problems: &[Diagnostic]) -> String {
    let p = problems.first();
    format!(
        "Invalid State Machine Definition: '{}: {} at {}'",
        p.map_or("SCHEMA_VALIDATION_FAILED", |p| p.code),
        p.map_or("", |p| p.message.as_str()),
        p.map_or("/", |p| p.location.as_str()),
    )
}
