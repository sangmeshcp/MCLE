//! Compiles a workflow source into the engine's step graph. Anything not supported is refused
//! here, when the workflow is deployed.

use super::{expr, yaml};
use mcle_engine_workflow::{Block, Catch, Handlers, Node, Program, Retry, Step};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_SOURCE: usize = 128 * 1024;
const END: &str = "__end";

/// `googleapis.…` connectors: name, HTTP method, API host label and path. `{+x}` keeps slashes.
pub const CONNECTORS: &[(&str, &str, &str, &str)] = &[
    (
        "pubsub.v1.projects.topics.publish",
        "POST",
        "pubsub",
        "/v1/{+topic}:publish",
    ),
    (
        "storage.v1.buckets.get",
        "GET",
        "storage",
        "/storage/v1/b/{bucket}",
    ),
    (
        "storage.v1.objects.get",
        "GET",
        "storage",
        "/storage/v1/b/{bucket}/o/{object}",
    ),
    (
        "storage.v1.objects.list",
        "GET",
        "storage",
        "/storage/v1/b/{bucket}/o",
    ),
    (
        "storage.v1.objects.delete",
        "DELETE",
        "storage",
        "/storage/v1/b/{bucket}/o/{object}",
    ),
    (
        "secretmanager.v1.projects.secrets.versions.access",
        "GET",
        "secretmanager",
        "/v1/{+name}:access",
    ),
    (
        "firestore.v1.projects.databases.documents.get",
        "GET",
        "firestore",
        "/v1/{+name}",
    ),
    (
        "firestore.v1.projects.databases.documents.createDocument",
        "POST",
        "firestore",
        "/v1/{+parent}/{collectionId}",
    ),
    (
        "firestore.v1.projects.databases.documents.patch",
        "PATCH",
        "firestore",
        "/v1/{+name}",
    ),
    (
        "firestore.v1.projects.databases.documents.delete",
        "DELETE",
        "firestore",
        "/v1/{+name}",
    ),
    (
        "workflowexecutions.v1.projects.locations.workflows.executions.create",
        "POST",
        "workflowexecutions",
        "/v1/{+parent}/executions",
    ),
    (
        "workflowexecutions.v1.projects.locations.workflows.executions.get",
        "GET",
        "workflowexecutions",
        "/v1/{+name}",
    ),
];

pub const HTTP_CALLS: &[&str] = &[
    "http.get",
    "http.post",
    "http.put",
    "http.patch",
    "http.delete",
    "http.request",
];

/// Calls that are not expressions.
const EFFECTS: &[&str] = &["sys.sleep", "sys.sleep_until", "sys.log"];

type R<T> = Result<T, String>;

struct Compiler {
    program: Program,
    /// Subworkflow name to its block and parameters.
    workflows: BTreeMap<String, (usize, Vec<Value>)>,
    source: Map<String, Value>,
}

/// A block being built.
#[derive(Default)]
struct Builder {
    steps: Vec<(String, Step, bool)>,
    names: BTreeSet<String>,
}

impl Builder {
    fn fresh(&mut self, base: &str) -> R<String> {
        if !self.names.insert(base.to_string()) {
            return Err(format!("duplicate step name {base:?}"));
        }
        Ok(base.to_string())
    }

    /// `fixed` steps keep their own `next`; others fall through to the following step.
    fn push(&mut self, name: String, ty: &str, node: Node, next: Option<String>, fixed: bool) {
        let step = Step {
            ty: ty.into(),
            node,
            next,
        };
        self.steps.push((name, step, fixed));
    }

    /// Links fall-through steps; the last falls to `end`.
    fn finish(mut self, end: Option<&str>) -> Block {
        let order: Vec<String> = self.steps.iter().map(|(n, ..)| n.clone()).collect();
        let start = order.first().cloned().unwrap_or_default();
        let steps = self
            .steps
            .drain(..)
            .enumerate()
            .map(|(i, (name, mut step, fixed))| {
                if !fixed && step.next.is_none() {
                    step.next = order
                        .get(i + 1)
                        .cloned()
                        .or_else(|| end.map(str::to_string));
                }
                (name, step)
            })
            .collect();
        Block { start, steps }
    }
}

fn steps_of(v: &Value) -> R<Vec<(&String, &Map<String, Value>)>> {
    let list = v.as_array().ok_or("steps must be a list")?;
    list.iter()
        .map(|s| {
            let o = s.as_object().filter(|o| o.len() == 1);
            let (name, body) = o
                .and_then(|o| o.iter().next())
                .ok_or("each step must be a map with one name")?;
            let body = body
                .as_object()
                .ok_or_else(|| format!("step {name:?} must be a map"))?;
            Ok((name, body))
        })
        .collect()
}

fn op(name: &str) -> Value {
    json!({ "op": name })
}

fn value(v: &Value) -> R<Value> {
    expr::check(v)?;
    Ok(json!({ "op": "value", "v": v }))
}

fn literal_url(url: &str) -> R<()> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or_default();
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]")
        || [".googleapis.com", ".a.run.app", ".cloudfunctions.net"]
            .iter()
            .any(|s| host.ends_with(s));
    if local {
        Ok(())
    } else {
        Err(format!(
            "MCLE: {url} is not reachable; only Google APIs, functions and loopback are"
        ))
    }
}

fn allowed_keys(name: &str, body: &Map<String, Value>, keys: &[&str]) -> R<()> {
    match body.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(format!("step {name:?}: unexpected field {k:?}")),
        None => Ok(()),
    }
}

impl Compiler {
    fn block(&mut self, b: Builder, end: Option<&str>) -> usize {
        self.program.blocks.push(b.finish(end));
        self.program.blocks.len() - 1
    }

    /// Compiles a nested list into its own block.
    fn nested(&mut self, steps: &Value, depth: u32) -> R<usize> {
        let mut b = Builder::default();
        self.steps(&mut b, steps, depth)?;
        Ok(self.block(b, None))
    }

    fn steps(&mut self, b: &mut Builder, steps: &Value, depth: u32) -> R<()> {
        if steps.as_array().is_some_and(Vec::is_empty) {
            return Err("steps must not be empty".into());
        }
        if depth > 16 {
            return Err("steps are nested too deeply".into());
        }
        for (name, body) in steps_of(steps)? {
            let name = b.fresh(name)?;
            self.step(b, &name, body, depth)?;
        }
        Ok(())
    }

    /// A `next` target as the engine's step name.
    fn target(next: &Value) -> R<String> {
        match next.as_str() {
            Some("end") => Ok(END.into()),
            Some("break") => Ok("__break".into()),
            Some("continue") => Ok("__continue".into()),
            Some(s) => Ok(s.into()),
            None => Err("next must be a step name".into()),
        }
    }

    fn step(
        &mut self,
        b: &mut Builder,
        name: &str,
        body: &Map<String, Value>,
        depth: u32,
    ) -> R<()> {
        let next = body.get("next").map(Self::target).transpose()?;
        let kinds = [
            "assign", "call", "switch", "for", "parallel", "try", "raise", "return", "steps",
        ];
        let found: Vec<&str> = kinds
            .iter()
            .filter(|k| body.contains_key(**k))
            .copied()
            .collect();
        let fixed = next.is_some();
        match found.as_slice() {
            [] if next.is_some() => {
                allowed_keys(name, body, &["next"])?;
                b.push(
                    name.into(),
                    "next",
                    Node::Assign { output: op("noop") },
                    next,
                    true,
                );
            }
            ["assign"] => {
                allowed_keys(name, body, &["assign", "next"])?;
                let output = assignments(&body["assign"])?;
                b.push(name.into(), "assign", Node::Assign { output }, next, fixed);
            }
            ["return"] => {
                allowed_keys(name, body, &["return"])?;
                let value = value(&body["return"])?;
                b.push(name.into(), "return", Node::Return { value }, None, true);
            }
            ["assign", "return"] => {
                allowed_keys(name, body, &["assign", "return"])?;
                let output = assignments(&body["assign"])?;
                b.push(name.into(), "assign", Node::Assign { output }, None, false);
                let value = value(&body["return"])?;
                let second = b.fresh(&format!("{name}#return"))?;
                b.push(second, "return", Node::Return { value }, None, true);
            }
            ["raise"] => {
                allowed_keys(name, body, &["raise"])?;
                expr::check(&body["raise"])?;
                let error = json!({ "op": "raise", "v": body["raise"] });
                b.push(name.into(), "raise", Node::Fail { error }, None, true);
            }
            ["steps"] => {
                allowed_keys(name, body, &["steps", "next"])?;
                b.push(
                    name.into(),
                    "steps",
                    Node::Assign { output: op("noop") },
                    None,
                    false,
                );
                self.steps(b, &body["steps"], depth + 1)?;
                if let Some(next) = next {
                    let jump = b.fresh(&format!("{name}#next"))?;
                    let node = Node::Assign { output: op("noop") };
                    b.push(jump, "next", node, Some(next), true);
                }
            }
            ["call"] => self.call(b, name, body, next)?,
            ["switch"] => self.switch(b, name, body, next, depth)?,
            ["for"] => {
                allowed_keys(name, body, &["for", "next"])?;
                self.for_loop(b, name, &body["for"], next, depth)?;
            }
            ["parallel"] => {
                allowed_keys(name, body, &["parallel", "next"])?;
                self.parallel(b, name, &body["parallel"], next, depth)?;
            }
            ["try"] => self.try_step(b, name, body, next, depth)?,
            _ => return Err(format!("step {name:?} must do exactly one thing")),
        }
        Ok(())
    }

    fn call(
        &mut self,
        b: &mut Builder,
        name: &str,
        body: &Map<String, Value>,
        next: Option<String>,
    ) -> R<()> {
        allowed_keys(name, body, &["call", "args", "result", "next"])?;
        let target = body["call"]
            .as_str()
            .ok_or_else(|| format!("step {name:?}: call must name a function"))?;
        let empty = json!({});
        let args = body.get("args").unwrap_or(&empty);
        expr::check(args)?;
        let result = match body.get("result") {
            Some(r) => Some(variable(r)?),
            None => None,
        };
        let output = match &result {
            Some(var) => json!({ "op": "store", "var": var }),
            None => op("noop"),
        };
        let fixed = next.is_some();
        let task = |task: Value, args: &Value| Node::Task {
            task,
            input: json!({ "op": "value", "v": args }),
            output: output.clone(),
            timeout: None,
            heartbeat: None,
            handlers: Handlers::default(),
        };
        let node = if let Some((block, params)) = self.workflows.get(target).cloned() {
            let given = args.as_object().ok_or("args must be a map")?;
            for k in given.keys() {
                if !params.iter().any(|p| param(p).0 == k) {
                    return Err(format!("{target} has no parameter {k:?}"));
                }
            }
            if let Some(p) = params
                .iter()
                .map(param)
                .find(|(n, default)| default.is_none() && !given.contains_key(*n))
            {
                return Err(format!("{target} needs the argument {:?}", p.0));
            }
            Node::Call {
                block,
                args: json!({ "op": "args", "args": given, "params": params }),
                output,
                handlers: Handlers::default(),
            }
        } else if HTTP_CALLS.contains(&target) {
            if let Some(url) = args["url"].as_str().filter(|u| expr::inner(u).is_none()) {
                literal_url(url)?;
            }
            if args.get("url").is_none() {
                return Err(format!("step {name:?}: {target} needs a url"));
            }
            let method = target.rsplit('.').next().unwrap_or_default();
            task(json!({ "family": "http", "method": method }), args)
        } else if let Some(connector) = target.strip_prefix("googleapis.") {
            if !CONNECTORS.iter().any(|c| c.0 == connector) {
                return Err(format!("MCLE: the connector {target} is not supported"));
            }
            task(json!({ "family": "connector", "name": connector }), args)
        } else if EFFECTS.contains(&target) {
            match target {
                "sys.sleep" => {
                    let seconds = args.get("seconds").ok_or("sys.sleep needs seconds")?;
                    Node::Wait {
                        until: json!({ "op": "sleep", "seconds": seconds }),
                        output: op("noop"),
                    }
                }
                "sys.sleep_until" => {
                    let time = args.get("time").ok_or("sys.sleep_until needs time")?;
                    Node::Wait {
                        until: json!({ "op": "sleep_until", "time": time }),
                        output: op("noop"),
                    }
                }
                _ => Node::Assign {
                    output: json!({ "op": "log", "args": args }),
                },
            }
        } else if expr::FUNCTIONS.contains(&target) {
            let positional = positional(target, args)?;
            Node::Assign {
                output: json!({ "op": "function", "name": target, "args": positional, "var": result }),
            }
        } else {
            return Err(format!("MCLE: the function {target} is not supported"));
        };
        b.push(name.into(), "call", node, next, fixed);
        Ok(())
    }

    fn switch(
        &mut self,
        b: &mut Builder,
        name: &str,
        body: &Map<String, Value>,
        next: Option<String>,
        depth: u32,
    ) -> R<()> {
        allowed_keys(name, body, &["switch", "next"])?;
        let conditions = body["switch"]
            .as_array()
            .ok_or_else(|| format!("step {name:?}: switch must be a list"))?;
        let after = match next {
            Some(n) => n,
            None => format!("{name}#after"),
        };
        let mut branches = Vec::new();
        let mut bodies = Vec::new();
        for (i, c) in conditions.iter().enumerate() {
            let c = c.as_object().ok_or("each condition must be a map")?;
            let condition = c.get("condition").ok_or("a condition is missing")?;
            expr::check(condition)?;
            let mut rest = c.clone();
            rest.remove("condition");
            let condition = json!({ "op": "condition", "v": condition });
            let target = if rest.len() == 1 && rest.contains_key("next") {
                Some(Self::target(&rest["next"])?)
            } else if rest.is_empty() {
                Some(after.clone())
            } else {
                let branch = format!("{name}#{i}");
                bodies.push((branch.clone(), rest));
                Some(branch)
            };
            branches.push((condition, target, op("noop")));
        }
        let node = Node::Choice {
            branches,
            default: Some((Some(after.clone()), op("noop"))),
            no_match: None,
        };
        b.push(name.into(), "switch", node, None, true);
        for (branch, rest) in bodies {
            let branch = b.fresh(&branch)?;
            let before = b.steps.len();
            self.step(b, &branch, &rest, depth + 1)?;
            // The branch's last step goes on after the switch.
            if b.steps.len() > before {
                if let Some((_, step, fixed)) = b.steps.last_mut() {
                    if !*fixed && step.next.is_none() {
                        step.next = Some(after.clone());
                        *fixed = true;
                    }
                }
            }
        }
        if after == format!("{name}#after") {
            let after = b.fresh(&after)?;
            let node = Node::Assign { output: op("noop") };
            b.push(after, "switch", node, None, false);
        }
        Ok(())
    }

    fn for_loop(
        &mut self,
        b: &mut Builder,
        name: &str,
        spec: &Value,
        next: Option<String>,
        depth: u32,
    ) -> R<()> {
        let spec = spec.as_object().ok_or("for must be a map")?;
        allowed_keys(name, spec, &["value", "index", "in", "range", "steps"])?;
        let var = variable(spec.get("value").ok_or("for needs value")?)?;
        let index = spec.get("index").map(variable).transpose()?;
        let source = match (spec.get("in"), spec.get("range")) {
            (Some(v), None) => json!({ "in": v }),
            (None, Some(v)) => json!({ "range": v }),
            _ => return Err("for needs exactly one of in and range".into()),
        };
        expr::check(&source)?;
        let body = self.nested(spec.get("steps").ok_or("for needs steps")?, depth + 1)?;
        let state = format!("__for {name}");
        let (check, run, step) = (
            format!("{name}#check"),
            format!("{name}#body"),
            format!("{name}#continue"),
        );
        let done = next.unwrap_or_else(|| format!("{name}#break"));
        let output = json!({ "op": "for_init", "source": source, "state": state });
        b.push(
            name.into(),
            "for",
            Node::Assign { output },
            Some(check.clone()),
            true,
        );
        let more = json!({ "op": "for_more", "state": state });
        let take = json!({ "op": "for_take", "state": state, "value": var, "index": index });
        let node = Node::Choice {
            branches: vec![(more, Some(run.clone()), take)],
            default: Some((Some(done.clone()), op("noop"))),
            no_match: None,
        };
        let check = b.fresh(&check)?;
        b.push(check.clone(), "for", node, None, true);
        // `break` and `continue` jump out of the body to these.
        self.rename(body, "__break", &done);
        self.rename(body, "__continue", &step);
        let run = b.fresh(&run)?;
        let node = Node::Try {
            block: body,
            handlers: Handlers::default(),
        };
        b.push(run, "for", node, Some(step.clone()), true);
        let step = b.fresh(&step)?;
        let node = Node::Assign { output: op("noop") };
        b.push(step, "for", node, Some(check), true);
        if done == format!("{name}#break") {
            let done = b.fresh(&done)?;
            let node = Node::Assign { output: op("noop") };
            b.push(done, "for", node, None, false);
        }
        Ok(())
    }

    /// Points jumps at `from` within a block, and the blocks it runs inline, to `to`.
    fn rename(&mut self, block: usize, from: &str, to: &str) {
        let mut inner = Vec::new();
        for step in self.program.blocks[block].steps.values_mut() {
            let fix = |n: &mut Option<String>| {
                if n.as_deref() == Some(from) {
                    *n = Some(to.to_string());
                }
            };
            fix(&mut step.next);
            match &mut step.node {
                Node::Choice {
                    branches, default, ..
                } => {
                    branches.iter_mut().for_each(|b| fix(&mut b.1));
                    if let Some(d) = default {
                        fix(&mut d.0);
                    }
                }
                Node::Try { block, handlers } => {
                    inner.push(*block);
                    handlers.catch.iter_mut().for_each(|c| fix(&mut c.next));
                }
                _ => {}
            }
        }
        for b in inner {
            self.rename(b, from, to);
        }
    }

    fn parallel(
        &mut self,
        b: &mut Builder,
        name: &str,
        spec: &Value,
        next: Option<String>,
        depth: u32,
    ) -> R<()> {
        let spec = spec.as_object().ok_or("parallel must be a map")?;
        allowed_keys(
            name,
            spec,
            &[
                "branches",
                "for",
                "shared",
                "concurrency_limit",
                "exception_policy",
            ],
        )?;
        if spec
            .get("exception_policy")
            .is_some_and(|p| p != "unhandled")
        {
            return Err("MCLE: only the unhandled exception policy is supported".into());
        }
        let shared = match spec.get("shared") {
            None => Vec::new(),
            Some(v) => v
                .as_array()
                .ok_or("shared must be a list")?
                .iter()
                .map(variable)
                .collect::<R<Vec<_>>>()?,
        };
        let concurrency = match spec.get("concurrency_limit") {
            Some(v) => value(v)?,
            None => Value::Null,
        };
        let fixed = next.is_some();
        let node = match (spec.get("branches"), spec.get("for")) {
            (Some(branches), None) => {
                let mut blocks = Vec::new();
                for (_, body) in steps_of(branches)? {
                    let steps = body.get("steps").ok_or("each branch needs steps")?;
                    blocks.push(self.nested(steps, depth + 1)?);
                }
                if blocks.is_empty() {
                    return Err("parallel needs at least one branch".into());
                }
                Node::Parallel {
                    input: op("noop"),
                    branches: blocks,
                    output: op("noop"),
                    handlers: Handlers::default(),
                    shared,
                    concurrency,
                }
            }
            (None, Some(f)) => {
                let f = f.as_object().ok_or("for must be a map")?;
                allowed_keys(name, f, &["value", "index", "in", "range", "steps"])?;
                let var = variable(f.get("value").ok_or("for needs value")?)?;
                let index = f.get("index").map(variable).transpose()?;
                let source = match (f.get("in"), f.get("range")) {
                    (Some(v), None) => json!({ "in": v }),
                    (None, Some(v)) => json!({ "range": v }),
                    _ => return Err("for needs exactly one of in and range".into()),
                };
                expr::check(&source)?;
                let mut body = Builder::default();
                let first = body.fresh("__item")?;
                let output = json!({ "op": "item", "value": var, "index": index });
                body.push(first, "for", Node::Assign { output }, None, false);
                self.steps(
                    &mut body,
                    f.get("steps").ok_or("for needs steps")?,
                    depth + 1,
                )?;
                let body = self.block(body, None);
                Node::Map {
                    input: op("noop"),
                    items: json!({ "op": "items", "source": source }),
                    selector: op("select"),
                    body,
                    concurrency,
                    output: op("noop"),
                    handlers: Handlers::default(),
                    shared,
                }
            }
            _ => return Err("parallel needs exactly one of branches and for".into()),
        };
        b.push(name.into(), "parallel", node, next, fixed);
        Ok(())
    }

    fn try_step(
        &mut self,
        b: &mut Builder,
        name: &str,
        body: &Map<String, Value>,
        next: Option<String>,
        depth: u32,
    ) -> R<()> {
        allowed_keys(name, body, &["try", "retry", "except", "next"])?;
        let tried = body["try"].as_object().ok_or("try must be a map")?;
        let mut inner = Builder::default();
        if tried.contains_key("steps") {
            allowed_keys(name, tried, &["steps"])?;
            self.steps(&mut inner, &tried["steps"], depth + 1)?;
        } else {
            let first = inner.fresh(&format!("{name}#try"))?;
            self.step(&mut inner, &first, tried, depth + 1)?;
        }
        let block = self.block(inner, None);
        let mut handlers = Handlers::default();
        if let Some(retry) = body.get("retry") {
            handlers.retry.push(self.retry(retry)?);
        }
        let after = next.clone().unwrap_or_else(|| format!("{name}#after"));
        let mut except = None;
        if let Some(e) = body.get("except") {
            let e = e.as_object().ok_or("except must be a map")?;
            allowed_keys(name, e, &["as", "steps"])?;
            let var = variable(e.get("as").ok_or("except needs as")?)?;
            let steps = e.get("steps").ok_or("except needs steps")?;
            let handler = format!("{name}#except");
            handlers.catch.push(Catch {
                matches: json!({ "all": true }),
                output: json!({ "op": "catch", "as": var }),
                next: Some(handler.clone()),
            });
            except = Some((handler, self.nested(steps, depth + 1)?));
        }
        let node = Node::Try { block, handlers };
        b.push(name.into(), "try", node, Some(after.clone()), true);
        if let Some((handler, block)) = except {
            let handler = b.fresh(&handler)?;
            let node = Node::Try {
                block,
                handlers: Handlers::default(),
            };
            b.push(handler, "except", node, Some(after.clone()), true);
        }
        if next.is_none() {
            let after = b.fresh(&after)?;
            let node = Node::Assign { output: op("noop") };
            b.push(after, "try", node, None, false);
        }
        Ok(())
    }

    fn retry(&mut self, spec: &Value) -> R<Retry> {
        let default = |kind: &str| Retry {
            matches: json!({ "http": kind }),
            max_attempts: 5,
            interval_ms: 1000,
            backoff: 1.25,
            max_delay_ms: Some(60_000),
            jitter: false,
        };
        if let Some(named) = spec.as_str() {
            return match expr::inner(named) {
                Some("http.default_retry") => Ok(default("default")),
                Some("http.default_retry_non_idempotent") => Ok(default("non_idempotent")),
                _ => Err(format!("MCLE: the retry policy {named} is not supported")),
            };
        }
        let spec = spec.as_object().ok_or("retry must be a map")?;
        allowed_keys("retry", spec, &["predicate", "max_retries", "backoff"])?;
        let matches = match spec
            .get("predicate")
            .and_then(Value::as_str)
            .and_then(expr::inner)
        {
            None => json!({ "all": true }),
            Some("http.default_retry_predicate") => json!({ "http": "default" }),
            Some("http.default_retry_predicate_non_idempotent") => {
                json!({ "http": "non_idempotent" })
            }
            Some(sub) => {
                let workflow = self
                    .source
                    .get(sub)
                    .ok_or_else(|| format!("MCLE: the predicate {sub} is not supported"))?;
                predicate(sub, workflow)?
            }
        };
        let number = |v: Option<&Value>, default: f64| -> R<f64> {
            match v {
                None => Ok(default),
                Some(v) => v
                    .as_f64()
                    .filter(|n| *n >= 0.0)
                    .ok_or_else(|| "MCLE: retry settings must be literal numbers".into()),
            }
        };
        let backoff = spec.get("backoff");
        let part = |k: &str| backoff.and_then(|b| b.get(k));
        Ok(Retry {
            matches,
            max_attempts: number(spec.get("max_retries"), 0.0)?.min(10_000.0) as u32,
            interval_ms: (number(part("initial_delay"), 1.0)? * 1000.0) as u64,
            backoff: number(part("multiplier"), 1.0)?,
            max_delay_ms: part("max_delay")
                .map(|v| number(Some(v), 0.0).map(|n| (n * 1000.0) as u64))
                .transpose()?,
            jitter: false,
        })
    }
}

/// A custom retry predicate runs inline, so it may only decide: `switch`, `assign`, `return`.
fn predicate(name: &str, workflow: &Value) -> R<Value> {
    let params = workflow["params"].as_array();
    let param = params
        .filter(|p| p.len() == 1)
        .and_then(|p| p[0].as_str())
        .ok_or_else(|| format!("the predicate {name} must take one parameter"))?;
    let steps = steps_of(&workflow["steps"])?;
    for (step, body) in &steps {
        if body
            .keys()
            .any(|k| !["switch", "return", "assign", "next"].contains(&k.as_str()))
        {
            return Err(format!(
                "MCLE: predicate step {step:?} may only use switch, assign and return"
            ));
        }
    }
    Ok(json!({ "custom": workflow["steps"], "param": param }))
}

fn param(p: &Value) -> (&str, Option<&Value>) {
    match p {
        Value::Object(o) => o
            .iter()
            .next()
            .map_or(("", None), |(k, v)| (k.as_str(), Some(v))),
        v => (v.as_str().unwrap_or_default(), None),
    }
}

fn variable(v: &Value) -> R<String> {
    v.as_str()
        .filter(|s| {
            s.chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
                && s.chars().all(|c| c.is_alphanumeric() || c == '_')
        })
        .map(str::to_string)
        .ok_or_else(|| format!("{v} is not a variable name"))
}

/// `assign` as `[[target, value]]`; a target may be `a`, `a.b` or `a[i]`.
fn assignments(v: &Value) -> R<Value> {
    let list = v.as_array().ok_or("assign must be a list")?;
    if list.len() > 50 {
        return Err("a step may assign at most 50 variables".into());
    }
    let mut out = Vec::new();
    for item in list {
        let (k, v) = item
            .as_object()
            .filter(|o| o.len() == 1)
            .and_then(|o| o.iter().next())
            .ok_or("each assignment must be a map with one variable")?;
        match expr::parse(k)? {
            expr::Ex::Var(_) | expr::Ex::Member(..) | expr::Ex::Index(..) => {}
            _ => return Err(format!("{k:?} cannot be assigned")),
        }
        expr::check(v)?;
        out.push(json!([k, v]));
    }
    Ok(json!({ "op": "assign", "items": out }))
}

/// A standard-library call with named arguments, in the function's parameter order.
fn positional(name: &str, args: &Value) -> R<Vec<Value>> {
    let names: &[&str] = match name {
        "text.split" => &["source", "separator"],
        "text.substring" => &["source", "start", "end"],
        "text.replace_all" => &["source", "substr", "new_substr"],
        "text.to_upper"
        | "text.to_lower"
        | "text.url_encode"
        | "text.url_decode"
        | "text.url_encode_plus"
        | "text.encode"
        | "text.decode" => &["source"],
        "json.decode"
        | "json.encode"
        | "json.encode_to_string"
        | "base64.encode"
        | "base64.decode" => &["data"],
        "time.format" => &["seconds"],
        "time.parse" => &["value"],
        "sys.get_env" => &["name", "default"],
        "uuid.generate" | "sys.now" => &[],
        _ => return Err(format!("MCLE: call {name} from an expression instead")),
    };
    let given = args.as_object().ok_or("args must be a map")?;
    if let Some(k) = given
        .keys()
        .find(|k| !names.contains(&k.as_str()) && !(name == "text.decode" || name == "text.encode"))
    {
        return Err(format!("MCLE: {name} does not take {k:?} here"));
    }
    Ok(names
        .iter()
        .filter_map(|n| given.get(*n).cloned())
        .collect())
}

pub fn compile(source: &str) -> R<Program> {
    if source.len() > MAX_SOURCE {
        return Err("the source is larger than 128 KB".into());
    }
    let doc = yaml::parse(source)?;
    let source = match doc {
        Value::Array(steps) => Map::from_iter([("main".to_string(), json!({ "steps": steps }))]),
        Value::Object(o) => o,
        _ => return Err("the source must be a list of steps or a map of workflows".into()),
    };
    if !source.contains_key("main") {
        return Err("the main workflow is missing".into());
    }
    let mut c = Compiler {
        program: Program::default(),
        workflows: BTreeMap::new(),
        source: source.clone(),
    };
    // Every workflow gets its block number first, so calls may be recursive; `main` is 0.
    let mut names: Vec<&String> = source.keys().collect();
    names.sort_by_key(|n| n.as_str() != "main");
    for (i, name) in names.iter().enumerate() {
        let w = source[name.as_str()]
            .as_object()
            .ok_or_else(|| format!("workflow {name:?} must be a map"))?;
        allowed_keys(name, w, &["params", "steps"])?;
        let params = match w.get("params") {
            None => Vec::new(),
            Some(p) => p.as_array().ok_or("params must be a list")?.clone(),
        };
        if name.as_str() == "main" && params.len() > 1 {
            return Err("main takes at most one parameter".into());
        }
        c.program.blocks.push(Block::default());
        c.workflows.insert((*name).clone(), (i, params));
    }
    let main_params = c.workflows["main"].1.clone();
    // Retry predicates are read from the source and are not callable blocks of their own.
    for (i, name) in names.iter().enumerate() {
        let mut b = Builder::default();
        if i == 0 {
            if let Some(p) = main_params.first() {
                let (var, default) = param(p);
                let first = b.fresh("__params")?;
                let output = json!({ "op": "params", "var": var, "default": default });
                b.push(first, "params", Node::Assign { output }, None, false);
            }
        }
        c.steps(&mut b, &source[name.as_str()]["steps"], 0)?;
        let end = b.fresh(END)?;
        let value = json!({ "op": "value", "v": null });
        b.push(end, "return", Node::Return { value }, None, true);
        c.program.blocks[i] = b.finish(None);
    }
    check_targets(&c.program)?;
    Ok(c.program)
}

/// Every `next` must name a step of its block or of a block enclosing it.
fn check_targets(p: &Program) -> R<()> {
    let mut work: Vec<(usize, BTreeSet<&str>)> = Vec::new();
    let mut seen = BTreeSet::new();
    let called: Vec<usize> = p
        .blocks
        .iter()
        .flat_map(|b| b.steps.values())
        .filter_map(|s| match s.node {
            Node::Call { block, .. } => Some(block),
            _ => None,
        })
        .chain([0])
        .collect();
    work.extend(called.into_iter().map(|b| (b, BTreeSet::new())));
    while let Some((i, outer)) = work.pop() {
        if !seen.insert((i, outer.clone())) {
            continue;
        }
        let block = &p.blocks[i];
        let mut visible = outer.clone();
        visible.extend(block.steps.keys().map(String::as_str));
        for (name, step) in &block.steps {
            let mut targets: Vec<&str> = step.next.as_deref().into_iter().collect();
            match &step.node {
                Node::Choice {
                    branches, default, ..
                } => {
                    targets.extend(branches.iter().filter_map(|b| b.1.as_deref()));
                    targets.extend(default.iter().filter_map(|d| d.0.as_deref()));
                }
                Node::Try { block, handlers } => {
                    targets.extend(handlers.catch.iter().filter_map(|c| c.next.as_deref()));
                    work.push((*block, visible.clone()));
                }
                Node::Parallel { branches, .. } => {
                    work.extend(branches.iter().map(|b| (*b, BTreeSet::new())));
                }
                Node::Map { body, .. } => work.push((*body, BTreeSet::new())),
                _ => {}
            }
            if let Some(t) = targets.iter().find(|t| !visible.contains(*t)) {
                let t = match *t {
                    END => "end",
                    "__break" => "break",
                    "__continue" => "continue",
                    t => t,
                };
                return Err(format!("step {name:?}: there is no step {t:?} to go to"));
            }
        }
    }
    Ok(())
}
