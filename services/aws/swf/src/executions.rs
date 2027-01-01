//! Executions, histories, visibility and tasks.

use crate::registry::child_policy;
use crate::state::{Execution, Type};
use crate::util::{duration, epoch, fault, invalid, name, object, opt, page, text, unknown, R};
use crate::world::{execution_of, push, workflow_type, NewExecution, World};
use crate::{config_for, decide, tags, Swf};
use mcle_sdk::RequestContext;
use serde_json::{json, Value};

const CLOSE_STATUSES: [&str; 6] = [
    "COMPLETED",
    "FAILED",
    "CANCELED",
    "TERMINATED",
    "CONTINUED_AS_NEW",
    "TIMED_OUT",
];

fn unknown_execution(id: &str, run: &str) -> mcle_sdk::CloudError {
    unknown(format!(
        "Unknown execution: WorkflowExecution=[workflowId={id}, runId={run}]"
    ))
}

fn info(e: &Execution) -> Value {
    object([
        ("execution", execution_of(e)),
        ("workflowType", workflow_type(e)),
        ("startTimestamp", epoch(e.start_ms)),
        ("closeTimestamp", json!(e.close_ms.map(epoch))),
        (
            "executionStatus",
            json!(if e.open() { "OPEN" } else { "CLOSED" }),
        ),
        ("closeStatus", json!(e.close_status)),
        (
            "parent",
            json!(e
                .parent
                .as_ref()
                .map(|p| json!({ "workflowId": p.workflow_id, "runId": p.run_id }))),
        ),
        ("tagList", json!(e.tags)),
        ("cancelRequested", json!(e.cancel_requested)),
    ])
}

/// `oldestDate` and `latestDate` of a time filter, in milliseconds.
fn window(filter: &Value) -> R<(i64, i64)> {
    let millis = |v: &Value| v.as_f64().map(|s| (s * 1000.0) as i64);
    let oldest = millis(&filter["oldestDate"]).ok_or_else(|| invalid("oldestDate is required"))?;
    let latest = millis(&filter["latestDate"]).unwrap_or(i64::MAX);
    if latest < oldest {
        return Err(invalid("latestDate is before oldestDate"));
    }
    Ok((oldest, latest))
}

/// The executions a list or count request selects, newest first.
fn select<'a>(world: &'a World, body: &Value, open: bool) -> R<Vec<&'a Execution>> {
    let (by_start, by_close) = (&body["startTimeFilter"], &body["closeTimeFilter"]);
    let (by_close_time, filter) = match (by_start.is_null(), by_close.is_null()) {
        (false, true) => (false, by_start),
        (true, false) if !open => (true, by_close),
        _ if open => return Err(invalid("startTimeFilter is required")),
        _ => {
            return Err(invalid(
                "exactly one of startTimeFilter and closeTimeFilter is required",
            ))
        }
    };
    let (oldest, latest) = window(filter)?;
    let filters = [
        "executionFilter",
        "typeFilter",
        "tagFilter",
        "closeStatusFilter",
    ];
    if filters.iter().filter(|f| !body[**f].is_null()).count() > 1 {
        return Err(invalid("only one of the filters can be given"));
    }
    let status = body["closeStatusFilter"]["status"].as_str();
    if !body["closeStatusFilter"].is_null()
        && (open || !status.is_some_and(|s| CLOSE_STATUSES.contains(&s)))
    {
        return Err(invalid("invalid closeStatusFilter"));
    }
    let id = body["executionFilter"]["workflowId"].as_str();
    let type_name = body["typeFilter"]["name"].as_str();
    let type_version = body["typeFilter"]["version"].as_str();
    let tag = body["tagFilter"]["tag"].as_str();
    let time = |e: &Execution| {
        if by_close_time {
            e.close_ms.unwrap_or_default()
        } else {
            e.start_ms
        }
    };
    let mut out: Vec<&Execution> = world
        .executions
        .values()
        .filter(|e| e.open() == open)
        .filter(|e| (oldest..=latest).contains(&time(e)))
        .filter(|e| id.is_none_or(|i| i == e.workflow_id))
        .filter(|e| type_name.is_none_or(|n| n == e.type_name))
        .filter(|e| type_version.is_none_or(|v| v == e.type_version))
        .filter(|e| tag.is_none_or(|t| e.tags.iter().any(|x| x == t)))
        .filter(|e| status.is_none_or(|s| e.close_status.as_deref() == Some(s)))
        .collect();
    out.sort_by(|a, b| (time(b), &b.run_id).cmp(&(time(a), &a.run_id)));
    if body["reverseOrder"] == true {
        out.reverse();
    }
    Ok(out)
}

fn event_page(body: &Value, events: &[Value]) -> R<Value> {
    let mut all = events.to_vec();
    if body["reverseOrder"] == true {
        all.reverse();
    }
    page(body, "events", all)
}

impl Swf {
    /// The executions of the domain a request names, with due timers and timeouts applied.
    pub(crate) fn world(&self, ctx: &RequestContext, body: &Value) -> R<World> {
        let domain = self.domain(ctx, body, "domain")?;
        Ok(self.load(ctx, &Self::key(ctx, &domain.name)))
    }

    pub(crate) fn load(&self, ctx: &RequestContext, key: &str) -> World {
        World::load(&self.host, &self.stores, &ctx.sandbox, key.to_string())
    }

    pub(crate) fn start_execution(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let domain = self.domain(ctx, body, "domain")?;
        if domain.deprecated {
            return Err(fault("DomainDeprecatedFault", domain.name));
        }
        let workflow_id = name(body, "workflowId")?;
        let type_name = name(&body["workflowType"], "name")?;
        let type_version = name(&body["workflowType"], "version")?;
        for key in ["executionStartToCloseTimeout", "taskStartToCloseTimeout"] {
            duration(body, key)?;
        }
        if !body["childPolicy"].is_null() {
            child_policy(&body["childPolicy"])?;
        }
        if !body["taskList"].is_null() {
            name(&body["taskList"], "name")?;
        }
        if !body["taskPriority"].is_null()
            && !body["taskPriority"]
                .as_str()
                .is_some_and(|p| p.parse::<i32>().is_ok())
        {
            return Err(invalid("taskPriority must be an integer string"));
        }
        let input = opt(body, "input", 32_768)?.map(str::to_string);
        opt(body, "lambdaRole", 1600)?;
        let tag_list = tags(&body["tagList"])?;
        let mut world = self.load(ctx, &Self::key(ctx, &domain.name));
        let t: Type = world
            .find_type("workflow", type_name, type_version)
            .ok_or_else(|| unknown(format!("Unknown type: {type_name} {type_version}")))?;
        if t.deprecated {
            return Err(fault(
                "TypeDeprecatedFault",
                format!("{type_name} {type_version}"),
            ));
        }
        let config = config_for(&t, body)
            .map_err(|missing| fault("DefaultUndefinedFault", missing.member()))?;
        if world.open_run(workflow_id).is_some() {
            return Err(fault(
                "WorkflowExecutionAlreadyStartedFault",
                format!("Already Started: {workflow_id}"),
            ));
        }
        let run_id = world.begin(NewExecution {
            workflow_id: workflow_id.to_string(),
            type_name: type_name.to_string(),
            type_version: type_version.to_string(),
            config,
            input,
            tags: tag_list,
            parent: None,
            continued_from: None,
        });
        world.save()?;
        Ok(json!({ "runId": run_id }))
    }

    /// The run a signal, cancel or terminate request names: the open one unless `runId` is
    /// given.
    fn open_target(world: &World, body: &Value) -> R<String> {
        let id = name(body, "workflowId")?;
        let run = opt(body, "runId", 64)?.filter(|r| !r.is_empty());
        world
            .executions
            .values()
            .find(|e| e.open() && e.workflow_id == id && run.is_none_or(|r| r == e.run_id))
            .map(|e| e.run_id.clone())
            .ok_or_else(|| unknown_execution(id, run.unwrap_or_default()))
    }

    pub(crate) fn signal(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let signal = text(body, "signalName", 256)?;
        let input = opt(body, "input", 32_768)?;
        let mut world = self.world(ctx, body)?;
        let run = Self::open_target(&world, body)?;
        if let Some(mut e) = world.take(&run) {
            let attributes = object([("signalName", json!(signal)), ("input", json!(input))]);
            push(&mut e, world.now, "WorkflowExecutionSignaled", attributes);
            world.wake(&mut e);
            world.check_history(&mut e);
            world.put(e);
        }
        world.save()?;
        Ok(Value::Null)
    }

    pub(crate) fn request_cancel(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let mut world = self.world(ctx, body)?;
        let run = Self::open_target(&world, body)?;
        if let Some(mut e) = world.take(&run) {
            e.cancel_requested = true;
            push(
                &mut e,
                world.now,
                "WorkflowExecutionCancelRequested",
                json!({}),
            );
            world.wake(&mut e);
            world.put(e);
        }
        world.save()?;
        Ok(Value::Null)
    }

    pub(crate) fn terminate(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let reason = opt(body, "reason", 256)?;
        let details = opt(body, "details", 32_768)?;
        let policy = match &body["childPolicy"] {
            Value::Null => None,
            v => Some(child_policy(v)?),
        };
        let mut world = self.world(ctx, body)?;
        let run = Self::open_target(&world, body)?;
        if let Some(mut e) = world.take(&run) {
            let policy = policy.map_or_else(|| e.config.child_policy.clone(), str::to_string);
            world.terminate(&mut e, "OPERATOR_INITIATED", reason, details, &policy);
            world.put(e);
        }
        world.save()?;
        Ok(Value::Null)
    }

    fn execution<'a>(world: &'a World, body: &Value) -> R<&'a Execution> {
        let id = text(&body["execution"], "workflowId", 256)?;
        let run = text(&body["execution"], "runId", 64)?;
        world
            .executions
            .get(run)
            .filter(|e| e.workflow_id == id)
            .ok_or_else(|| unknown_execution(id, run))
    }

    pub(crate) fn describe_execution(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let mut world = self.world(ctx, body)?;
        world.save()?;
        let e = Self::execution(&world, body)?;
        let configuration = object([
            ("taskStartToCloseTimeout", json!(e.config.task_timeout)),
            (
                "executionStartToCloseTimeout",
                json!(e.config.execution_timeout),
            ),
            ("taskList", json!({ "name": e.config.task_list })),
            ("taskPriority", json!(e.config.task_priority)),
            ("childPolicy", json!(e.config.child_policy)),
            ("lambdaRole", json!(e.config.lambda_role)),
        ]);
        Ok(object([
            ("executionInfo", info(e)),
            ("executionConfiguration", configuration),
            (
                "openCounts",
                json!({
                    "openActivityTasks": e.activities.len(),
                    "openDecisionTasks": usize::from(e.decision.is_some()),
                    "openTimers": e.timers.len(),
                    "openChildWorkflowExecutions": e.children.len(),
                    "openLambdaFunctions": 0,
                }),
            ),
            (
                "latestActivityTaskTimestamp",
                json!(e.latest_activity_ms.map(epoch)),
            ),
            ("latestExecutionContext", json!(e.context)),
        ]))
    }

    pub(crate) fn history(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let mut world = self.world(ctx, body)?;
        world.save()?;
        let e = Self::execution(&world, body)?;
        event_page(body, &e.events)
    }

    pub(crate) fn list_executions(
        &self,
        ctx: &RequestContext,
        body: &Value,
        open: bool,
    ) -> R<Value> {
        let mut world = self.world(ctx, body)?;
        world.save()?;
        let found = select(&world, body, open)?;
        page(
            body,
            "executionInfos",
            found.into_iter().map(info).collect(),
        )
    }

    pub(crate) fn count_executions(
        &self,
        ctx: &RequestContext,
        body: &Value,
        open: bool,
    ) -> R<Value> {
        let mut world = self.world(ctx, body)?;
        world.save()?;
        let count = select(&world, body, open)?.len();
        Ok(json!({ "count": count, "truncated": false }))
    }

    pub(crate) fn count_pending(
        &self,
        ctx: &RequestContext,
        body: &Value,
        decisions: bool,
    ) -> R<Value> {
        let list = name(&body["taskList"], "name")?;
        let mut world = self.world(ctx, body)?;
        world.save()?;
        let open = world.executions.values().filter(|e| e.open());
        let count = if decisions {
            open.filter_map(|e| e.decision.as_ref())
                .filter(|d| d.started.is_none() && d.task_list == list)
                .count()
        } else {
            open.flat_map(|e| e.activities.values())
                .filter(|a| a.started.is_none() && a.task_list == list)
                .count()
        };
        Ok(json!({ "count": count, "truncated": false }))
    }

    /// One attempt at handing out a decision task. `None` if the list has none.
    pub(crate) fn decision_task(&self, ctx: &RequestContext, body: &Value) -> R<Option<Value>> {
        let list = name(&body["taskList"], "name")?;
        let identity = opt(body, "identity", 256)?;
        let mut world = self.world(ctx, body)?;
        let taken = world.take_decision_task(list, identity);
        world.save()?;
        let Some(run) = taken else { return Ok(None) };
        let Some(e) = world.executions.get(&run) else {
            return Ok(None);
        };
        let started = e.decision.as_ref().and_then(|d| d.started.as_ref());
        let Some(started) = started else {
            return Ok(None);
        };
        Ok(Some(Self::decision_page(
            e,
            body,
            started.event_id,
            &started.token,
            0,
        )?))
    }

    /// The history of a decision task from `offset`, as its poll answers it.
    fn decision_page(
        e: &Execution,
        body: &Value,
        started: i64,
        token: &str,
        offset: usize,
    ) -> R<Value> {
        let from = if body["startAtPreviousStartedEvent"] == true {
            (e.previous_started.max(1) - 1) as usize
        } else {
            0
        };
        let to = (started as usize).min(e.events.len());
        let mut request = body.clone();
        request["nextPageToken"] = json!(offset.to_string());
        let mut out = event_page(&request, &e.events[from.min(to)..to])?;
        if let Some(next) = out["nextPageToken"].as_str() {
            out["nextPageToken"] = json!(format!("{token}/{started}/{next}"));
        }
        out["taskToken"] = json!(token);
        out["startedEventId"] = json!(started);
        out["workflowExecution"] = execution_of(e);
        out["workflowType"] = workflow_type(e);
        out["previousStartedEventId"] = json!(e.previous_started);
        Ok(out)
    }

    /// A later page of a decision task's history.
    pub(crate) fn next_decision_page(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let bad = || invalid("invalid nextPageToken");
        let token = body["nextPageToken"].as_str().ok_or_else(bad)?;
        let parts: Vec<&str> = token.split('/').collect();
        let &[domain, run, nonce, started, offset] = parts.as_slice() else {
            return Err(bad());
        };
        let started: i64 = started.parse().map_err(|_| bad())?;
        let offset: usize = offset.parse().map_err(|_| bad())?;
        let world = self.world(ctx, body)?;
        let e = world
            .executions
            .get(run)
            .filter(|_| body["domain"] == domain)
            .ok_or_else(bad)?;
        let task = format!("{domain}/{run}/{nonce}");
        Self::decision_page(e, body, started, &task, offset)
    }

    pub(crate) fn activity_task(&self, ctx: &RequestContext, body: &Value) -> R<Option<Value>> {
        let list = name(&body["taskList"], "name")?;
        let identity = opt(body, "identity", 256)?;
        let mut world = self.world(ctx, body)?;
        let taken = world.take_activity_task(list, identity);
        world.save()?;
        let Some((run, id)) = taken else {
            return Ok(None);
        };
        let Some((e, a)) = world
            .executions
            .get(&run)
            .and_then(|e| Some((e, e.activities.get(&id)?)))
        else {
            return Ok(None);
        };
        let Some(started) = &a.started else {
            return Ok(None);
        };
        Ok(Some(object([
            ("taskToken", json!(started.token)),
            ("activityId", json!(id)),
            ("startedEventId", json!(started.event_id)),
            ("workflowExecution", execution_of(e)),
            (
                "activityType",
                json!({ "name": a.type_name, "version": a.type_version }),
            ),
            ("input", json!(a.input)),
        ])))
    }

    /// The domain and run a task token names.
    fn token_world(&self, ctx: &RequestContext, body: &Value) -> R<(World, String, String)> {
        let token = text(body, "taskToken", 1024)?;
        let parts: Vec<&str> = token.split('/').collect();
        let &[domain, run, _] = parts.as_slice() else {
            return Err(unknown("Unknown task token"));
        };
        let world = self.load(ctx, &Self::key(ctx, domain));
        Ok((world, run.to_string(), token.to_string()))
    }

    pub(crate) fn complete_decision(&self, ctx: &RequestContext, body: &Value) -> R<Value> {
        let (mut world, run, token) = self.token_world(ctx, body)?;
        decide::complete(&mut world, &run, &token, body)?;
        world.save()?;
        Ok(Value::Null)
    }

    /// The four calls a worker makes about the activity task it holds.
    pub(crate) fn activity_response(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> R<Value> {
        let result = opt(body, "result", 32_768)?;
        let reason = opt(body, "reason", 256)?;
        let details = opt(
            body,
            "details",
            if op == "RecordActivityTaskHeartbeat" {
                2048
            } else {
                32_768
            },
        )?;
        let (mut world, run, token) = self.token_world(ctx, body)?;
        // Timeouts may have ended the task; that is kept whatever the answer.
        world.save()?;
        let gone = || unknown("Unknown activity task");
        let mut e = world.take(&run).ok_or_else(gone)?;
        let id = e
            .activities
            .iter()
            .find(|(_, a)| a.started.as_ref().is_some_and(|s| s.token == token))
            .map(|(id, _)| id.clone())
            .ok_or_else(gone)?;
        let now = world.now;
        if op == "RecordActivityTaskHeartbeat" {
            let mut cancel = false;
            if let Some(a) = e.activities.get_mut(&id) {
                if let Some(d) = details {
                    a.details = Some(d.to_string());
                }
                let next = crate::util::after(now, a.heartbeat.as_deref());
                if let Some(s) = &mut a.started {
                    s.heartbeat_deadline = next;
                }
                cancel = a.cancel_requested_id.is_some();
            }
            world.put(e);
            world.save()?;
            return Ok(json!({ "cancelRequested": cancel }));
        }
        let a = e.activities.remove(&id).ok_or_else(gone)?;
        let started = a.started.as_ref().map(|s| s.event_id);
        let (kind, attributes) = match op {
            "RespondActivityTaskCompleted" => {
                ("ActivityTaskCompleted", object([("result", json!(result))]))
            }
            "RespondActivityTaskFailed" => (
                "ActivityTaskFailed",
                object([("reason", json!(reason)), ("details", json!(details))]),
            ),
            _ => (
                "ActivityTaskCanceled",
                object([
                    ("details", json!(details)),
                    ("latestCancelRequestedEventId", json!(a.cancel_requested_id)),
                ]),
            ),
        };
        let mut attributes = attributes;
        attributes["scheduledEventId"] = json!(a.scheduled_id);
        attributes["startedEventId"] = json!(started);
        push(&mut e, now, kind, attributes);
        world.wake(&mut e);
        world.check_history(&mut e);
        world.put(e);
        world.save()?;
        Ok(Value::Null)
    }
}
