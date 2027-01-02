//! `RespondDecisionTaskCompleted`: the decisions and the events they write.

use crate::state::{Activity, Child, Execution, Parent, Timer};
use crate::util::{
    after, check_name, duration, fault, invalid, name, object, opt, text, unknown, R,
};
use crate::world::{push, workflow_type, World, MAX_OPEN};
use crate::{config_for, tags};
use serde_json::{json, Value};

const DECISIONS: [(&str, &str); 13] = [
    ("ScheduleActivityTask", "scheduleActivityTask"),
    ("RequestCancelActivityTask", "requestCancelActivityTask"),
    ("CompleteWorkflowExecution", "completeWorkflowExecution"),
    ("FailWorkflowExecution", "failWorkflowExecution"),
    ("CancelWorkflowExecution", "cancelWorkflowExecution"),
    (
        "ContinueAsNewWorkflowExecution",
        "continueAsNewWorkflowExecution",
    ),
    ("RecordMarker", "recordMarker"),
    ("StartTimer", "startTimer"),
    ("CancelTimer", "cancelTimer"),
    (
        "SignalExternalWorkflowExecution",
        "signalExternalWorkflowExecution",
    ),
    (
        "RequestCancelExternalWorkflowExecution",
        "requestCancelExternalWorkflowExecution",
    ),
    ("StartChildWorkflowExecution", "startChildWorkflowExecution"),
    ("ScheduleLambdaFunction", "scheduleLambdaFunction"),
];

fn closes(kind: &str) -> bool {
    matches!(
        kind,
        "CompleteWorkflowExecution"
            | "FailWorkflowExecution"
            | "CancelWorkflowExecution"
            | "ContinueAsNewWorkflowExecution"
    )
}

/// Refuses the whole list before any of it is applied.
fn validate(decisions: &[Value]) -> R<Vec<(&'static str, Value)>> {
    let mut out = Vec::new();
    for (i, d) in decisions.iter().enumerate() {
        let kind = d["decisionType"].as_str().unwrap_or_default();
        let (kind, member) = DECISIONS
            .iter()
            .find(|(k, _)| *k == kind)
            .ok_or_else(|| invalid(format!("unknown decisionType {kind:?}")))?;
        let a = d[format!("{member}DecisionAttributes")].clone();
        match *kind {
            "ScheduleActivityTask" => {
                name(&a["activityType"], "name")?;
                name(&a["activityType"], "version")?;
                name(&a, "activityId")?;
                for key in [
                    "scheduleToStartTimeout",
                    "scheduleToCloseTimeout",
                    "startToCloseTimeout",
                    "heartbeatTimeout",
                ] {
                    duration(&a, key)?;
                }
                opt(&a, "input", 32_768)?;
                opt(&a, "control", 32_768)?;
            }
            "RequestCancelActivityTask" => {
                name(&a, "activityId")?;
            }
            "CompleteWorkflowExecution" => {
                opt(&a, "result", 32_768)?;
            }
            "FailWorkflowExecution" => {
                opt(&a, "reason", 256)?;
                opt(&a, "details", 32_768)?;
            }
            "CancelWorkflowExecution" => {
                opt(&a, "details", 32_768)?;
            }
            "ContinueAsNewWorkflowExecution" => {
                opt(&a, "input", 32_768)?;
                duration(&a, "executionStartToCloseTimeout")?;
                duration(&a, "taskStartToCloseTimeout")?;
                tags(&a["tagList"])?;
            }
            "RecordMarker" => {
                text(&a, "markerName", 256)?;
                opt(&a, "details", 32_768)?;
            }
            "StartTimer" => {
                name(&a, "timerId")?;
                let fire = duration(&a, "startToFireTimeout")?;
                if fire.is_none_or(|s| s == "NONE") {
                    return Err(invalid("startToFireTimeout must be a number of seconds"));
                }
                opt(&a, "control", 32_768)?;
            }
            "CancelTimer" => {
                name(&a, "timerId")?;
            }
            "SignalExternalWorkflowExecution" => {
                name(&a, "workflowId")?;
                text(&a, "signalName", 256)?;
                opt(&a, "input", 32_768)?;
            }
            "RequestCancelExternalWorkflowExecution" => {
                name(&a, "workflowId")?;
            }
            "StartChildWorkflowExecution" => {
                name(&a["workflowType"], "name")?;
                name(&a["workflowType"], "version")?;
                name(&a, "workflowId")?;
                duration(&a, "executionStartToCloseTimeout")?;
                duration(&a, "taskStartToCloseTimeout")?;
                if let Some(t) = a["taskList"]["name"].as_str() {
                    check_name("taskList", t)?;
                }
                opt(&a, "input", 32_768)?;
                tags(&a["tagList"])?;
            }
            _ => {
                return Err(fault(
                    "OperationNotPermittedFault",
                    "MCLE: SWF Lambda tasks are not supported; no function would be invoked",
                ))
            }
        }
        if closes(kind) && i + 1 != decisions.len() {
            return Err(invalid("Close must be last decision in list"));
        }
        out.push((*kind, a));
    }
    Ok(out)
}

pub fn complete(world: &mut World, run: &str, token: &str, body: &Value) -> R<()> {
    let decisions = match &body["decisions"] {
        Value::Null => Vec::new(),
        Value::Array(a) => a.clone(),
        _ => return Err(invalid("decisions must be a list")),
    };
    let context = opt(body, "executionContext", 32_768)?.map(str::to_string);
    let sticky = match body["taskList"]["name"].as_str() {
        Some(list) => {
            check_name("taskList", list)?;
            let timeout = duration(body, "taskListScheduleToStartTimeout")?;
            Some((list.to_string(), timeout))
        }
        None => None,
    };
    let decisions = validate(&decisions)?;
    let stale = || unknown("Unknown decision task");
    let mut e = world.take(run).ok_or_else(stale)?;
    let current = e
        .decision
        .as_ref()
        .and_then(|d| Some((d, d.started.as_ref()?)))
        .filter(|(_, s)| s.token == token)
        .map(|(d, s)| (d.scheduled_id, s.event_id));
    let Some((scheduled_id, started_id)) = current else {
        world.put(e);
        return Err(stale());
    };
    let unhandled = e.need_decision;
    e.need_decision = false;
    let attributes = object([
        ("executionContext", json!(context)),
        ("scheduledEventId", json!(scheduled_id)),
        ("startedEventId", json!(started_id)),
        (
            "taskList",
            json!(sticky.as_ref().map(|s| json!({ "name": s.0 }))),
        ),
        (
            "taskListScheduleToStartTimeout",
            json!(sticky.as_ref().and_then(|s| s.1.clone())),
        ),
    ]);
    let completed = push(&mut e, world.now, "DecisionTaskCompleted", attributes);
    e.previous_started = started_id;
    e.sticky = sticky;
    if context.is_some() {
        e.context = context;
    }
    for (kind, a) in &decisions {
        if !e.open() {
            break;
        }
        if unhandled && closes(kind) {
            push(
                &mut e,
                world.now,
                &format!("{kind}Failed"),
                json!({ "cause": "UNHANDLED_DECISION", "decisionTaskCompletedEventId": completed }),
            );
            e.need_decision = true;
            continue;
        }
        apply(world, &mut e, kind, a, completed);
    }
    // The placeholder kept `wake` from writing events between the decisions.
    e.decision = None;
    if e.open() && (unhandled || e.need_decision) {
        e.need_decision = false;
        world.wake(&mut e);
    }
    world.check_history(&mut e);
    world.put(e);
    Ok(())
}

fn apply(world: &mut World, e: &mut Execution, kind: &str, a: &Value, completed: i64) {
    let now = world.now;
    let done = json!(completed);
    match kind {
        "CompleteWorkflowExecution" => {
            let attributes = object([
                ("result", a["result"].clone()),
                ("decisionTaskCompletedEventId", done),
            ]);
            push(e, now, "WorkflowExecutionCompleted", attributes);
            world.close(e, "COMPLETED", None);
        }
        "FailWorkflowExecution" => {
            let attributes = object([
                ("reason", a["reason"].clone()),
                ("details", a["details"].clone()),
                ("decisionTaskCompletedEventId", done),
            ]);
            push(e, now, "WorkflowExecutionFailed", attributes);
            world.close(e, "FAILED", None);
        }
        "CancelWorkflowExecution" => {
            let attributes = object([
                ("details", a["details"].clone()),
                ("decisionTaskCompletedEventId", done),
            ]);
            push(e, now, "WorkflowExecutionCanceled", attributes);
            world.close(e, "CANCELED", None);
        }
        "ContinueAsNewWorkflowExecution" => continue_as_new(world, e, a, completed),
        "RecordMarker" => {
            let attributes = object([
                ("markerName", a["markerName"].clone()),
                ("details", a["details"].clone()),
                ("decisionTaskCompletedEventId", done),
            ]);
            push(e, now, "MarkerRecorded", attributes);
        }
        "StartTimer" => start_timer(world, e, a, completed),
        "CancelTimer" => {
            let id = a["timerId"].as_str().unwrap_or_default();
            match e.timers.remove(id) {
                Some(t) => {
                    push(
                        e,
                        now,
                        "TimerCanceled",
                        json!({ "timerId": id, "startedEventId": t.started_id,
                                "decisionTaskCompletedEventId": completed }),
                    );
                }
                None => {
                    push(
                        e,
                        now,
                        "CancelTimerFailed",
                        json!({ "timerId": id, "cause": "TIMER_ID_UNKNOWN",
                                "decisionTaskCompletedEventId": completed }),
                    );
                    e.need_decision = true;
                }
            }
        }
        "ScheduleActivityTask" => schedule_activity(world, e, a, completed),
        "RequestCancelActivityTask" => cancel_activity(world, e, a, completed),
        "SignalExternalWorkflowExecution" => signal_external(world, e, a, completed),
        "RequestCancelExternalWorkflowExecution" => cancel_external(world, e, a, completed),
        "StartChildWorkflowExecution" => start_child(world, e, a, completed),
        _ => {}
    }
}

fn start_timer(world: &World, e: &mut Execution, a: &Value, completed: i64) {
    let now = world.now;
    let id = a["timerId"].as_str().unwrap_or_default().to_string();
    let cause = if e.timers.contains_key(&id) {
        Some("TIMER_ID_ALREADY_IN_USE")
    } else if e.timers.len() >= MAX_OPEN {
        Some("OPEN_TIMERS_LIMIT_EXCEEDED")
    } else {
        None
    };
    if let Some(cause) = cause {
        push(
            e,
            now,
            "StartTimerFailed",
            json!({ "timerId": id, "cause": cause, "decisionTaskCompletedEventId": completed }),
        );
        e.need_decision = true;
        return;
    }
    let attributes = object([
        ("timerId", json!(id)),
        ("control", a["control"].clone()),
        ("startToFireTimeout", a["startToFireTimeout"].clone()),
        ("decisionTaskCompletedEventId", json!(completed)),
    ]);
    let started_id = push(e, now, "TimerStarted", attributes);
    let fire_ms = after(now, a["startToFireTimeout"].as_str()).unwrap_or(i64::MAX);
    e.timers.insert(
        id,
        Timer {
            started_id,
            fire_ms,
        },
    );
}

fn schedule_activity(world: &World, e: &mut Execution, a: &Value, completed: i64) {
    let now = world.now;
    let id = a["activityId"].as_str().unwrap_or_default().to_string();
    let type_name = a["activityType"]["name"].as_str().unwrap_or_default();
    let type_version = a["activityType"]["version"].as_str().unwrap_or_default();
    let found = world.find_type("activity", type_name, type_version);
    let resolved = (|| {
        let t = found.ok_or("ACTIVITY_TYPE_DOES_NOT_EXIST")?;
        if t.deprecated {
            return Err("ACTIVITY_TYPE_DEPRECATED");
        }
        if e.activities.contains_key(&id) {
            return Err("ACTIVITY_ID_ALREADY_IN_USE");
        }
        if e.activities.len() >= MAX_OPEN {
            return Err("OPEN_ACTIVITIES_LIMIT_EXCEEDED");
        }
        let pick = |sent: &str, default: &str| {
            a[sent]
                .as_str()
                .map(str::to_string)
                .or_else(|| t.default_str(default))
        };
        let list = a["taskList"]["name"]
            .as_str()
            .map(str::to_string)
            .or_else(|| {
                t.defaults
                    .get("TaskList")
                    .and_then(|l| l["name"].as_str())
                    .map(str::to_string)
            })
            .ok_or("DEFAULT_TASK_LIST_UNDEFINED")?;
        Ok((
            list,
            pick("scheduleToStartTimeout", "TaskScheduleToStartTimeout")
                .ok_or("DEFAULT_SCHEDULE_TO_START_TIMEOUT_UNDEFINED")?,
            pick("scheduleToCloseTimeout", "TaskScheduleToCloseTimeout")
                .ok_or("DEFAULT_SCHEDULE_TO_CLOSE_TIMEOUT_UNDEFINED")?,
            pick("startToCloseTimeout", "TaskStartToCloseTimeout")
                .ok_or("DEFAULT_START_TO_CLOSE_TIMEOUT_UNDEFINED")?,
            pick("heartbeatTimeout", "TaskHeartbeatTimeout")
                .ok_or("DEFAULT_HEARTBEAT_TIMEOUT_UNDEFINED")?,
            pick("taskPriority", "TaskPriority"),
        ))
    })();
    let (task_list, to_start, to_close, run, heartbeat, priority) = match resolved {
        Ok(r) => r,
        Err(cause) => {
            push(
                e,
                now,
                "ScheduleActivityTaskFailed",
                json!({ "activityType": a["activityType"], "activityId": id, "cause": cause,
                        "decisionTaskCompletedEventId": completed }),
            );
            e.need_decision = true;
            return;
        }
    };
    let attributes = object([
        ("activityType", a["activityType"].clone()),
        ("activityId", json!(id)),
        ("input", a["input"].clone()),
        ("control", a["control"].clone()),
        ("scheduleToStartTimeout", json!(to_start)),
        ("scheduleToCloseTimeout", json!(to_close)),
        ("startToCloseTimeout", json!(run)),
        ("heartbeatTimeout", json!(heartbeat)),
        ("taskList", json!({ "name": task_list })),
        ("taskPriority", json!(priority)),
        ("decisionTaskCompletedEventId", json!(completed)),
    ]);
    let scheduled_id = push(e, now, "ActivityTaskScheduled", attributes);
    e.latest_activity_ms = Some(now);
    e.activities.insert(
        id,
        Activity {
            scheduled_id,
            scheduled_ms: now,
            type_name: type_name.to_string(),
            type_version: type_version.to_string(),
            task_list,
            priority,
            input: a["input"].as_str().map(str::to_string),
            schedule_to_start_deadline: after(now, Some(&to_start)),
            schedule_to_close_deadline: after(now, Some(&to_close)),
            start_to_close: Some(run),
            heartbeat: Some(heartbeat),
            started: None,
            cancel_requested_id: None,
            details: None,
        },
    );
}

fn cancel_activity(world: &World, e: &mut Execution, a: &Value, completed: i64) {
    let now = world.now;
    let id = a["activityId"].as_str().unwrap_or_default();
    if !e.activities.contains_key(id) {
        push(
            e,
            now,
            "RequestCancelActivityTaskFailed",
            json!({ "activityId": id, "cause": "ACTIVITY_ID_UNKNOWN",
                    "decisionTaskCompletedEventId": completed }),
        );
        e.need_decision = true;
        return;
    }
    let requested = push(
        e,
        now,
        "ActivityTaskCancelRequested",
        json!({ "activityId": id, "decisionTaskCompletedEventId": completed }),
    );
    let Some(activity) = e.activities.get_mut(id) else {
        return;
    };
    activity.cancel_requested_id = Some(requested);
    // A task no worker has taken is cancelled at once.
    if activity.started.is_none() {
        let scheduled = activity.scheduled_id;
        e.activities.remove(id);
        push(
            e,
            now,
            "ActivityTaskCanceled",
            json!({ "scheduledEventId": scheduled, "startedEventId": 0,
                    "latestCancelRequestedEventId": requested }),
        );
        e.need_decision = true;
    }
}

/// The open execution a decision names, which may be the deciding one.
fn target(world: &World, e: &Execution, a: &Value) -> Option<String> {
    let id = a["workflowId"].as_str().unwrap_or_default();
    let run = a["runId"].as_str().filter(|r| !r.is_empty());
    if e.workflow_id == id && run.is_none_or(|r| r == e.run_id) {
        return Some(e.run_id.clone());
    }
    world
        .executions
        .values()
        .find(|t| t.open() && t.workflow_id == id && run.is_none_or(|r| r == t.run_id))
        .map(|t| t.run_id.clone())
}

fn signal_external(world: &mut World, e: &mut Execution, a: &Value, completed: i64) {
    let now = world.now;
    let attributes = object([
        ("workflowId", a["workflowId"].clone()),
        ("runId", a["runId"].clone()),
        ("signalName", a["signalName"].clone()),
        ("input", a["input"].clone()),
        ("control", a["control"].clone()),
        ("decisionTaskCompletedEventId", json!(completed)),
    ]);
    let initiated = push(
        e,
        now,
        "SignalExternalWorkflowExecutionInitiated",
        attributes,
    );
    e.need_decision = true;
    let Some(run) = target(world, e, a) else {
        let attributes = object([
            ("workflowId", a["workflowId"].clone()),
            ("runId", a["runId"].clone()),
            ("cause", json!("UNKNOWN_EXTERNAL_WORKFLOW_EXECUTION")),
            ("initiatedEventId", json!(initiated)),
            ("decisionTaskCompletedEventId", json!(completed)),
            ("control", a["control"].clone()),
        ]);
        push(e, now, "SignalExternalWorkflowExecutionFailed", attributes);
        return;
    };
    let signal = object([
        ("signalName", a["signalName"].clone()),
        ("input", a["input"].clone()),
        (
            "externalWorkflowExecution",
            json!({ "workflowId": e.workflow_id, "runId": e.run_id }),
        ),
        ("externalInitiatedEventId", json!(initiated)),
    ]);
    if run == e.run_id {
        push(e, now, "WorkflowExecutionSignaled", signal);
    } else if let Some(mut t) = world.take(&run) {
        push(&mut t, now, "WorkflowExecutionSignaled", signal);
        world.wake(&mut t);
        world.put(t);
    }
    push(
        e,
        now,
        "ExternalWorkflowExecutionSignaled",
        json!({ "workflowExecution": { "workflowId": a["workflowId"], "runId": run },
                "initiatedEventId": initiated }),
    );
}

fn cancel_external(world: &mut World, e: &mut Execution, a: &Value, completed: i64) {
    let now = world.now;
    let attributes = object([
        ("workflowId", a["workflowId"].clone()),
        ("runId", a["runId"].clone()),
        ("control", a["control"].clone()),
        ("decisionTaskCompletedEventId", json!(completed)),
    ]);
    let initiated = push(
        e,
        now,
        "RequestCancelExternalWorkflowExecutionInitiated",
        attributes,
    );
    e.need_decision = true;
    let Some(run) = target(world, e, a) else {
        let attributes = object([
            ("workflowId", a["workflowId"].clone()),
            ("runId", a["runId"].clone()),
            ("cause", json!("UNKNOWN_EXTERNAL_WORKFLOW_EXECUTION")),
            ("initiatedEventId", json!(initiated)),
            ("decisionTaskCompletedEventId", json!(completed)),
            ("control", a["control"].clone()),
        ]);
        push(
            e,
            now,
            "RequestCancelExternalWorkflowExecutionFailed",
            attributes,
        );
        return;
    };
    let request = json!({
        "externalWorkflowExecution": { "workflowId": e.workflow_id, "runId": e.run_id },
        "externalInitiatedEventId": initiated,
    });
    if run == e.run_id {
        e.cancel_requested = true;
        push(e, now, "WorkflowExecutionCancelRequested", request);
    } else if let Some(mut t) = world.take(&run) {
        t.cancel_requested = true;
        push(&mut t, now, "WorkflowExecutionCancelRequested", request);
        world.wake(&mut t);
        world.put(t);
    }
    push(
        e,
        now,
        "ExternalWorkflowExecutionCancelRequested",
        json!({ "workflowExecution": { "workflowId": a["workflowId"], "runId": run },
                "initiatedEventId": initiated }),
    );
}

fn start_child(world: &mut World, e: &mut Execution, a: &Value, completed: i64) {
    let now = world.now;
    let workflow_id = a["workflowId"].as_str().unwrap_or_default().to_string();
    let type_name = a["workflowType"]["name"].as_str().unwrap_or_default();
    let type_version = a["workflowType"]["version"].as_str().unwrap_or_default();
    let found = world.find_type("workflow", type_name, type_version);
    let resolved = match found {
        None => Err("WORKFLOW_TYPE_DOES_NOT_EXIST"),
        Some(t) if t.deprecated => Err("WORKFLOW_TYPE_DEPRECATED"),
        Some(t) => config_for(&t, a).map_err(|missing| missing.cause()),
    };
    let resolved = resolved.and_then(|config| {
        if world.open_run(&workflow_id).is_some() || workflow_id == e.workflow_id {
            Err("WORKFLOW_ALREADY_RUNNING")
        } else if e.children.len() >= MAX_OPEN {
            Err("OPEN_CHILDREN_LIMIT_EXCEEDED")
        } else {
            Ok(config)
        }
    });
    let mut attributes = object([
        ("workflowId", json!(workflow_id)),
        ("workflowType", a["workflowType"].clone()),
        ("control", a["control"].clone()),
        ("input", a["input"].clone()),
        ("tagList", a["tagList"].clone()),
        ("decisionTaskCompletedEventId", json!(completed)),
    ]);
    if let Ok(c) = &resolved {
        attributes["executionStartToCloseTimeout"] = json!(c.execution_timeout);
        attributes["taskStartToCloseTimeout"] = json!(c.task_timeout);
        attributes["taskList"] = json!({ "name": c.task_list });
        attributes["childPolicy"] = json!(c.child_policy);
        if let Some(p) = &c.task_priority {
            attributes["taskPriority"] = json!(p);
        }
        if let Some(r) = &c.lambda_role {
            attributes["lambdaRole"] = json!(r);
        }
    }
    let initiated = push(e, now, "StartChildWorkflowExecutionInitiated", attributes);
    e.need_decision = true;
    let config = match resolved {
        Ok(c) => c,
        Err(cause) => {
            let attributes = object([
                ("workflowType", a["workflowType"].clone()),
                ("cause", json!(cause)),
                ("workflowId", json!(workflow_id)),
                ("initiatedEventId", json!(initiated)),
                ("decisionTaskCompletedEventId", json!(completed)),
                ("control", a["control"].clone()),
            ]);
            push(e, now, "StartChildWorkflowExecutionFailed", attributes);
            return;
        }
    };
    // The started event is written first: the child needs its id.
    let started_id = e.events.len() as i64 + 1;
    let run_id = world.begin(crate::world::NewExecution {
        workflow_id: workflow_id.clone(),
        type_name: type_name.to_string(),
        type_version: type_version.to_string(),
        config,
        input: a["input"].as_str().map(str::to_string),
        tags: tags(&a["tagList"]).unwrap_or_default(),
        parent: Some(Parent {
            workflow_id: e.workflow_id.clone(),
            run_id: e.run_id.clone(),
            initiated_id: initiated,
            started_id,
        }),
        continued_from: None,
    });
    push(
        e,
        now,
        "ChildWorkflowExecutionStarted",
        json!({ "workflowExecution": { "workflowId": workflow_id, "runId": run_id },
                "workflowType": a["workflowType"], "initiatedEventId": initiated }),
    );
    e.children.insert(
        initiated,
        Child {
            workflow_id,
            run_id,
            started_id,
        },
    );
}

fn continue_as_new(world: &mut World, e: &mut Execution, a: &Value, completed: i64) {
    let now = world.now;
    let version = a["workflowTypeVersion"]
        .as_str()
        .unwrap_or(&e.type_version)
        .to_string();
    let resolved = match world.find_type("workflow", &e.type_name, &version) {
        None => Err("WORKFLOW_TYPE_DOES_NOT_EXIST"),
        Some(t) if t.deprecated => Err("WORKFLOW_TYPE_DEPRECATED"),
        Some(t) => config_for(&t, a).map_err(|missing| missing.cause()),
    };
    let config = match resolved {
        Ok(c) => c,
        Err(cause) => {
            push(
                e,
                now,
                "ContinueAsNewWorkflowExecutionFailed",
                json!({ "cause": cause, "decisionTaskCompletedEventId": completed }),
            );
            e.need_decision = true;
            return;
        }
    };
    let tag_list = tags(&a["tagList"]).unwrap_or_default();
    let input = a["input"].as_str().map(str::to_string);
    let run_id = world.begin(crate::world::NewExecution {
        workflow_id: e.workflow_id.clone(),
        type_name: e.type_name.clone(),
        type_version: version.clone(),
        config: config.clone(),
        input: input.clone(),
        tags: tag_list.clone(),
        parent: e.parent.clone(),
        continued_from: Some(e.run_id.clone()),
    });
    let mut kept = workflow_type(e);
    kept["version"] = json!(version);
    let attributes = object([
        ("input", json!(input)),
        ("decisionTaskCompletedEventId", json!(completed)),
        ("newExecutionRunId", json!(run_id)),
        (
            "executionStartToCloseTimeout",
            json!(config.execution_timeout),
        ),
        ("taskList", json!({ "name": config.task_list })),
        ("taskPriority", json!(config.task_priority)),
        ("taskStartToCloseTimeout", json!(config.task_timeout)),
        ("childPolicy", json!(config.child_policy)),
        ("tagList", json!(tag_list)),
        ("workflowType", kept),
        ("lambdaRole", json!(config.lambda_role)),
    ]);
    push(e, now, "WorkflowExecutionContinuedAsNew", attributes);
    // A parent goes on waiting, for the new run.
    if let Some(link) = &e.parent {
        if let Some(mut p) = world.take(&link.run_id) {
            if let Some(child) = p.children.get_mut(&link.initiated_id) {
                child.run_id = run_id;
            }
            world.put(p);
        }
    }
    // Open children go on; their results are reported to no one.
    world.close(e, "CONTINUED_AS_NEW", None);
}
