//! `TestState`: one state, run once, with the parser and expressions executions use.

use crate::expr::Asl;
use crate::map::MapRuns;
use crate::{asl, error, required, scope, tasks, StepFunctions};
use mcle_engine_workflow::{
    Dialect, Env, ExecInfo, Handlers, Node, TaskCtx, TaskPoll, TaskRunner, Vars, WorkflowError,
};
use mcle_sdk::{CloudError, OpInput, RequestContext, DEPTH_HEADER};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

struct Test {
    exec: ExecInfo,
    name: String,
    input: Value,
    vars: Vars,
    now_ms: i64,
    seed: [u8; 32],
}

impl Test {
    fn env<'a>(&'a self, result: Option<&'a Value>, error: Option<&'a WorkflowError>) -> Env<'a> {
        Env {
            data: &self.input,
            result,
            error,
            vars: &self.vars,
            exec: &self.exec,
            step: &self.name,
            entered_ms: self.now_ms,
            retry_count: 0,
            token: None,
            item: None,
            now_ms: self.now_ms,
            seed: self.seed,
        }
    }

    fn eval(&self, expr: &Value) -> Result<Value, WorkflowError> {
        Asl.eval(expr, &self.env(None, None))
    }

    /// The output and the variables after it.
    fn apply(
        &self,
        expr: &Value,
        result: Option<&Value>,
        error: Option<&WorkflowError>,
    ) -> Result<(Value, Vars), WorkflowError> {
        let mut vars = self.vars.clone();
        let out = Asl.apply(expr, &self.env(result, error), &mut vars)?;
        Ok((out, vars))
    }
}

/// The response, and what `inspectionData` collects on the way.
#[derive(Default)]
struct Report {
    out: Map<String, Value>,
    inspection: Map<String, Value>,
}

impl Report {
    fn note(&mut self, key: &str, v: &Value) {
        self.inspection.insert(key.into(), json!(v.to_string()));
    }

    fn end(&mut self, status: &str, output: Option<&Value>, next: Option<&str>) {
        self.out.insert("status".into(), json!(status));
        if let Some(o) = output {
            self.out.insert("output".into(), json!(o.to_string()));
        }
        if let Some(n) = next {
            self.out.insert("nextState".into(), json!(n));
        }
    }

    fn succeeded(&mut self, test: &Test, done: (Value, Vars), next: Option<&str>) {
        let (output, vars) = done;
        if vars != test.vars {
            self.note("variables", &Value::Object(vars));
        }
        self.end("SUCCEEDED", Some(&output), next);
    }

    /// An error: retried, caught or final, as the state's handlers say.
    fn failed(&mut self, test: &Test, e: WorkflowError, handlers: Option<&Handlers>) {
        self.out.insert("error".into(), json!(e.error));
        self.out.insert("cause".into(), json!(e.cause));
        if let Some(h) = handlers {
            if h.retry
                .iter()
                .any(|r| r.max_attempts > 0 && Asl.matches(&r.matches, &e))
            {
                return self.end("RETRIABLE", None, None);
            }
            if let Some(c) = h.catch.iter().find(|c| Asl.matches(&c.matches, &e)) {
                match test.apply(&c.output, None, Some(&e)) {
                    Ok((output, _)) => {
                        return self.end("CAUGHT_ERROR", Some(&output), c.next.as_deref());
                    }
                    Err(e) => {
                        self.out.insert("error".into(), json!(e.error));
                        self.out.insert("cause".into(), json!(e.cause));
                    }
                }
            }
        }
        self.end("FAILED", None, None);
    }
}

fn validation(message: impl Into<String>) -> CloudError {
    error("ValidationException", message)
}

/// A JSON member that arrives as a string.
fn json_member(body: &Value, key: &str) -> Result<Option<Value>, CloudError> {
    body[key]
        .as_str()
        .map(|s| {
            serde_json::from_str(s)
                .map_err(|e| validation(format!("'{key}' is not valid JSON: {e}")))
        })
        .transpose()
}

impl StepFunctions {
    pub(crate) async fn test_state(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let body = &input.body;
        let definition = required(body, "definition")?;
        for unsupported in ["context", "stateConfiguration"] {
            if !body[unsupported].is_null() {
                return Err(validation(format!(
                    "MCLE: TestState does not support '{unsupported}'"
                )));
            }
        }
        let (name, step) = asl::parse_state(definition, body["stateName"].as_str())
            .map_err(|p| error("InvalidDefinition", asl::message(&p)))?;
        let state_input = json_member(body, "input")?.unwrap_or_else(|| json!({}));
        let vars = match json_member(body, "variables")? {
            None => Vars::new(),
            Some(Value::Object(o)) => o,
            Some(_) => return Err(validation("'variables' must be a JSON object")),
        };
        let mock = body.get("mock").filter(|m| !m.is_null());
        let level = body["inspectionLevel"].as_str().unwrap_or("INFO");
        let role = body["roleArn"].as_str().unwrap_or_default();
        if !role.is_empty() {
            self.check_role(&ctx.sandbox, role)?;
        }
        let (account, region) = scope(ctx);
        let now_ms = self.now();
        let uid = self.host.ids.uuid().to_string();
        let test = Test {
            exec: ExecInfo {
                id: format!("arn:aws:states:{region}:{account}:execution:TestState:{uid}"),
                name: uid.clone(),
                uid: uid.clone(),
                input: state_input.clone(),
                role: role.into(),
                start_ms: now_ms,
                depth: input
                    .header(DEPTH_HEADER)
                    .and_then(|d| d.parse().ok())
                    .unwrap_or(0),
                meta: json!({
                    "stateMachineArn":
                        format!("arn:aws:states:{region}:{account}:stateMachine:TestState"),
                    "stateMachineName": "TestState",
                }),
            },
            name,
            input: state_input,
            vars,
            now_ms,
            seed: Sha256::digest(uid.as_bytes()).into(),
        };
        let mut report = Report::default();
        report.note("input", &test.input);
        let next = step.next.as_deref();
        match &step.node {
            Node::Assign { output } | Node::Succeed { output } => {
                match test.apply(output, None, None) {
                    Ok(done) => report.succeeded(&test, done, next),
                    Err(e) => report.failed(&test, e, None),
                }
            }
            Node::Wait { until, output } => {
                // The wait itself is not slept through.
                match test
                    .eval(until)
                    .and_then(|_| test.apply(output, None, None))
                {
                    Ok(done) => report.succeeded(&test, done, next),
                    Err(e) => report.failed(&test, e, None),
                }
            }
            Node::Fail { error: expr } => match test.eval(expr) {
                Ok(v) => {
                    let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
                    report.failed(
                        &test,
                        WorkflowError::new(text("error"), text("cause")),
                        None,
                    );
                }
                Err(e) => report.failed(&test, e, None),
            },
            Node::Choice {
                branches,
                default,
                no_match,
            } => {
                let chosen = (|| {
                    for (condition, next, output) in branches {
                        if test.eval(condition)? == Value::Bool(true) {
                            return Ok((next.as_deref(), test.apply(output, None, None)?));
                        }
                    }
                    match default {
                        Some((next, output)) => {
                            Ok((next.as_deref(), test.apply(output, None, None)?))
                        }
                        None => Err(WorkflowError::new(
                            no_match.clone().unwrap_or_default(),
                            "No choice matched",
                        )),
                    }
                })();
                match chosen {
                    Ok((next, done)) => report.succeeded(&test, done, next),
                    Err(e) => report.failed(&test, e, None),
                }
            }
            Node::Task {
                task,
                input,
                output,
                handlers,
                ..
            } => {
                if mock.is_none() {
                    if role.is_empty() {
                        return Err(validation("'roleArn' is required to test a Task state"));
                    }
                    let pattern = task["pattern"].as_str().unwrap_or_default();
                    if task["family"] == "activity" || !pattern.is_empty() {
                        return Err(validation(
                            "TestState cannot run activities or the .sync and \
                             .waitForTaskToken patterns without a mock",
                        ));
                    }
                }
                match test.eval(input) {
                    Err(e) => report.failed(&test, e, Some(handlers)),
                    Ok(arguments) => {
                        inspect_input(&test, &mut report, input, &arguments);
                        let result = match mock {
                            Some(m) => mocked(m)?,
                            None => self.run_task(ctx, &test, &uid, task, arguments).await,
                        };
                        finish(&test, &mut report, output, result, Some(handlers), next);
                    }
                }
            }
            Node::Parallel {
                output, handlers, ..
            }
            | Node::Map {
                output, handlers, ..
            } => {
                let Some(m) = mock else {
                    return Err(validation(
                        "a Map or Parallel state can only be tested with a mock",
                    ));
                };
                let result = mocked(m)?;
                finish(&test, &mut report, output, result, Some(handlers), next);
            }
            _ => return Err(validation("this state cannot be tested")),
        }
        if level != "INFO" {
            report
                .out
                .insert("inspectionData".into(), Value::Object(report.inspection));
        }
        Ok(Value::Object(report.out))
    }

    async fn run_task(
        &self,
        ctx: &RequestContext,
        test: &Test,
        token: &str,
        task: &Value,
        input: Value,
    ) -> Result<Value, WorkflowError> {
        let call = TaskCtx {
            sandbox: ctx.sandbox.clone(),
            exec: test.exec.clone(),
            step: test.name.clone(),
            token: token.into(),
        };
        if task["family"] == "map" {
            return Err(WorkflowError::new(
                "States.Runtime",
                "MCLE: TestState needs a mock for a Map state",
            ));
        }
        let runner = tasks::Runner {
            host: self.host.clone(),
            runs: MapRuns::new(&self.host),
            engine: Default::default(),
        };
        match runner.start(&call, task, input).await {
            TaskPoll::Done(r) => r,
            _ => Err(WorkflowError::new(
                "States.Runtime",
                "MCLE: the task did not answer at once",
            )),
        }
    }
}

/// The `mock` member: a result, or an error.
fn mocked(mock: &Value) -> Result<Result<Value, WorkflowError>, CloudError> {
    match (json_member(mock, "result")?, mock.get("errorOutput")) {
        (Some(v), None) => Ok(Ok(v)),
        (None, Some(e)) => {
            let text = |k: &str| e[k].as_str().unwrap_or_default().to_string();
            Ok(Err(WorkflowError::new(text("error"), text("cause"))))
        }
        _ => Err(validation(
            "a mock needs exactly one of 'result' and 'errorOutput'",
        )),
    }
}

fn inspect_input(test: &Test, report: &mut Report, input: &Value, arguments: &Value) {
    if input["q"] == "n" {
        return report.note("afterArguments", arguments);
    }
    let mut filtered = input.clone();
    if let Some(o) = filtered.as_object_mut() {
        o.remove("params");
    }
    if let Ok(v) = test.eval(&filtered) {
        report.note("afterInputPath", &v);
    }
    report.note("afterParameters", arguments);
}

/// Applies the state's output fields to a task's result.
fn finish(
    test: &Test,
    report: &mut Report,
    output: &Value,
    result: Result<Value, WorkflowError>,
    handlers: Option<&Handlers>,
    next: Option<&str>,
) {
    let result = match result {
        Ok(r) => r,
        Err(e) => return report.failed(test, e, handlers),
    };
    report.note("result", &result);
    if output["q"] != "n" {
        // The same processing, stopped after each step.
        let mut partial = output.clone();
        for (drop, key) in [("op", "afterResultPath"), ("rp", "afterResultSelector")] {
            if let Some(o) = partial.as_object_mut() {
                o.remove(drop);
            }
            if let Ok((v, _)) = test.apply(&partial, Some(&result), None) {
                report.note(key, &v);
            }
        }
    }
    match test.apply(output, Some(&result), None) {
        Ok(done) => report.succeeded(test, done, next),
        Err(e) => report.failed(test, e, handlers),
    }
}
