//! Distributed Map. The state compiles to a task of family `map`: the runner reads the items,
//! starts one child execution per item (or batch) and waits for them, so the engine is unchanged.

use crate::expr::Asl;
use crate::tasks;
use mcle_cloud_aws::targets::{self, Call};
use mcle_engine_workflow::{
    Dialect, Env, ExecInfo, StartError, StartRequest, Status, TaskCtx, TaskPoll, WorkflowEngine,
    WorkflowError,
};
use mcle_sdk::{Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

/// Items one Map Run reads at most.
const MAX_ITEMS: usize = 10_000;
/// Bytes of the child inputs one Map Run holds at most.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// Child executions of one Map Run running at once, below the engine's running limit.
const MAX_CHILDREN: u64 = 40;
/// The largest input of one child execution.
const PAYLOAD: usize = 262_144;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStatus {
    Running,
    Succeeded,
    Failed,
    Aborted,
}

impl RunStatus {
    pub fn name(self) -> &'static str {
        match self {
            RunStatus::Running => "RUNNING",
            RunStatus::Succeeded => "SUCCEEDED",
            RunStatus::Failed => "FAILED",
            RunStatus::Aborted => "ABORTED",
        }
    }
}

/// One child execution's input, and what became of it.
#[derive(Clone, Serialize, Deserialize)]
pub struct Batch {
    pub input: Value,
    pub items: u64,
    pub child: Option<String>,
    pub status: Option<Status>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct MapRun {
    pub arn: String,
    pub execution: String,
    pub state_machine: String,
    pub step: String,
    pub status: RunStatus,
    pub start_ms: i64,
    pub stop_ms: Option<i64>,
    pub max_concurrency: u64,
    pub tolerated_count: Option<u64>,
    pub tolerated_percentage: Option<f64>,
    pub batches: usize,
    pub redrive_count: u64,
    pub redrive_ms: Option<i64>,
    pub results_written: u64,
    definition: String,
    express: bool,
    label: String,
    writer: Option<Writer>,
    role: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Writer {
    bucket: String,
    prefix: String,
}

/// Counts of the children of a run, by items or by executions.
#[derive(Default, Clone, Copy)]
pub struct Counts {
    pub pending: u64,
    pub running: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub timed_out: u64,
    pub aborted: u64,
}

impl Counts {
    pub fn total(&self) -> u64 {
        self.pending + self.running + self.succeeded + self.failed + self.timed_out + self.aborted
    }
    fn add(&mut self, status: Option<Status>, started: bool, n: u64) {
        let slot = match status {
            None if started => &mut self.running,
            None => &mut self.pending,
            Some(Status::Running) => &mut self.running,
            Some(Status::Succeeded) => &mut self.succeeded,
            Some(Status::Failed) => &mut self.failed,
            Some(Status::TimedOut) => &mut self.timed_out,
            Some(Status::Aborted) => &mut self.aborted,
        };
        *slot += n;
    }
}

pub struct MapRuns {
    runs: Store<MapRun>,
    batches: Store<Batch>,
}

impl MapRuns {
    pub fn new(host: &Host) -> Self {
        MapRuns {
            runs: Store::new(host.state.clone(), "sfn-map-runs"),
            batches: Store::new(host.state.clone(), "sfn-map-batches"),
        }
    }

    pub fn get(&self, sb: &SandboxId, arn: &str) -> Option<MapRun> {
        self.runs.get(sb, arn)
    }

    pub fn of_execution(&self, sb: &SandboxId, execution: &str) -> Vec<MapRun> {
        let mut all: Vec<MapRun> = self
            .runs
            .list(sb, "")
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| r.execution == execution)
            .collect();
        all.sort_by(|a, b| (a.start_ms, &a.arn).cmp(&(b.start_ms, &b.arn)));
        all
    }

    pub fn put(&self, sb: &SandboxId, run: &MapRun) {
        let _ = self.runs.put(sb, &run.arn, run);
    }

    pub fn batches(&self, sb: &SandboxId, run: &MapRun) -> Vec<(String, Batch)> {
        self.batches.list(sb, &format!("{}/", run.arn))
    }

    fn put_batch(&self, sb: &SandboxId, key: &str, b: &Batch) {
        let _ = self.batches.put(sb, key, b);
    }

    /// Item and execution counts, reading the children that have not finished from the engine.
    pub fn counts(
        &self,
        sb: &SandboxId,
        engine: &WorkflowEngine,
        run: &MapRun,
    ) -> (Counts, Counts) {
        let (mut items, mut executions) = (Counts::default(), Counts::default());
        for (_, b) in self.batches(sb, run) {
            let status = b.status.or_else(|| {
                let child = b.child.as_ref()?;
                engine.get(sb, child).map(|x| x.status)
            });
            items.add(status, b.child.is_some(), b.items);
            executions.add(status, b.child.is_some(), 1);
        }
        (items, executions)
    }

    /// Stops the children of a run whose Map state is over.
    pub fn abort(&self, sb: &SandboxId, engine: &WorkflowEngine, run: &mut MapRun, now: i64) {
        for (key, mut b) in self.batches(sb, run) {
            let Some(child) = b.child.clone().filter(|_| b.status.is_none()) else {
                continue;
            };
            engine.stop(sb, &child, WorkflowError::new("", ""));
            b.status = engine.get(sb, &child).map(|x| x.status);
            self.put_batch(sb, &key, &b);
        }
        if run.status == RunStatus::Running {
            run.status = RunStatus::Aborted;
            run.stop_ms = Some(now);
            self.put(sb, run);
        }
    }

    /// Makes every child that did not succeed run again.
    fn redrive(&self, sb: &SandboxId, run: &mut MapRun, count: u64, now: i64) {
        for (key, mut b) in self.batches(sb, run) {
            if b.status != Some(Status::Succeeded) {
                b.status = None;
                b.child = None;
                self.put_batch(sb, &key, &b);
            }
        }
        run.status = RunStatus::Running;
        run.stop_ms = None;
        run.redrive_count = count;
        run.redrive_ms = Some(now);
        self.put(sb, run);
    }
}

fn failure(error: &str, cause: impl Into<String>) -> WorkflowError {
    WorkflowError::new(error, cause)
}

fn runtime(cause: impl Into<String>) -> WorkflowError {
    failure("States.Runtime", cause)
}

fn now_ms(host: &Host) -> i64 {
    (host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
}

/// The run id in an ARN built from an evaluation seed.
pub fn run_id(seed: &[u8; 32]) -> String {
    let h: String = seed[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// `arn:…:mapRun:{machine}/{label}:{id}` for a state of `state_machine`.
pub fn run_arn(state_machine: &str, label: &str, id: &str) -> String {
    format!(
        "{}/{label}:{id}",
        state_machine.replacen(":stateMachine:", ":mapRun:", 1)
    )
}

/// What the Map's input expression hands the runner.
pub fn task_input(env: &Env<'_>, data: Value) -> Value {
    json!({
        "input": data,
        "vars": env.vars,
        "run": run_id(&env.seed),
    })
}

pub struct Runner<'a> {
    pub host: &'a Host,
    pub runs: &'a MapRuns,
    pub engine: WorkflowEngine,
}

struct Eval<'a> {
    host: &'a Host,
    exec: &'a ExecInfo,
    step: &'a str,
    data: Value,
    vars: Map<String, Value>,
    jsonata: bool,
}

impl Eval<'_> {
    fn run(&self, expr: &Value, item: Option<(usize, &Value)>) -> Result<Value, WorkflowError> {
        let mut h = Sha256::new();
        h.update(self.exec.uid.as_bytes());
        h.update(self.step.as_bytes());
        h.update(item.map_or(0, |(i, _)| i + 1).to_le_bytes());
        let env = Env {
            data: &self.data,
            result: None,
            error: None,
            vars: &self.vars,
            exec: self.exec,
            step: self.step,
            entered_ms: now_ms(self.host),
            retry_count: 0,
            token: None,
            item,
            now_ms: now_ms(self.host),
            seed: h.finalize().into(),
        };
        Asl.eval(expr, &env)
    }

    /// A payload template of the state: `Parameters` or `Arguments` style.
    fn template(
        &self,
        t: &Value,
        field: &str,
        item: Option<(usize, &Value)>,
    ) -> Result<Value, WorkflowError> {
        match self.jsonata {
            true => self.run(&json!({ "q": "n", "k": "value", "f": field, "t": t }), item),
            false => self.run(&json!({ "k": "selector", "sel": t }), item),
        }
    }

    /// A number given literally, by `{field}Path`, or as a JSONata expression.
    fn number(&self, spec: &Value, field: &str) -> Result<Option<f64>, WorkflowError> {
        let literal = &spec[field];
        let path = &spec[format!("{field}Path")];
        let value = if let Some(p) = path.as_str() {
            self.run(&json!({ "k": "path", "path": p }), None)?
        } else if literal.is_null() {
            return Ok(None);
        } else if self.jsonata {
            self.run(
                &json!({ "q": "n", "k": "value", "f": field, "t": literal }),
                None,
            )?
        } else {
            literal.clone()
        };
        value
            .as_f64()
            .filter(|n| *n >= 0.0)
            .map(Some)
            .ok_or_else(|| runtime(format!("{field} must be a non-negative number")))
    }

    fn whole(&self, spec: &Value, field: &str) -> Result<Option<u64>, WorkflowError> {
        Ok(self.number(spec, field)?.map(|n| n as u64))
    }
}

impl Runner<'_> {
    /// The whole Map Run, as one call of the task: a restarted call carries on with it.
    pub async fn run(&self, x: &TaskCtx, task: &Value, input: Value) -> TaskPoll {
        let arn = match self.begin(x, task, input).await {
            Ok(arn) => arn,
            Err(e) => return TaskPoll::Done(Err(e)),
        };
        loop {
            let Some(run) = self.runs.get(&x.sandbox, &arn) else {
                return TaskPoll::Done(Err(runtime("MCLE: the Map Run no longer exists")));
            };
            match self.advance(x, run).await {
                Ok(Some(result)) => return TaskPoll::Done(Ok(result)),
                // Real time, so a fixed clock does not turn the wait into a busy loop.
                Ok(None) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
                Err(e) => return TaskPoll::Done(Err(e)),
            }
        }
    }

    async fn begin(
        &self,
        x: &TaskCtx,
        task: &Value,
        input: Value,
    ) -> Result<String, WorkflowError> {
        let sm = x.exec.meta["stateMachineArn"].as_str().unwrap_or_default();
        let label = task["label"].as_str().unwrap_or_default();
        let redrives = x.exec.meta["redriveCount"].as_u64().unwrap_or(0);
        let now = now_ms(self.host);
        // A redrive carries on with the run that failed here.
        if redrives > 0 {
            let failed = self
                .runs
                .of_execution(&x.sandbox, &x.exec.id)
                .into_iter()
                .rev()
                .find(|r| r.step == x.step);
            if let Some(mut run) =
                failed.filter(|r| r.redrive_count < redrives && r.status != RunStatus::Succeeded)
            {
                self.runs.redrive(&x.sandbox, &mut run, redrives, now);
                return Ok(run.arn);
            }
        }
        let arn = run_arn(sm, label, input["run"].as_str().unwrap_or_default());
        if self.runs.get(&x.sandbox, &arn).is_some() {
            return Ok(arn);
        }
        let jsonata = task["jsonata"] == true;
        let eval = Eval {
            host: self.host,
            exec: &x.exec,
            step: &x.step,
            data: input["input"].clone(),
            vars: input["vars"].as_object().cloned().unwrap_or_default(),
            jsonata,
        };
        let spec = &task["spec"];
        let items = match spec.get("ItemReader") {
            Some(reader) => self.read(x, &eval, reader).await?,
            None => {
                let value = eval.run(&task["items"], None)?;
                items_of(value)?
            }
        };
        if items.len() > MAX_ITEMS {
            return Err(runtime(format!(
                "MCLE: a distributed Map reads at most {MAX_ITEMS} items"
            )));
        }
        let mut selected = Vec::with_capacity(items.len());
        let mut bytes = 0;
        for (i, item) in items.iter().enumerate() {
            let v = match spec.get("ItemSelector").or_else(|| spec.get("Parameters")) {
                Some(t) => eval.template(t, "ItemSelector", Some((i, item)))?,
                None => item.clone(),
            };
            let size = v.to_string().len();
            bytes += size;
            if bytes > MAX_BYTES {
                return Err(failure(
                    "States.DataLimitExceeded",
                    "MCLE: the items of the Map Run exceed 32 MiB",
                ));
            }
            selected.push((v, size));
        }
        let batches = batch(&eval, spec, selected)?;
        let writer = match spec.get("ResultWriter") {
            Some(w) => Some(writer(&eval, w)?),
            None => None,
        };
        let max_concurrency = eval.whole(spec, "MaxConcurrency")?.unwrap_or(0);
        let tolerated_count = eval.whole(spec, "ToleratedFailureCount")?;
        let tolerated_percentage = eval.number(spec, "ToleratedFailurePercentage")?;
        if tolerated_percentage.is_some_and(|p| p > 100.0) {
            return Err(runtime("ToleratedFailurePercentage must be at most 100"));
        }
        for (i, (input, items)) in batches.iter().enumerate() {
            if input.to_string().len() > PAYLOAD {
                return Err(failure(
                    "States.DataLimitExceeded",
                    "The input of a child workflow execution exceeds the maximum size.",
                ));
            }
            let b = Batch {
                input: input.clone(),
                items: *items,
                child: None,
                status: None,
            };
            self.runs
                .put_batch(&x.sandbox, &format!("{arn}/{i:08}"), &b);
        }
        let run = MapRun {
            arn: arn.clone(),
            execution: x.exec.id.clone(),
            state_machine: sm.to_string(),
            step: x.step.clone(),
            status: RunStatus::Running,
            start_ms: now,
            stop_ms: None,
            max_concurrency,
            tolerated_count,
            tolerated_percentage,
            batches: batches.len(),
            redrive_count: redrives,
            redrive_ms: None,
            results_written: 0,
            definition: task["definition"].as_str().unwrap_or_default().to_string(),
            express: task["express"] == true,
            label: label.to_string(),
            writer,
            role: x.exec.role.clone(),
        };
        self.runs.put(&x.sandbox, &run);
        Ok(arn)
    }

    /// Starts what may start, records what finished; the Map's result when all of it did.
    async fn advance(&self, x: &TaskCtx, mut run: MapRun) -> Result<Option<Value>, WorkflowError> {
        let sb = &x.sandbox;
        let mut batches = self.runs.batches(sb, &run);
        let (mut running, mut bad, mut total) = (0u64, 0u64, 0u64);
        let mut open = false;
        for (key, b) in &mut batches {
            total += b.items;
            if b.status.is_none() {
                if let Some(x) = b.child.as_ref().and_then(|c| self.engine.get(sb, c)) {
                    if x.status == Status::Running {
                        running += 1;
                        open = true;
                    } else {
                        b.status = Some(x.status);
                        self.runs.put_batch(sb, key, b);
                    }
                }
            }
            if b.status.is_some_and(|s| s != Status::Succeeded) {
                bad += b.items;
            }
        }
        // Looked at after the children: whoever stops them has stopped the parent first.
        let parent = self.engine.get(sb, &run.execution);
        if parent.is_none_or(|p| p.status != Status::Running) {
            self.runs
                .abort(sb, &self.engine, &mut run, now_ms(self.host));
            return Err(runtime("MCLE: the execution of the Map Run ended"));
        }
        if exceeded(&run, bad, total) {
            self.runs
                .abort(sb, &self.engine, &mut run, now_ms(self.host));
            run.status = RunStatus::Failed;
            self.write(x, &mut run).await?;
            self.runs.put(sb, &run);
            return Err(failure(
                "States.ExceedToleratedFailureThreshold",
                "The specified tolerated failure threshold was exceeded",
            ));
        }
        let limit = match run.max_concurrency {
            0 => MAX_CHILDREN,
            n => n.min(MAX_CHILDREN),
        };
        let mut program = None;
        for (key, b) in &mut batches {
            if b.status.is_some() || b.child.is_some() {
                continue;
            }
            open = true;
            if running >= limit {
                break;
            }
            let program = match &program {
                Some(p) => p,
                None => program.insert(
                    crate::asl::parse(&run.definition)
                        .map_err(|p| runtime(crate::asl::message(&p)))?,
                ),
            };
            let name = self.host.ids.uuid().to_string();
            let id = format!(
                "{}/{}:{name}",
                run.state_machine
                    .replacen(":stateMachine:", ":execution:", 1),
                run.label
            );
            let request = StartRequest {
                id: id.clone(),
                name,
                program: program.clone(),
                input: b.input.clone(),
                role: run.role.clone(),
                depth: x.exec.depth,
                meta: json!({
                    "stateMachineArn": run.state_machine,
                    "stateMachineName": x.exec.meta["stateMachineName"],
                    "definition": run.definition,
                    "updated_ms": x.exec.meta["updated_ms"],
                    "revision": x.exec.meta["revision"],
                    "express": run.express,
                    "mapRunArn": run.arn,
                    "itemCount": b.items,
                }),
                record_history: !run.express,
            };
            match self.engine.start(sb, request) {
                Ok(_) => {
                    b.child = Some(id);
                    self.runs.put_batch(sb, key, b);
                    running += 1;
                }
                // Other executions hold the sandbox's slots; try again.
                Err(StartError::TooManyRunning) => break,
                Err(_) => return Err(runtime("MCLE: a child execution could not start")),
            }
        }
        if open {
            return Ok(None);
        }
        run.status = RunStatus::Succeeded;
        run.stop_ms = Some(now_ms(self.host));
        if run.writer.is_some() {
            let key = self.write(x, &mut run).await?;
            self.runs.put(sb, &run);
            let bucket = run.writer.as_ref().map(|w| w.bucket.clone());
            return Ok(Some(json!({
                "MapRunArn": run.arn,
                "ResultWriterDetails": { "Bucket": bucket, "Key": key },
            })));
        }
        let mut results = Vec::new();
        let mut size = 0;
        for (_, b) in &batches {
            if b.status != Some(Status::Succeeded) {
                continue;
            }
            let child = b.child.as_ref().and_then(|c| self.engine.get(sb, c));
            let output = child.map(|c| c.output).unwrap_or_default();
            size += output.to_string().len();
            if size > PAYLOAD {
                run.status = RunStatus::Failed;
                self.runs.put(sb, &run);
                return Err(failure(
                    "States.DataLimitExceeded",
                    "The state/task returned a result with a size exceeding the maximum number \
                     of bytes service limit.",
                ));
            }
            results.push(output);
        }
        self.runs.put(sb, &run);
        Ok(Some(Value::Array(results)))
    }

    async fn s3(
        &self,
        x: &TaskCtx,
        call: Call,
    ) -> Result<mcle_sdk::OpOutput, mcle_sdk::CloudError> {
        let who = targets::As {
            sandbox: &x.sandbox,
            principal: tasks::role_principal(&x.exec.role, &x.exec.name, &x.exec.id),
            origin: tasks::origin(&x.exec.id),
            depth: x.exec.depth.saturating_add(1),
        };
        targets::invoke(self.host, who, &x.exec.id, call).await
    }

    async fn read(
        &self,
        x: &TaskCtx,
        eval: &Eval<'_>,
        reader: &Value,
    ) -> Result<Vec<Value>, WorkflowError> {
        let failed = |m: String| failure("States.ItemReaderFailed", m);
        let resource = reader["Resource"].as_str().unwrap_or_default();
        let (field, params) = match eval.jsonata {
            true => ("Arguments", &reader["Arguments"]),
            false => ("Parameters", &reader["Parameters"]),
        };
        let params = eval.template(params, field, None)?;
        let config = &reader["ReaderConfig"];
        let max = eval.whole(config, "MaxItems")?.filter(|n| *n > 0);
        let bucket = params["Bucket"]
            .as_str()
            .ok_or_else(|| failed("ItemReader needs a Bucket".into()))?;
        let limit = max.map_or(MAX_ITEMS + 1, |n| (n as usize).min(MAX_ITEMS + 1));
        if resource.ends_with(":listObjectsV2") {
            let mut items: Vec<Value> = Vec::new();
            let mut token: Option<String> = None;
            loop {
                let mut call = Call::new("s3", "ListObjectsV2", Value::Null);
                call.path.push(("Bucket".into(), bucket.into()));
                call.query.push(("list-type".into(), "2".into()));
                if let Some(p) = params["Prefix"].as_str() {
                    call.query.push(("prefix".into(), p.into()));
                }
                if let Some(t) = &token {
                    call.query.push(("continuation-token".into(), t.clone()));
                }
                let out = self.s3(x, call).await.map_err(|e| failed(e.message))?;
                let doc =
                    mcle_cloud_aws::xml::parse(&targets::response_bytes(&out)).map_err(failed)?;
                let list = &doc["ListBucketResult"];
                let contents = match &list["Contents"] {
                    Value::Array(a) => a.clone(),
                    Value::Null => Vec::new(),
                    one => vec![one.clone()],
                };
                for o in contents {
                    let modified = o["LastModified"]
                        .as_str()
                        .and_then(crate::expr::parse_time)
                        .unwrap_or(0);
                    items.push(json!({
                        "Etag": o["ETag"],
                        "Key": o["Key"],
                        "LastModified": modified / 1000,
                        "Size": o["Size"].as_str().and_then(|s| s.parse::<u64>().ok()),
                        "StorageClass": o["StorageClass"],
                    }));
                }
                token = list["NextContinuationToken"].as_str().map(str::to_string);
                if items.len() >= limit || token.is_none() {
                    break;
                }
            }
            items.truncate(limit);
            return Ok(items);
        }
        let key = params["Key"]
            .as_str()
            .ok_or_else(|| failed("ItemReader needs a Key".into()))?;
        let mut call = Call::new("s3", "GetObject", Value::Null);
        call.path.push(("Bucket".into(), bucket.into()));
        call.path.push(("Key".into(), key.into()));
        let out = self.s3(x, call).await.map_err(|e| failed(e.message))?;
        let data = targets::response_bytes(&out);
        if data.len() > MAX_BYTES {
            return Err(failed("MCLE: the object is larger than 32 MiB".into()));
        }
        let text =
            std::str::from_utf8(&data).map_err(|_| failed("the object is not UTF-8".into()))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut items = match config["InputType"].as_str().unwrap_or_default() {
            "JSON" => {
                let mut v: Value = serde_json::from_str(text).map_err(|e| failed(e.to_string()))?;
                if let Some(pointer) = config["ItemsPointer"].as_str() {
                    v = v
                        .pointer(pointer)
                        .cloned()
                        .ok_or_else(|| failed(format!("ItemsPointer {pointer} selects nothing")))?;
                }
                items_of(v).map_err(|e| failed(e.cause))?
            }
            "JSONL" => text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(limit)
                .map(serde_json::from_str)
                .collect::<Result<_, _>>()
                .map_err(|e| failed(e.to_string()))?,
            "CSV" => csv_items(config, text, limit).map_err(failed)?,
            other => {
                return Err(failed(format!(
                    "MCLE: InputType {other:?} is not supported"
                )))
            }
        };
        items.truncate(limit);
        Ok(items)
    }

    /// Writes the result files and the manifest; the manifest's key.
    async fn write(&self, x: &TaskCtx, run: &mut MapRun) -> Result<String, WorkflowError> {
        let Some(w) = run.writer.clone() else {
            return Ok(String::new());
        };
        let id = run.arn.rsplit(':').next().unwrap_or_default();
        let base = match w.prefix.trim_end_matches('/') {
            "" => id.to_string(),
            p => format!("{p}/{id}"),
        };
        let mut groups: [(&str, Vec<Value>); 3] = [
            ("FAILED", Vec::new()),
            ("PENDING", Vec::new()),
            ("SUCCEEDED", Vec::new()),
        ];
        for (_, b) in self.runs.batches(&x.sandbox, run) {
            let child = b
                .child
                .as_ref()
                .and_then(|c| self.engine.get(&x.sandbox, c));
            let Some(c) = child else {
                groups[1].1.push(json!({ "Input": b.input.to_string() }));
                continue;
            };
            let mut entry = json!({
                "ExecutionArn": c.info.id,
                "Input": c.info.input.to_string(),
                "InputDetails": { "Included": true },
                "Name": c.info.name,
                "RedriveCount": 0,
                "StartDate": crate::expr::rfc3339(c.info.start_ms),
                "StateMachineArn": format!("{}/{}", run.state_machine, run.label),
                "Status": crate::status_name(c.status),
                "StopDate": c.stop_ms.map(crate::expr::rfc3339),
            });
            let group = if c.status == Status::Succeeded {
                entry["Output"] = json!(c.output.to_string());
                entry["OutputDetails"] = json!({ "Included": true });
                run.results_written += b.items;
                2
            } else {
                if let Some(e) = &c.error {
                    entry["Error"] = json!(e.error);
                    entry["Cause"] = json!(e.cause);
                }
                0
            };
            groups[group].1.push(entry);
        }
        let mut files = Map::new();
        for (name, entries) in groups {
            let mut listed = Vec::new();
            if !entries.is_empty() {
                let key = format!("{base}/{name}_0.json");
                let body = Value::Array(entries).to_string();
                listed.push(json!({ "Key": key, "Size": body.len() }));
                self.put(x, &w.bucket, &key, body).await?;
            }
            files.insert(name.into(), Value::Array(listed));
        }
        let key = format!("{base}/manifest.json");
        let manifest = json!({
            "DestinationBucket": w.bucket,
            "MapRunArn": run.arn,
            "ResultFiles": files,
        });
        self.put(x, &w.bucket, &key, manifest.to_string()).await?;
        Ok(key)
    }

    async fn put(
        &self,
        x: &TaskCtx,
        bucket: &str,
        key: &str,
        body: String,
    ) -> Result<(), WorkflowError> {
        let mut call = Call::new("s3", "PutObject", Value::Null);
        call.path.push(("Bucket".into(), bucket.into()));
        call.path.push(("Key".into(), key.into()));
        call.raw = body.into();
        self.s3(x, call)
            .await
            .map(|_| ())
            .map_err(|e| failure("States.ResultWriterFailed", e.message))
    }
}

fn exceeded(run: &MapRun, failed: u64, total: u64) -> bool {
    if failed == 0 {
        return false;
    }
    let percent = failed as f64 * 100.0 / total.max(1) as f64;
    match (run.tolerated_count, run.tolerated_percentage) {
        (None, None) => true,
        (count, percentage) => {
            count.is_some_and(|c| failed > c) || percentage.is_some_and(|p| percent > p)
        }
    }
}

fn writer(eval: &Eval<'_>, w: &Value) -> Result<Writer, WorkflowError> {
    let (field, params) = match eval.jsonata {
        true => ("Arguments", &w["Arguments"]),
        false => ("Parameters", &w["Parameters"]),
    };
    let params = eval.template(params, field, None)?;
    Ok(Writer {
        bucket: params["Bucket"]
            .as_str()
            .ok_or_else(|| failure("States.ResultWriterFailed", "ResultWriter needs a Bucket"))?
            .to_string(),
        prefix: params["Prefix"].as_str().unwrap_or_default().to_string(),
    })
}

/// The child inputs and how many items each holds.
fn batch(
    eval: &Eval<'_>,
    spec: &Value,
    items: Vec<(Value, usize)>,
) -> Result<Vec<(Value, u64)>, WorkflowError> {
    let Some(b) = spec.get("ItemBatcher") else {
        return Ok(items.into_iter().map(|(v, _)| (v, 1)).collect());
    };
    let max_items = eval.whole(b, "MaxItemsPerBatch")?.filter(|n| *n > 0);
    let max_bytes = eval.whole(b, "MaxInputBytesPerBatch")?.filter(|n| *n > 0);
    let shared = match b.get("BatchInput") {
        Some(t) => Some(eval.template(t, "BatchInput", None)?),
        None => None,
    };
    let overhead = shared.as_ref().map_or(0, |v| v.to_string().len()) + 32;
    let max_bytes = max_bytes.map_or(PAYLOAD, |n| (n as usize).min(PAYLOAD));
    let mut out = Vec::new();
    let mut current: Vec<Value> = Vec::new();
    let mut size = overhead;
    let close = |current: &mut Vec<Value>, out: &mut Vec<(Value, u64)>| {
        if current.is_empty() {
            return;
        }
        let n = current.len() as u64;
        let mut input = json!({ "Items": std::mem::take(current) });
        if let Some(v) = &shared {
            input["BatchInput"] = v.clone();
        }
        out.push((input, n));
    };
    for (item, bytes) in items {
        let full =
            max_items.is_some_and(|n| current.len() as u64 >= n) || size + bytes + 1 > max_bytes;
        if full {
            close(&mut current, &mut out);
            size = overhead;
        }
        size += bytes + 1;
        current.push(item);
    }
    close(&mut current, &mut out);
    Ok(out)
}

/// An array's elements, or an object's members as `{Key, Value}`.
fn items_of(value: Value) -> Result<Vec<Value>, WorkflowError> {
    match value {
        Value::Array(a) => Ok(a),
        Value::Object(o) => Ok(o
            .into_iter()
            .map(|(k, v)| json!({ "Key": k, "Value": v }))
            .collect()),
        _ => Err(runtime("The items of a Map must be an array")),
    }
}

/// CSV records as objects of strings, keyed by the header.
fn csv_items(config: &Value, text: &str, limit: usize) -> Result<Vec<Value>, String> {
    let delimiter = match config["CSVDelimiter"].as_str().unwrap_or("COMMA") {
        "COMMA" => ',',
        "PIPE" => '|',
        "SEMICOLON" => ';',
        "SPACE" => ' ',
        "TAB" => '\t',
        other => return Err(format!("unknown CSVDelimiter {other}")),
    };
    let mut records = csv_records(text, delimiter)?.into_iter();
    let headers: Vec<String> = match config["CSVHeaderLocation"].as_str().unwrap_or_default() {
        "FIRST_ROW" => records.next().unwrap_or_default(),
        "GIVEN" => config["CSVHeaders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|h| h.as_str().map(str::to_string))
            .collect(),
        _ => return Err("CSVHeaderLocation must be FIRST_ROW or GIVEN".into()),
    };
    if headers.is_empty() {
        return Err("the CSV has no headers".into());
    }
    Ok(records
        .take(limit)
        .map(|r| {
            let mut fields = r.into_iter();
            let o: Map<String, Value> = headers
                .iter()
                .map(|h| (h.clone(), Value::String(fields.next().unwrap_or_default())))
                .collect();
            Value::Object(o)
        })
        .collect())
}

/// RFC 4180 records; blank lines are skipped.
fn csv_records(text: &str, delimiter: char) -> Result<Vec<Vec<String>>, String> {
    let mut records = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                c => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                record.push(std::mem::take(&mut field));
                if record.len() > 1 || !record[0].is_empty() {
                    records.push(std::mem::take(&mut record));
                }
                record.clear();
            }
            c if c == delimiter => record.push(std::mem::take(&mut field)),
            c => field.push(c),
        }
    }
    if quoted {
        return Err("a quoted CSV field is not closed".into());
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    Ok(records)
}

pub type Engine = Arc<Mutex<Option<WorkflowEngine>>>;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn reads_quoted_csv() {
        let r = csv_records("a,b\r\n\"x,\"\"y\"\"\",2\n\n3,\n", ',').unwrap();
        assert_eq!(r, vec![vec!["a", "b"], vec!["x,\"y\"", "2"], vec!["3", ""]]);
    }
}
