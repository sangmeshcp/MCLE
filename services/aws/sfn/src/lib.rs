#![forbid(unsafe_code)]

//! AWS Step Functions on the workflow engine (RFC 0012).

#[path = "../gen/mod.rs"]
pub mod gen;

mod aliases;
pub mod asl;
mod expr;
mod history;
mod intrinsics;
pub mod jsonata;
mod jsonpath;
mod map;
mod map_api;
mod states;
mod tasks;
mod test_state;

use asl::Diagnostic;
use history::seconds;
use mcle_engine_crud::CrudEngine;
use mcle_engine_workflow::{
    Execution, Limits, StartError, StartRequest, Status, TaskError, WorkflowEngine, WorkflowError,
};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store, DEPTH_HEADER,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub use mcle_cloud_aws::sdkops::{SdkService, SERVICES};

/// How long `GetActivityTask` holds a request with no task (AWS holds 60 seconds).
const ACTIVITY_POLL: Duration = Duration::from_secs(5);
/// The longest a `StartSyncExecution` runs, in real time.
const SYNC_LIMIT: Duration = Duration::from_secs(300);

#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    definition: String,
    role: String,
    revision: String,
    date_ms: i64,
    description: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Machine {
    arn: String,
    name: String,
    express: bool,
    created_ms: i64,
    current: Snapshot,
    logging: Value,
    tracing: Value,
    encryption: Value,
    tags: BTreeMap<String, String>,
    versions: BTreeMap<u32, Snapshot>,
    last_version: u32,
    #[serde(default)]
    aliases: BTreeMap<String, aliases::Alias>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Activity {
    arn: String,
    name: String,
    created_ms: i64,
    tags: BTreeMap<String, String>,
}

pub struct StepFunctions {
    host: Host,
    machines: Store<Machine>,
    activities: Store<Activity>,
    engine: WorkflowEngine,
    runs: map::MapRuns,
    /// The runner's way back to the engine; emptied on drop to break the cycle.
    runner_engine: map::Engine,
    iam: CrudEngine,
}

impl Drop for StepFunctions {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.runner_engine.lock() {
            slot.take();
        }
    }
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let runner_engine = map::Engine::default();
    let engine = WorkflowEngine::new(
        host,
        "sfn",
        Arc::new(expr::Asl),
        Arc::new(tasks::Runner {
            host: host.clone(),
            runs: map::MapRuns::new(host),
            engine: runner_engine.clone(),
        }),
        Limits::default(),
    );
    if let Ok(mut slot) = runner_engine.lock() {
        *slot = Some(engine.clone());
    }
    Arc::new(StepFunctions {
        host: host.clone(),
        machines: Store::new(host.state.clone(), "sfn-machines"),
        activities: Store::new(host.state.clone(), "sfn-activities"),
        engine,
        runs: map::MapRuns::new(host),
        runner_engine,
        iam: CrudEngine::new(host),
    })
}

impl StepFunctions {
    /// The operations that only read and write what is stored, one at a time.
    fn stored(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let body = &input.body;
        match name {
            "CreateStateMachine" => self.create_machine(ctx, body),
            "UpdateStateMachine" => self.update_machine(ctx, body),
            "DescribeStateMachine" => self.describe_machine(ctx, body),
            "DeleteStateMachine" => self.delete_machine(ctx, body),
            "ListStateMachines" => self.list_machines(ctx, body),
            "DescribeStateMachineForExecution" => self.machine_for(ctx, body),
            "ValidateStateMachineDefinition" => validate(body),
            "PublishStateMachineVersion" => self.publish(ctx, body),
            "ListStateMachineVersions" => self.list_versions(ctx, body),
            "DeleteStateMachineVersion" => self.delete_version(ctx, body),
            "CreateStateMachineAlias" => self.create_alias(ctx, body),
            "DescribeStateMachineAlias" => self.describe_alias(ctx, body),
            "UpdateStateMachineAlias" => self.update_alias(ctx, body),
            "DeleteStateMachineAlias" => self.delete_alias(ctx, body),
            "ListStateMachineAliases" => self.list_aliases(ctx, body),
            "CreateActivity" => self.create_activity(ctx, body),
            "DescribeActivity" => self.activity(ctx, body).map(|a| {
                json!({ "activityArn": a.arn, "name": a.name, "creationDate": seconds(a.created_ms),
                    "encryptionConfiguration": { "type": "AWS_OWNED_KEY" } })
            }),
            "DeleteActivity" => {
                let arn = required(body, "activityArn")?;
                self.activities.delete(&ctx.sandbox, arn);
                Ok(json!({}))
            }
            "ListActivities" => self.list_activities(ctx, body),
            "StartExecution" => self.start(ctx, input, false).map(
                |x| json!({ "executionArn": x.info.id, "startDate": seconds(x.info.start_ms) }),
            ),
            "StopExecution" => self.stop(ctx, body),
            "DescribeExecution" => self.execution(ctx, body).map(|x| describe(&x)),
            "ListExecutions" => self.list_executions(ctx, body),
            "GetExecutionHistory" => self.execution_history(ctx, body),
            "RedriveExecution" => self.redrive(ctx, body),
            "DescribeMapRun" => self.describe_map_run(ctx, body),
            "ListMapRuns" => self.list_map_runs(ctx, body),
            "UpdateMapRun" => self.update_map_run(ctx, body),
            "SendTaskSuccess" => {
                let output = required(body, "output")?;
                let output = serde_json::from_str(output).map_err(|_| {
                    error("InvalidOutput", "Invalid Output: the output is not JSON")
                })?;
                self.task_call(body, |token| {
                    self.engine.complete(&ctx.sandbox, token, Ok(output))
                })
            }
            "SendTaskFailure" => {
                let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
                let failure = WorkflowError::new(text("error"), text("cause"));
                self.task_call(body, |token| {
                    self.engine.complete(&ctx.sandbox, token, Err(failure))
                })
            }
            "SendTaskHeartbeat" => {
                self.task_call(body, |token| self.engine.heartbeat(&ctx.sandbox, token))
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => self.tags(ctx, name, body),
            _ => Err(CloudError::not_implemented("sfn", name)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for StepFunctions {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.engine.restart(sandboxes);
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.engine.watch(&ctx.sandbox);
        let out = match meta.name {
            "TestState" => self.test_state(ctx, &input).await,
            "GetActivityTask" => self.activity_task(ctx, &input.body).await,
            "StartSyncExecution" => self.start_sync(ctx, &input).await,
            name => self.stored(ctx, name, &input),
        }?;
        Ok(OpOutput::json(out))
    }
}

fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn required<'a>(body: &'a Value, key: &str) -> Result<&'a str, CloudError> {
    body[key].as_str().ok_or_else(|| {
        error(
            "ValidationException",
            format!("Value at '{key}' failed to satisfy constraint: Member must not be null"),
        )
    })
}

fn valid_name(name: &str) -> Result<(), CloudError> {
    let bad =
        |c: char| c.is_control() || c.is_whitespace() || "<>{}[]?*\"#%\\^|~`$&,;:/".contains(c);
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(bad) {
        return Err(error("InvalidName", format!("Invalid Name: '{name}'")));
    }
    Ok(())
}

fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => Default::default(),
    }
}

fn arn(ctx: &RequestContext, kind: &str, name: &str) -> String {
    let (account, region) = scope(ctx);
    format!("arn:aws:states:{region}:{account}:{kind}:{name}")
}

fn tag_map(tags: &Value) -> BTreeMap<String, String> {
    tags.as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let value = t["value"].as_str().unwrap_or_default();
            Some((t["key"].as_str()?.to_string(), value.to_string()))
        })
        .collect()
}

/// One page of `items` and the token for the next.
fn page(items: Vec<Value>, body: &Value, key: &str) -> Result<Value, CloudError> {
    let max = body["maxResults"]
        .as_u64()
        .filter(|m| *m > 0)
        .unwrap_or(100);
    let start = match body["nextToken"].as_str() {
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| error("InvalidToken", "Invalid Token: 'Invalid token'"))?,
        None => 0,
    };
    let end = start
        .saturating_add(max.min(1000) as usize)
        .min(items.len());
    let slice = items.get(start..end).unwrap_or_default().to_vec();
    let mut out = Map::from_iter([(key.to_string(), Value::Array(slice))]);
    if end < items.len() {
        out.insert("nextToken".into(), json!(end.to_string()));
    }
    Ok(Value::Object(out))
}

fn diagnostics(problems: &[Diagnostic]) -> Value {
    json!({
        "result": if problems.is_empty() { "OK" } else { "FAIL" },
        "diagnostics": problems.iter().map(|p| json!({
            "severity": "ERROR", "code": p.code, "message": p.message, "location": p.location,
        })).collect::<Vec<_>>(),
        "truncated": false,
    })
}

fn validate(body: &Value) -> Result<Value, CloudError> {
    let definition = required(body, "definition")?;
    Ok(diagnostics(
        &asl::parse(definition).err().unwrap_or_default(),
    ))
}

fn check_definition(definition: &str) -> Result<(), CloudError> {
    asl::parse(definition)
        .map(|_| ())
        .map_err(|p| error("InvalidDefinition", asl::message(&p)))
}

fn status_name(s: Status) -> &'static str {
    match s {
        Status::Running => "RUNNING",
        Status::Succeeded => "SUCCEEDED",
        Status::Failed => "FAILED",
        Status::TimedOut => "TIMED_OUT",
        Status::Aborted => "ABORTED",
    }
}

fn is_express(x: &Execution) -> bool {
    x.info.meta["express"] == true
}

fn describe(x: &Execution) -> Value {
    let mut o = json!({
        "executionArn": x.info.id,
        "stateMachineArn": x.info.meta["stateMachineArn"],
        "name": x.info.name,
        "status": status_name(x.status),
        "startDate": seconds(x.info.start_ms),
        "input": x.info.input.to_string(),
        "inputDetails": { "included": true },
        "redriveCount": x.info.meta["redriveCount"].as_u64().unwrap_or(0),
    });
    let (redrivable, why) = map_api::redrivable(x);
    o["redriveStatus"] = json!(redrivable);
    if let Some(why) = why {
        o["redriveStatusReason"] = json!(why);
    }
    if let Some(at) = x.info.meta["redriveMs"].as_i64() {
        o["redriveDate"] = seconds(at);
    }
    if let Some(run) = x.info.meta["mapRunArn"].as_str() {
        o["mapRunArn"] = json!(run);
    }
    if let Some(stop) = x.stop_ms {
        o["stopDate"] = seconds(stop);
    }
    if x.status == Status::Succeeded {
        o["output"] = json!(x.output.to_string());
        o["outputDetails"] = json!({ "included": true });
    }
    if let Some(e) = &x.error {
        o["error"] = json!(e.error);
        o["cause"] = json!(e.cause);
    }
    if let Some(v) = x.info.meta["versionArn"].as_str() {
        o["stateMachineVersionArn"] = json!(v);
    }
    if let Some(v) = x.info.meta["aliasArn"].as_str() {
        o["stateMachineAliasArn"] = json!(v);
    }
    o
}

impl StepFunctions {
    fn now(&self) -> i64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    /// A state machine and, for a version ARN, the version.
    fn machine(&self, sb: &SandboxId, arn: &str) -> Result<(Machine, Option<u32>), CloudError> {
        let parts: Vec<&str> = arn.split(':').collect();
        if parts.len() < 7 || parts[2] != "states" || parts[5] != "stateMachine" {
            return Err(error("InvalidArn", format!("Invalid Arn: '{arn}'")));
        }
        let (base, version) = match parts.get(7) {
            Some(v) => (parts[..7].join(":"), v.parse::<u32>().ok()),
            None => (arn.to_string(), None),
        };
        let missing = || {
            error(
                "StateMachineDoesNotExist",
                format!("State Machine Does Not Exist: '{arn}'"),
            )
        };
        let m = self.machines.get(sb, &base).ok_or_else(missing)?;
        if parts.len() > 7 && version.is_none_or(|v| !m.versions.contains_key(&v)) {
            return Err(missing());
        }
        Ok((m, version))
    }

    /// A role that exists must trust Step Functions.
    fn check_role(&self, sb: &SandboxId, role: &str) -> Result<(), CloudError> {
        let parts: Vec<&str> = role.split(':').collect();
        if parts.len() != 6 || parts[2] != "iam" || !parts[5].starts_with("role/") {
            return Err(error("InvalidArn", format!("Invalid Role Arn: '{role}'")));
        }
        let name = role.rsplit('/').next().unwrap_or_default();
        let Some(record) = self.iam.get(sb, "role", &format!("{}/{name}", parts[4])) else {
            return Ok(());
        };
        let policy = &record.body["AssumeRolePolicyDocument"];
        let document = match policy.as_str() {
            Some(s) => s.to_string(),
            None => policy.to_string(),
        };
        if policy.is_null() || document.contains("states.") {
            return Ok(());
        }
        Err(CloudError::access_denied(
            "Neither the global service principal states.amazonaws.com, nor the regional one is \
             authorized to assume the provided role.",
        ))
    }

    fn create_machine(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = required(body, "name")?;
        valid_name(name)?;
        let definition = required(body, "definition")?;
        let role = required(body, "roleArn")?;
        let kind = body["type"].as_str().unwrap_or("STANDARD");
        if !matches!(kind, "STANDARD" | "EXPRESS") {
            return Err(error("ValidationException", format!("Unknown type {kind}")));
        }
        check_definition(definition)?;
        self.check_role(&ctx.sandbox, role)?;
        let publish = body["publish"] == true;
        let description = body["versionDescription"].as_str().unwrap_or_default();
        if !publish && !description.is_empty() {
            return Err(error(
                "ValidationException",
                "Version description can only be set when publish is true",
            ));
        }
        let arn = arn(ctx, "stateMachine", name);
        let logging = match &body["loggingConfiguration"] {
            Value::Null => json!({ "level": "OFF", "includeExecutionData": false }),
            v => v.clone(),
        };
        let tracing = match &body["tracingConfiguration"] {
            Value::Null => json!({ "enabled": false }),
            v => v.clone(),
        };
        let now = self.now();
        let snapshot = Snapshot {
            definition: definition.into(),
            role: role.into(),
            revision: self.host.ids.uuid().to_string(),
            date_ms: now,
            description: description.into(),
        };
        let mut m = Machine {
            arn: arn.clone(),
            name: name.into(),
            express: kind == "EXPRESS",
            created_ms: now,
            current: snapshot.clone(),
            logging,
            tracing,
            encryption: match &body["encryptionConfiguration"] {
                Value::Null => json!({ "type": "AWS_OWNED_KEY" }),
                v => v.clone(),
            },
            tags: tag_map(&body["tags"]),
            versions: BTreeMap::new(),
            last_version: 0,
            aliases: BTreeMap::new(),
        };
        if publish {
            m.last_version = 1;
            m.versions.insert(1, snapshot);
        }
        if !self.machines.insert_new(&ctx.sandbox, &arn, &m)? {
            let old = self.machines.get(&ctx.sandbox, &arn);
            let same = old.as_ref().is_some_and(|o| {
                o.current.definition == m.current.definition
                    && o.express == m.express
                    && o.logging == m.logging
                    && o.tracing == m.tracing
            });
            let Some(old) = old.filter(|_| same) else {
                return Err(error(
                    "StateMachineAlreadyExists",
                    format!("State Machine Already Exists: '{arn}'"),
                ));
            };
            m = old;
        }
        let mut out = json!({ "stateMachineArn": arn, "creationDate": seconds(m.created_ms) });
        if publish {
            out["stateMachineVersionArn"] = json!(format!("{arn}:{}", m.last_version));
        }
        Ok(out)
    }

    fn update_machine(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let (mut m, version) = self.machine(&ctx.sandbox, required(body, "stateMachineArn")?)?;
        if version.is_some() {
            return Err(error("InvalidArn", "a version cannot be updated"));
        }
        if let Some(d) = body["definition"].as_str() {
            check_definition(d)?;
            m.current.definition = d.into();
        }
        if let Some(r) = body["roleArn"].as_str() {
            self.check_role(&ctx.sandbox, r)?;
            m.current.role = r.into();
        }
        let mut changed = !body["definition"].is_null() || !body["roleArn"].is_null();
        for (key, slot) in [
            ("loggingConfiguration", &mut m.logging),
            ("tracingConfiguration", &mut m.tracing),
            ("encryptionConfiguration", &mut m.encryption),
        ] {
            if !body[key].is_null() {
                *slot = body[key].clone();
                changed = true;
            }
        }
        if !changed {
            return Err(error(
                "MissingRequiredParameter",
                "Either the definition, the role ARN, the LoggingConfiguration, or the \
                 TracingConfiguration must be specified",
            ));
        }
        m.current.revision = self.host.ids.uuid().to_string();
        m.current.date_ms = self.now();
        let mut out =
            json!({ "updateDate": seconds(m.current.date_ms), "revisionId": m.current.revision });
        if body["publish"] == true {
            let mut s = m.current.clone();
            s.description = body["versionDescription"]
                .as_str()
                .unwrap_or_default()
                .into();
            m.last_version += 1;
            m.versions.insert(m.last_version, s);
            out["stateMachineVersionArn"] = json!(format!("{}:{}", m.arn, m.last_version));
        }
        self.machines.put(&ctx.sandbox, &m.arn, &m)?;
        Ok(out)
    }

    fn describe_machine(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let arn = required(body, "stateMachineArn")?;
        let (m, version) = self.machine(&ctx.sandbox, arn)?;
        let s = version
            .and_then(|v| m.versions.get(&v))
            .unwrap_or(&m.current);
        let mut o = json!({
            "stateMachineArn": arn,
            "name": m.name,
            "status": "ACTIVE",
            "definition": s.definition,
            "roleArn": s.role,
            "type": if m.express { "EXPRESS" } else { "STANDARD" },
            "creationDate": seconds(if version.is_some() { s.date_ms } else { m.created_ms }),
            "revisionId": s.revision,
            "loggingConfiguration": m.logging,
            "tracingConfiguration": m.tracing,
            "encryptionConfiguration": m.encryption,
        });
        if !s.description.is_empty() {
            o["description"] = json!(s.description);
        }
        Ok(o)
    }

    fn delete_machine(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let arn = required(body, "stateMachineArn")?;
        if let Ok((m, None)) = self.machine(&ctx.sandbox, arn) {
            self.machines.delete(&ctx.sandbox, &m.arn);
        }
        Ok(json!({}))
    }

    fn list_machines(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let prefix = arn(ctx, "stateMachine", "");
        let items = self
            .machines
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .map(|(_, m)| {
                json!({ "stateMachineArn": m.arn, "name": m.name,
                    "type": if m.express { "EXPRESS" } else { "STANDARD" },
                    "creationDate": seconds(m.created_ms) })
            })
            .collect();
        page(items, body, "stateMachines")
    }

    fn machine_for(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let x = self.execution(ctx, body)?;
        let meta = &x.info.meta;
        Ok(json!({
            "stateMachineArn": meta["stateMachineArn"],
            "name": meta["stateMachineName"],
            "definition": meta["definition"],
            "roleArn": x.info.role,
            "updateDate": seconds(meta["updated_ms"].as_i64().unwrap_or(0)),
            "revisionId": meta["revision"],
        }))
    }

    fn publish(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let (mut m, _) = self.machine(&ctx.sandbox, required(body, "stateMachineArn")?)?;
        if body["revisionId"]
            .as_str()
            .is_some_and(|r| r != m.current.revision)
        {
            return Err(error(
                "ConflictException",
                "Failed to publish the State Machine version for revision: the revision changed",
            ));
        }
        // Publishing an unchanged revision answers with its version.
        let existing = m
            .versions
            .iter()
            .find(|(_, s)| s.revision == m.current.revision);
        let (n, date) = match existing {
            Some((n, s)) => (*n, s.date_ms),
            None => {
                let mut s = m.current.clone();
                s.description = body["description"].as_str().unwrap_or_default().into();
                s.date_ms = self.now();
                let date = s.date_ms;
                m.last_version += 1;
                m.versions.insert(m.last_version, s);
                self.machines.put(&ctx.sandbox, &m.arn, &m)?;
                (m.last_version, date)
            }
        };
        Ok(
            json!({ "stateMachineVersionArn": format!("{}:{n}", m.arn), "creationDate": seconds(date) }),
        )
    }

    fn list_versions(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let (m, _) = self.machine(&ctx.sandbox, required(body, "stateMachineArn")?)?;
        let items = m
            .versions
            .iter()
            .rev()
            .map(|(n, s)| {
                json!({ "stateMachineVersionArn": format!("{}:{n}", m.arn), "creationDate": seconds(s.date_ms) })
            })
            .collect();
        page(items, body, "stateMachineVersions")
    }

    fn delete_version(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let arn = required(body, "stateMachineVersionArn")?;
        let (mut m, version) = self.machine(&ctx.sandbox, arn)?;
        let Some(v) = version else {
            return Err(error("ValidationException", "a version ARN is required"));
        };
        if m.aliases.values().any(|a| a.uses(v)) {
            return Err(error(
                "ConflictException",
                "Version to be deleted must not be referenced by an alias",
            ));
        }
        m.versions.remove(&v);
        self.machines.put(&ctx.sandbox, &m.arn, &m)?;
        Ok(json!({}))
    }

    fn create_activity(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = required(body, "name")?;
        valid_name(name)?;
        let arn = arn(ctx, "activity", name);
        let a = self.activities.get(&ctx.sandbox, &arn).map_or_else(
            || {
                let a = Activity {
                    arn: arn.clone(),
                    name: name.into(),
                    created_ms: self.now(),
                    tags: tag_map(&body["tags"]),
                };
                self.activities.put(&ctx.sandbox, &arn, &a).map(|()| a)
            },
            Ok,
        )?;
        Ok(json!({ "activityArn": a.arn, "creationDate": seconds(a.created_ms) }))
    }

    fn activity(&self, ctx: &RequestContext, body: &Value) -> Result<Activity, CloudError> {
        let arn = required(body, "activityArn")?;
        self.activities.get(&ctx.sandbox, arn).ok_or_else(|| {
            error(
                "ActivityDoesNotExist",
                format!("Activity Does Not Exist: '{arn}'"),
            )
        })
    }

    fn list_activities(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let items = self
            .activities
            .list(&ctx.sandbox, &arn(ctx, "activity", ""))
            .into_iter()
            .map(|(_, a)| {
                json!({ "activityArn": a.arn, "name": a.name, "creationDate": seconds(a.created_ms) })
            })
            .collect();
        page(items, body, "activities")
    }

    async fn activity_task(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let a = self.activity(ctx, body)?;
        let started = json!({ "workerName": body["workerName"] });
        let until = std::time::Instant::now() + ACTIVITY_POLL;
        loop {
            let claimed = self.engine.claim(
                &ctx.sandbox,
                |task| task["resource"] == a.arn.as_str(),
                started.clone(),
            );
            if let Some((token, input)) = claimed {
                return Ok(json!({ "taskToken": token, "input": input.to_string() }));
            }
            if std::time::Instant::now() >= until {
                return Ok(json!({}));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn start(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        sync: bool,
    ) -> Result<Execution, CloudError> {
        let body = &input.body;
        let arn_given = required(body, "stateMachineArn")?;
        // An alias picks one of its versions.
        let alias = aliases::split(arn_given);
        let (m, version) = match &alias {
            Some((base, name)) => {
                let (m, _) = self.machine(&ctx.sandbox, base)?;
                let chosen = m.aliases.get(name).ok_or_else(|| {
                    error(
                        "StateMachineDoesNotExist",
                        format!("State Machine Does Not Exist: '{arn_given}'"),
                    )
                })?;
                let version = chosen.choose(self.host.ids.uuid().as_u128());
                (m, Some(version))
            }
            None => self.machine(&ctx.sandbox, arn_given)?,
        };
        if sync && !m.express {
            return Err(error(
                "StateMachineTypeNotSupported",
                "This operation is not supported by this type of state machine",
            ));
        }
        let snapshot = version
            .and_then(|v| m.versions.get(&v))
            .unwrap_or(&m.current);
        let name = match body["name"].as_str() {
            Some(n) => {
                valid_name(n)?;
                n.to_string()
            }
            None => self.host.ids.uuid().to_string(),
        };
        let given = body["input"].as_str().unwrap_or("{}");
        if given.len() > Limits::default().payload {
            return Err(error(
                "InvalidExecutionInput",
                "Invalid State Machine Execution Input: too large",
            ));
        }
        let value: Value = serde_json::from_str(given).map_err(|e| {
            error(
                "InvalidExecutionInput",
                format!("Invalid State Machine Execution Input: '{e}'"),
            )
        })?;
        let program = asl::parse(&snapshot.definition)
            .map_err(|p| error("InvalidDefinition", asl::message(&p)))?;
        let (account, region) = m
            .arn
            .split(':')
            .nth(4)
            .zip(m.arn.split(':').nth(3))
            .unwrap_or_default();
        // Express executions are unique per start, whatever their name.
        let id = if m.express {
            format!(
                "arn:aws:states:{region}:{account}:express:{}:{name}:{}",
                m.name,
                self.host.ids.uuid()
            )
        } else {
            format!(
                "arn:aws:states:{region}:{account}:execution:{}:{name}",
                m.name
            )
        };
        let depth = input
            .header(DEPTH_HEADER)
            .and_then(|d| d.parse().ok())
            .unwrap_or(0);
        let meta = json!({
            "stateMachineArn": m.arn,
            "stateMachineName": m.name,
            "definition": snapshot.definition,
            "revision": snapshot.revision,
            "updated_ms": snapshot.date_ms,
            "express": m.express,
            "versionArn": version.map(|v| format!("{}:{v}", m.arn)),
            "aliasArn": alias.map(|_| arn_given),
        });
        let request = StartRequest {
            id: id.clone(),
            name,
            program,
            input: value.clone(),
            role: snapshot.role.clone(),
            depth,
            meta,
            record_history: !m.express,
        };
        match self.engine.start(&ctx.sandbox, request) {
            Ok(x) => Ok(x),
            Err(StartError::AlreadyExists) => {
                // Starting a running execution again with the same input is idempotent.
                self.engine
                    .get(&ctx.sandbox, &id)
                    .filter(|x| x.status == Status::Running && x.info.input == value)
                    .ok_or_else(|| {
                        error(
                            "ExecutionAlreadyExists",
                            format!("Execution Already Exists: '{id}'"),
                        )
                    })
            }
            Err(StartError::TooManyRunning) => Err(error(
                "ExecutionLimitExceeded",
                "MCLE: too many executions are running in this sandbox (100)",
            )),
            Err(StartError::InputTooLarge) => Err(error(
                "InvalidExecutionInput",
                "Invalid State Machine Execution Input: too large",
            )),
        }
    }

    async fn start_sync(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let x = self.start(ctx, input, true)?;
        let x = self
            .engine
            .wait(&ctx.sandbox, &x.info.id, SYNC_LIMIT)
            .await
            .ok_or_else(|| CloudError::internal("MCLE: the execution was removed"))?;
        let mut o = describe(&x);
        if let Some(o) = o.as_object_mut() {
            o.remove("redriveCount");
            o.remove("redriveStatus");
            o.remove("redriveStatusReason");
        }
        let ran = x.stop_ms.unwrap_or(x.info.start_ms) - x.info.start_ms;
        o["billingDetails"] = json!({
            "billedMemoryUsedInMB": 64,
            "billedDurationInMilliseconds": (ran.max(1) + 99) / 100 * 100,
        });
        Ok(o)
    }

    fn execution(&self, ctx: &RequestContext, body: &Value) -> Result<Execution, CloudError> {
        let arn = required(body, "executionArn")?;
        self.engine
            .get(&ctx.sandbox, arn)
            .filter(|x| !is_express(x))
            .ok_or_else(|| {
                error(
                    "ExecutionDoesNotExist",
                    format!("Execution Does Not Exist: '{arn}'"),
                )
            })
    }

    fn stop(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let x = self.execution(ctx, body)?;
        let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
        let why = WorkflowError::new(text("error"), text("cause"));
        self.engine.stop(&ctx.sandbox, &x.info.id, why);
        self.abort_map_runs(ctx, &x.info.id);
        let stopped = self.engine.get(&ctx.sandbox, &x.info.id);
        let at = stopped
            .and_then(|x| x.stop_ms)
            .unwrap_or_else(|| self.now());
        Ok(json!({ "stopDate": seconds(at) }))
    }

    fn list_executions(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        if let Some(run) = body["mapRunArn"].as_str() {
            return self.list_children(ctx, run, body);
        }
        let given = required(body, "stateMachineArn")?;
        let alias = aliases::split(given);
        let base = alias.as_ref().map_or(given, |a| a.0.as_str());
        let (m, version) = self.machine(&ctx.sandbox, base)?;
        if m.express {
            return Err(error(
                "StateMachineTypeNotSupported",
                "This operation is not supported by this type of state machine",
            ));
        }
        let version = version.map(|v| format!("{}:{v}", m.arn));
        let filter = body["statusFilter"].as_str();
        let mut all = self.engine.list(&ctx.sandbox);
        all.retain(|x| {
            x.info.meta["stateMachineArn"] == m.arn.as_str()
                && x.info.meta["mapRunArn"].is_null()
                && version
                    .as_ref()
                    .is_none_or(|v| x.info.meta["versionArn"] == v.as_str())
                && alias
                    .as_ref()
                    .is_none_or(|_| x.info.meta["aliasArn"] == given)
                && filter.is_none_or(|f| status_name(x.status) == f)
        });
        all.sort_by(|a, b| (b.info.start_ms, &b.info.id).cmp(&(a.info.start_ms, &a.info.id)));
        let items = all
            .iter()
            .map(|x| {
                let mut o = json!({
                    "executionArn": x.info.id, "stateMachineArn": m.arn, "name": x.info.name,
                    "status": status_name(x.status), "startDate": seconds(x.info.start_ms),
                    "redriveCount": x.info.meta["redriveCount"].as_u64().unwrap_or(0),
                });
                if let Some(stop) = x.stop_ms {
                    o["stopDate"] = seconds(stop);
                }
                o
            })
            .collect();
        page(items, body, "executions")
    }

    fn execution_history(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let x = self.execution(ctx, body)?;
        let include = body["includeExecutionData"] != false;
        let mut events = self.engine.history(&ctx.sandbox, &x);
        if body["reverseOrder"] == true {
            events.reverse();
        }
        let max = body["maxResults"]
            .as_u64()
            .filter(|m| *m > 0)
            .unwrap_or(1000);
        let mut body = body.clone();
        body["maxResults"] = json!(max.min(1000));
        page(history::render(&x, &events, include), &body, "events")
    }

    fn task_call(
        &self,
        body: &Value,
        call: impl FnOnce(&str) -> Result<(), TaskError>,
    ) -> Result<Value, CloudError> {
        let token = required(body, "taskToken")?;
        call(token).map(|()| json!({})).map_err(|e| match e {
            TaskError::Unknown => error("InvalidToken", "Invalid Token: 'Invalid token'"),
            TaskError::Gone => error(
                "TaskTimedOut",
                "Task Timed Out: 'Provided task does not exist anymore'",
            ),
        })
    }

    fn tags(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let arn = required(body, "resourceArn")?;
        let change = |tags: &mut BTreeMap<String, String>| {
            match op {
                "TagResource" => tags.extend(tag_map(&body["tags"])),
                "UntagResource" => {
                    for k in body["tagKeys"].as_array().into_iter().flatten() {
                        tags.remove(k.as_str().unwrap_or_default());
                    }
                }
                _ => {}
            }
            tags.iter()
                .map(|(k, v)| json!({ "key": k, "value": v }))
                .collect::<Vec<_>>()
        };
        let listed = if let Some(mut m) = self.machines.get(&ctx.sandbox, arn) {
            let t = change(&mut m.tags);
            self.machines.put(&ctx.sandbox, arn, &m)?;
            t
        } else if let Some(mut a) = self.activities.get(&ctx.sandbox, arn) {
            let t = change(&mut a.tags);
            self.activities.put(&ctx.sandbox, arn, &a)?;
            t
        } else {
            return Err(error(
                "ResourceNotFound",
                format!("Resource Not Found: '{arn}'"),
            ));
        };
        Ok(match op {
            "ListTagsForResource" => json!({ "tags": listed }),
            _ => json!({}),
        })
    }
}
