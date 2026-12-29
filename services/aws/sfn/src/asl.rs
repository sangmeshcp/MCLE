//! Parses and validates Amazon States Language, in JSONPath and JSONata, into the engine's program.

use crate::{intrinsics, jsonpath, states, tasks};
use mcle_engine_workflow::{too_deep, Block, Catch, Handlers, Node, Program, Retry, Step};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashSet};

/// The largest definition `CreateStateMachine` accepts.
pub const MAX_DEFINITION: usize = 1_048_576;
/// Parallel and Map states nested deeper than this are refused.
const MAX_NESTING: usize = 16;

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
    /// The machine's `QueryLanguage` is JSONata.
    jsonata: bool,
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
    p.jsonata = p.query_language(&doc, "", false);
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

/// One state on its own, as `TestState` takes it: a state object, or a definition and the name
/// of one of its states. Checked exactly as in a definition, but its targets need not exist.
pub fn parse_state(
    definition: &str,
    state_name: Option<&str>,
) -> Result<(String, Step), Vec<Diagnostic>> {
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
    if too_deep(&doc) {
        return Err(one(
            "SCHEMA_VALIDATION_FAILED",
            "the definition is nested too deeply".into(),
        ));
    }
    let mut p = Parser::default();
    let (name, state) = if doc.get("States").is_some() {
        p.jsonata = p.query_language(&doc, "", false);
        let name = state_name.ok_or_else(|| {
            one(
                "SCHEMA_VALIDATION_FAILED",
                "'stateName' is required with a state machine definition".into(),
            )
        })?;
        let state = doc["States"].get(name).ok_or_else(|| {
            one(
                "MISSING_TRANSITION_TARGET",
                format!("'{name}' is not a state of this machine"),
            )
        })?;
        (name.to_string(), state)
    } else {
        (state_name.unwrap_or("TestState").to_string(), &doc)
    };
    let step = p.state(state, &format!("/States/{name}"), 0);
    match step.filter(|_| p.problems.is_empty()) {
        Some(step) => Ok((name, step)),
        None => Err(p.problems),
    }
}

fn distributed(s: &Map<String, Value>) -> bool {
    let p = s.get("ItemProcessor").or_else(|| s.get("Iterator"));
    p.is_some_and(|p| p["ProcessorConfig"]["Mode"].as_str() == Some("DISTRIBUTED"))
}

/// Map fields that need a distributed processor.
const DISTRIBUTED_FIELDS: [&str; 8] = [
    "ItemReader",
    "ItemBatcher",
    "ResultWriter",
    "Label",
    "ToleratedFailureCount",
    "ToleratedFailureCountPath",
    "ToleratedFailurePercentage",
    "ToleratedFailurePercentagePath",
];

/// What a JSONata state type may carry, beyond `Type`, `Comment` and `QueryLanguage`.
fn jsonata_fields(ty: &str) -> Option<&'static [&'static str]> {
    Some(match ty {
        "Pass" => &["Output", "Assign", "Next", "End"],
        "Task" => &[
            "Resource",
            "Arguments",
            "Output",
            "Assign",
            "Next",
            "End",
            "Retry",
            "Catch",
            "TimeoutSeconds",
            "HeartbeatSeconds",
            "Credentials",
        ],
        "Choice" => &["Choices", "Default", "Output", "Assign"],
        "Wait" => &["Seconds", "Timestamp", "Output", "Assign", "Next", "End"],
        "Succeed" => &["Output"],
        "Fail" => &["Error", "Cause"],
        "Parallel" => &[
            "Branches",
            "Arguments",
            "Output",
            "Assign",
            "Next",
            "End",
            "Retry",
            "Catch",
        ],
        "Map" => &[
            "ItemProcessor",
            "Iterator",
            "Items",
            "ItemSelector",
            "MaxConcurrency",
            "ItemReader",
            "ItemBatcher",
            "ResultWriter",
            "Label",
            "ToleratedFailureCount",
            "ToleratedFailurePercentage",
            "Output",
            "Assign",
            "Next",
            "End",
            "Retry",
            "Catch",
        ],
        _ => return None,
    })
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
            "ItemReader",
            "ItemBatcher",
            "ResultWriter",
            "Label",
            "ToleratedFailureCount",
            "ToleratedFailureCountPath",
            "ToleratedFailurePercentage",
            "ToleratedFailurePercentagePath",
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

    /// Whether the machine or state at `location` uses JSONata.
    fn query_language(&mut self, v: &Value, location: &str, inherited: bool) -> bool {
        let at = format!("{location}/QueryLanguage");
        match v.get("QueryLanguage") {
            None => inherited,
            Some(Value::String(q)) if q == "JSONata" => true,
            Some(Value::String(q)) if q == "JSONPath" => {
                if inherited {
                    self.schema(
                        &at,
                        "a state of a JSONata state machine cannot use JSONPath",
                    );
                }
                inherited
            }
            Some(other) => {
                self.schema(&at, format!("unknown QueryLanguage {other}"));
                inherited
            }
        }
    }

    fn expressions(&mut self, v: &Value, at: &str, allowed: states::Allowed) {
        let mut problems = Vec::new();
        states::check(v, at, allowed, &mut problems);
        for (at, why) in problems {
            self.schema(&at, why);
        }
    }

    /// `Assign`: an object naming variables.
    fn assign_names(&mut self, v: &Value, at: &str, jsonata: bool) {
        let Some(o) = v.as_object() else {
            return self.schema(at, "'Assign' must be an object");
        };
        for k in o.keys() {
            let name = match jsonata {
                true => k.as_str(),
                false => k.strip_suffix(".$").unwrap_or(k),
            };
            if !states::variable_name(name) {
                self.schema(
                    &format!("{at}/{k}"),
                    format!("invalid variable name '{name}'"),
                );
            }
        }
    }

    /// The `Output` and `Assign` of a JSONata state, rule or catcher.
    fn outputs(&mut self, s: &Map<String, Value>, at: &str, allowed: states::Allowed) -> Value {
        let mut o = json!({ "q": "n" });
        if let Some(v) = s.get("Output") {
            self.expressions(v, &format!("{at}/Output"), allowed);
            o["output"] = v.clone();
        }
        if let Some(v) = s.get("Assign") {
            self.assign_names(v, &format!("{at}/Assign"), true);
            self.expressions(v, &format!("{at}/Assign"), allowed);
            o["assign"] = v.clone();
        }
        o
    }

    /// The program's form of a JSONata field, checking its expressions.
    fn field(&mut self, s: &Map<String, Value>, name: &str, kind: &str, at: &str) -> Value {
        let mut o = json!({ "q": "n", "k": kind, "f": name });
        if let Some(v) = s.get(name) {
            self.expressions(v, &format!("{at}/{name}"), states::Allowed::default());
            o["t"] = v.clone();
        }
        o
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
                if field == "Assign" {
                    self.assign_names(v, &format!("{at}/{field}"), false);
                }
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
        let jsonata = self.query_language(state, at, self.jsonata);
        let Some(allowed) = (match jsonata {
            true => jsonata_fields(ty),
            false => fields(ty),
        }) else {
            self.schema(&format!("{at}/Type"), format!("unknown state type '{ty}'"));
            return None;
        };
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
        if jsonata {
            let node = self.jsonata_node(ty, s, at, depth)?;
            return Some(Step {
                ty: ty.into(),
                node,
                next,
            });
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
                let task = self.resource(s, resource, at);
                let timeout = self.seconds(s, "Timeout", at);
                let heartbeat = self.seconds(s, "Heartbeat", at);
                io["k"] = json!("input");
                Node::Task {
                    task,
                    input: io.clone(),
                    output: io,
                    timeout,
                    heartbeat,
                    handlers: self.handlers(s, at, false),
                }
            }
            "Parallel" => {
                let branches = self.branches(s, at, depth);
                io["k"] = json!("input");
                Node::Parallel {
                    input: io.clone(),
                    branches,
                    output: io,
                    handlers: self.handlers(s, at, false),
                    shared: Vec::new(),
                    concurrency: Value::Null,
                }
            }
            "Map" if distributed(s) => self.distributed(s, at, depth, false),
            "Map" => {
                self.inline_only(s, at);
                let body = self.processor(s, at, depth);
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
                    handlers: self.handlers(s, at, false),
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

    /// The fields only a distributed Map reads.
    fn inline_only(&mut self, s: &Map<String, Value>, at: &str) {
        for field in DISTRIBUTED_FIELDS {
            if s.contains_key(field) {
                self.schema(
                    &format!("{at}/{field}"),
                    format!("Field '{field}' needs a distributed ItemProcessor"),
                );
            }
        }
    }

    /// A distributed Map: a task of family `map` (see `crate::map`).
    fn distributed(
        &mut self,
        s: &Map<String, Value>,
        at: &str,
        depth: usize,
        jsonata: bool,
    ) -> Node {
        let p = s
            .get("ItemProcessor")
            .or_else(|| s.get("Iterator"))
            .cloned()
            .unwrap_or_default();
        let here = format!("{at}/ItemProcessor");
        // Its states are checked here; a child execution compiles them again.
        self.machine(&p, &here, depth + 1);
        let express = match p["ProcessorConfig"]["ExecutionType"].as_str() {
            Some("STANDARD") => false,
            Some("EXPRESS") => true,
            _ => {
                self.schema(
                    &format!("{here}/ProcessorConfig"),
                    "a distributed Map needs ExecutionType STANDARD or EXPRESS",
                );
                false
            }
        };
        let mut child = json!({ "StartAt": p["StartAt"], "States": p["States"] });
        if self.jsonata {
            child["QueryLanguage"] = json!("JSONata");
        }
        let label = match s.get("Label") {
            Some(Value::String(l))
                if !l.is_empty()
                    && l.chars().count() <= 40
                    && !l
                        .chars()
                        .any(|c| c.is_whitespace() || "?*<>{}[]:;,\\|^~$#%&`\"".contains(c)) =>
            {
                l.clone()
            }
            None => {
                let name = at.rsplit('/').next().unwrap_or("Map");
                name.chars()
                    .filter(|c| !c.is_whitespace() && *c != ':')
                    .take(40)
                    .collect()
            }
            Some(_) => {
                self.schema(
                    &format!("{at}/Label"),
                    "Label must be at most 40 characters",
                );
                String::new()
            }
        };
        let arguments = if jsonata { "Arguments" } else { "Parameters" };
        if let Some(r) = s.get("ItemReader") {
            let at = format!("{at}/ItemReader");
            self.only(r, &at, &["Resource", arguments, "ReaderConfig"]);
            let config = &r["ReaderConfig"];
            self.only(
                config,
                &format!("{at}/ReaderConfig"),
                &[
                    "InputType",
                    "CSVHeaderLocation",
                    "CSVHeaders",
                    "CSVDelimiter",
                    "MaxItems",
                    "MaxItemsPath",
                    "ItemsPointer",
                ],
            );
            match r["Resource"].as_str() {
                Some("arn:aws:states:::s3:listObjectsV2") => {}
                Some("arn:aws:states:::s3:getObject") => {
                    if !matches!(config["InputType"].as_str(), Some("CSV" | "JSON" | "JSONL")) {
                        self.schema(
                            &at,
                            "MCLE: ReaderConfig.InputType must be CSV, JSON or JSONL",
                        );
                    }
                }
                _ => self.schema(&at, "MCLE: the ItemReader resource is not supported"),
            }
            self.map_template(&r[arguments], &format!("{at}/{arguments}"), jsonata);
            if s.contains_key("Items") || s.contains_key("ItemsPath") {
                self.schema(&at, "ItemReader and Items or ItemsPath are exclusive");
            }
        }
        if let Some(b) = s.get("ItemBatcher") {
            let at = format!("{at}/ItemBatcher");
            self.only(
                b,
                &at,
                &[
                    "MaxItemsPerBatch",
                    "MaxItemsPerBatchPath",
                    "MaxInputBytesPerBatch",
                    "MaxInputBytesPerBatchPath",
                    "BatchInput",
                ],
            );
            if b.as_object()
                .is_none_or(|b| !b.keys().any(|k| k.starts_with("Max")))
            {
                self.schema(
                    &at,
                    "ItemBatcher needs MaxItemsPerBatch or MaxInputBytesPerBatch",
                );
            }
            if let Some(v) = b.get("BatchInput") {
                self.map_template(v, &format!("{at}/BatchInput"), jsonata);
            }
        }
        if let Some(w) = s.get("ResultWriter") {
            let at = format!("{at}/ResultWriter");
            self.only(w, &at, &["Resource", arguments]);
            if w["Resource"].as_str() != Some("arn:aws:states:::s3:putObject") {
                self.schema(&at, "MCLE: the ResultWriter resource must be s3:putObject");
            }
            self.map_template(&w[arguments], &format!("{at}/{arguments}"), jsonata);
        }
        for name in [
            "MaxConcurrency",
            "ToleratedFailureCount",
            "ToleratedFailurePercentage",
        ] {
            match s.get(name) {
                Some(v) if v.is_number() => {}
                Some(v)
                    if jsonata && v.as_str().is_some_and(|x| states::expression(x).is_some()) =>
                {
                    self.expressions(v, &format!("{at}/{name}"), Default::default());
                }
                Some(_) => self.schema(&format!("{at}/{name}"), format!("{name} must be a number")),
                None => {}
            }
            if let Some(v) = s.get(&format!("{name}Path")) {
                self.path(v, &format!("{at}/{name}Path"));
            }
        }
        let selector = s.get("ItemSelector").or_else(|| s.get("Parameters"));
        if let Some(sel) = selector {
            self.map_template(sel, &format!("{at}/ItemSelector"), jsonata);
        }
        let mut spec = Map::new();
        for field in DISTRIBUTED_FIELDS.iter().chain(
            [
                "ItemSelector",
                "Parameters",
                "MaxConcurrency",
                "MaxConcurrencyPath",
            ]
            .iter(),
        ) {
            if let Some(v) = s.get(*field) {
                spec.insert((*field).to_string(), v.clone());
            }
        }
        let items = match jsonata {
            true => self.field(s, "Items", "items", at),
            false => {
                let path = s.get("ItemsPath").cloned().unwrap_or_else(|| json!("$"));
                self.path(&path, &format!("{at}/ItemsPath"));
                json!({ "k": "path", "path": path })
            }
        };
        let (input, output) = match jsonata {
            true => {
                let allowed = states::Allowed {
                    result: true,
                    error_output: false,
                };
                (
                    json!({ "q": "n", "k": "map_input" }),
                    self.outputs(s, at, allowed),
                )
            }
            false => {
                let mut output = self.io(s, at);
                let mut input = output.clone();
                input["k"] = json!("map_input");
                if let Some(o) = output.as_object_mut() {
                    o.remove("params");
                }
                (input, output)
            }
        };
        let task = json!({
            "family": "map",
            "resource": "arn:aws:states:::states:map",
            "definition": child.to_string(),
            "express": express,
            "label": label,
            "jsonata": jsonata,
            "items": items,
            "spec": spec,
        });
        Node::Task {
            task,
            input,
            output,
            timeout: None,
            heartbeat: None,
            handlers: self.handlers(s, at, jsonata),
        }
    }

    fn only(&mut self, v: &Value, at: &str, allowed: &[&str]) {
        let Some(o) = v.as_object() else {
            if !v.is_null() {
                self.schema(at, "must be an object");
            }
            return;
        };
        for k in o.keys() {
            if !allowed.contains(&k.as_str()) {
                self.schema(
                    &format!("{at}/{k}"),
                    format!("MCLE: '{k}' is not supported"),
                );
            }
        }
    }

    /// Checks a payload template of either query language.
    fn map_template(&mut self, v: &Value, at: &str, jsonata: bool) {
        match jsonata {
            true => self.expressions(v, at, Default::default()),
            false => self.template(v, at),
        }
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

    fn resource(&mut self, s: &Map<String, Value>, resource: &str, at: &str) -> Value {
        if s.contains_key("Credentials") {
            self.schema(
                at,
                "MCLE: task Credentials (cross-account roles) are not supported",
            );
        }
        tasks::resolve_resource(resource).unwrap_or_else(|m| {
            self.schema(&format!("{at}/Resource"), m);
            Value::Null
        })
    }

    fn branches(&mut self, s: &Map<String, Value>, at: &str, depth: usize) -> Vec<usize> {
        match s.get("Branches").and_then(Value::as_array) {
            Some(b) if !b.is_empty() => b
                .iter()
                .enumerate()
                .map(|(i, b)| self.machine(b, &format!("{at}/Branches[{i}]"), depth + 1))
                .collect(),
            _ => {
                self.schema(at, "'Branches' must be a non-empty array");
                Vec::new()
            }
        }
    }

    fn processor(&mut self, s: &Map<String, Value>, at: &str, depth: usize) -> usize {
        match s.get("ItemProcessor").or_else(|| s.get("Iterator")) {
            Some(p) => self.machine(p, &format!("{at}/ItemProcessor"), depth + 1),
            None => {
                self.schema(at, "a Map state needs 'ItemProcessor'");
                0
            }
        }
    }

    /// A state whose fields are JSONata.
    fn jsonata_node(
        &mut self,
        ty: &str,
        s: &Map<String, Value>,
        at: &str,
        depth: usize,
    ) -> Option<Node> {
        let with_result = states::Allowed {
            result: matches!(ty, "Task" | "Parallel" | "Map"),
            error_output: false,
        };
        // A Choice's own `Output` belongs to its default.
        let output = self.outputs(s, at, with_result);
        Some(match ty {
            "Pass" => Node::Assign { output },
            "Succeed" => Node::Succeed { output },
            "Fail" => {
                let mut o = json!({ "q": "n", "k": "fail" });
                for (name, key) in [("Error", "e"), ("Cause", "c")] {
                    if let Some(v) = s.get(name) {
                        if !v.is_string() {
                            self.schema(at, format!("'{name}' must be a string"));
                        }
                        self.expressions(v, &format!("{at}/{name}"), Default::default());
                        o[key] = v.clone();
                    }
                }
                Node::Fail { error: o }
            }
            "Wait" => {
                let until = match (s.get("Seconds"), s.get("Timestamp")) {
                    (Some(n), None) => {
                        let ok = n.as_u64().is_some()
                            || n.as_str().is_some_and(|x| states::expression(x).is_some());
                        if !ok {
                            self.schema(at, "Seconds must be a non-negative integer");
                        }
                        self.field(s, "Seconds", "seconds", at)
                    }
                    (None, Some(t)) => {
                        let ok = t.as_str().is_some_and(|x| {
                            states::expression(x).is_some() || crate::expr::parse_time(x).is_some()
                        });
                        if !ok {
                            self.schema(at, "Timestamp must be an RFC3339 timestamp");
                        }
                        self.field(s, "Timestamp", "until", at)
                    }
                    _ => {
                        self.schema(
                            at,
                            "a Wait state needs exactly one of Seconds and Timestamp",
                        );
                        Value::Null
                    }
                };
                Node::Wait { until, output }
            }
            "Choice" => {
                let choices = s.get("Choices").and_then(Value::as_array);
                if choices.is_none_or(Vec::is_empty) {
                    self.schema(at, "'Choices' must be a non-empty array");
                }
                let mut branches = Vec::new();
                for (i, c) in choices.into_iter().flatten().enumerate() {
                    let here = format!("{at}/Choices[{i}]");
                    let empty = Map::new();
                    let rule = c.as_object().unwrap_or(&empty);
                    for k in rule.keys() {
                        if !["Condition", "Next", "Output", "Assign", "Comment"]
                            .contains(&k.as_str())
                        {
                            self.schema(&here, format!("Field '{k}' is not supported"));
                        }
                    }
                    let condition_ok = rule.get("Condition").is_some_and(|c| {
                        c.is_boolean()
                            || c.as_str().is_some_and(|x| states::expression(x).is_some())
                    });
                    if !condition_ok {
                        self.schema(
                            &here,
                            "'Condition' must be a boolean or a JSONata expression",
                        );
                    }
                    let next = c["Next"].as_str().map(str::to_string);
                    if next.is_none() {
                        self.schema(&here, "'Next' is required");
                    }
                    let condition = self.field(rule, "Condition", "condition", &here);
                    let output = self.outputs(rule, &here, Default::default());
                    branches.push((condition, next, output));
                }
                let default = s
                    .get("Default")
                    .and_then(Value::as_str)
                    .map(|d| (Some(d.to_string()), output));
                Node::Choice {
                    branches,
                    default,
                    no_match: Some("States.NoChoiceMatched".into()),
                }
            }
            "Task" => {
                let resource = s
                    .get("Resource")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let task = self.resource(s, resource, at);
                let input = self.field(s, "Arguments", "value", at);
                let mut limit = |name: &str| {
                    let v = s.get(name)?;
                    let ok = v.as_u64().is_some_and(|n| n > 0)
                        || v.as_str().is_some_and(|x| states::expression(x).is_some());
                    if !ok {
                        self.schema(at, format!("{name} must be a positive integer"));
                    }
                    let mut o = self.field(s, name, "seconds", at);
                    o["positive"] = json!(true);
                    Some(o)
                };
                let timeout = limit("TimeoutSeconds");
                let heartbeat = limit("HeartbeatSeconds");
                Node::Task {
                    task,
                    input,
                    output,
                    timeout,
                    heartbeat,
                    handlers: self.handlers(s, at, true),
                }
            }
            "Parallel" => Node::Parallel {
                branches: self.branches(s, at, depth),
                input: self.field(s, "Arguments", "value", at),
                output,
                handlers: self.handlers(s, at, true),
                shared: Vec::new(),
                concurrency: Value::Null,
            },
            "Map" if distributed(s) => self.distributed(s, at, depth, true),
            "Map" => {
                self.inline_only(s, at);
                let body = self.processor(s, at, depth);
                if let Some(v) = s.get("Items") {
                    let ok =
                        v.is_array() || v.as_str().is_some_and(|x| states::expression(x).is_some());
                    if !ok {
                        self.schema(at, "'Items' must be an array or a JSONata expression");
                    }
                }
                let concurrency = match s.get("MaxConcurrency") {
                    None => Value::Null,
                    Some(v) => {
                        let ok = v.is_u64()
                            || v.as_str().is_some_and(|x| states::expression(x).is_some());
                        if !ok {
                            self.schema(at, "MaxConcurrency must be a non-negative integer");
                        }
                        self.field(s, "MaxConcurrency", "number", at)
                    }
                };
                Node::Map {
                    // The items and selector read the state input.
                    input: json!({ "q": "n", "k": "value" }),
                    items: self.field(s, "Items", "items", at),
                    selector: self.field(s, "ItemSelector", "selector", at),
                    body,
                    concurrency,
                    output,
                    handlers: self.handlers(s, at, true),
                    shared: Vec::new(),
                }
            }
            _ => return None,
        })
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
                        self.assign_names(a, &format!("{here}/Assign"), false);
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

    fn handlers(&mut self, s: &Map<String, Value>, at: &str, jsonata: bool) -> Handlers {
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
                    let forbidden = match jsonata {
                        true => "ResultPath",
                        false => "Output",
                    };
                    if item.get(forbidden).is_some() {
                        self.schema(&here, format!("Field '{forbidden}' is not supported"));
                    }
                    if jsonata {
                        let allowed = states::Allowed {
                            error_output: true,
                            ..Default::default()
                        };
                        let empty = Map::new();
                        let item_fields = item.as_object().unwrap_or(&empty);
                        h.catch.push(Catch {
                            matches: item["ErrorEquals"].clone(),
                            output: self.outputs(item_fields, &here, allowed),
                            next,
                        });
                        continue;
                    }
                    let mut output = Map::new();
                    if let Some(rp) = item.get("ResultPath") {
                        if !rp.is_null() {
                            self.reference(rp, &here);
                        }
                        output.insert("rp".into(), rp.clone());
                    }
                    if let Some(a) = item.get("Assign") {
                        self.assign_names(a, &format!("{here}/Assign"), false);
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
