//! The engine's events as `GetExecutionHistory` shows them.

use mcle_engine_workflow::{Event, Execution};
use serde_json::{json, Map, Value};

fn text(v: &Value) -> Value {
    Value::String(v.to_string())
}

pub fn seconds(ms: i64) -> Value {
    json!(ms as f64 / 1000.0)
}

/// The event type and the name of its details member.
fn details(
    x: &Execution,
    e: &Event,
    include: bool,
    map_run: Option<&Value>,
) -> (String, Option<(String, Value)>) {
    let d = &e.data;
    let task = &d["task"];
    let family = task["family"].as_str().unwrap_or_default();
    let mut o = Map::new();
    let mut set = |k: &str, v: Value| {
        if !v.is_null() {
            o.insert(k.to_string(), v);
        }
    };
    let data = |o: &Value| if include { text(o) } else { Value::Null };
    let exact = json!({ "truncated": false });
    let named = |ty: &str, member: &str| (ty.to_string(), Some(member.to_string()));
    let (ty, member) = match e.kind.as_str() {
        "ExecutionStarted" => {
            set("input", data(&d["input"]));
            set("inputDetails", exact);
            set("roleArn", json!(x.info.role));
            named("ExecutionStarted", "executionStarted")
        }
        "StateEntered" => {
            set("name", json!(e.step));
            set("input", data(&d["input"]));
            set("inputDetails", exact);
            (format!("{}StateEntered", e.ty), Some("stateEntered".into()))
        }
        "StateExited" => {
            set("name", json!(e.step));
            set("output", data(&d["output"]));
            set("outputDetails", exact);
            (format!("{}StateExited", e.ty), Some("stateExited".into()))
        }
        "ExecutionSucceeded" => {
            set("output", data(&d["output"]));
            set("outputDetails", exact);
            named("ExecutionSucceeded", "executionSucceeded")
        }
        "ExecutionFailed" | "ExecutionTimedOut" | "ExecutionAborted" => {
            set("error", d["error"].clone());
            set("cause", d["cause"].clone());
            let member = format!("e{}", &e.kind[1..]);
            (e.kind.clone(), Some(member))
        }
        "BranchesStarted" => {
            if e.ty == "Map" {
                set("length", d["count"].clone());
                named("MapStateStarted", "mapStateStarted")
            } else {
                ("ParallelStateStarted".into(), None)
            }
        }
        "BranchesSucceeded" => (format!("{}StateSucceeded", e.ty), None),
        "BranchesFailed" => (format!("{}StateFailed", e.ty), None),
        "IterationStarted" | "IterationSucceeded" | "IterationFailed" => {
            set("name", d["map"].clone());
            set("index", d["index"].clone());
            let what = e.kind.trim_start_matches("Iteration");
            (
                format!("MapIteration{what}"),
                Some(format!("mapIteration{what}")),
            )
        }
        // A distributed Map's task is shown as its Map Run.
        "TaskScheduled" if family == "map" => ("MapStateStarted".to_string(), None),
        "TaskStarted" if family == "map" => {
            set("mapRunArn", map_run.cloned().unwrap_or_default());
            named("MapRunStarted", "mapRunStarted")
        }
        "TaskSucceeded" if family == "map" => ("MapRunSucceeded".to_string(), None),
        "TaskFailed" if family == "map" => {
            set("error", d["error"].clone());
            set("cause", d["cause"].clone());
            named("MapRunFailed", "mapRunFailed")
        }
        "ExecutionRedriven" => {
            set("redriveCount", d["redriveCount"].clone());
            named("ExecutionRedriven", "executionRedriven")
        }
        // Task events are named after what kind of task it is.
        kind => {
            let what = kind.trim_start_matches("Task");
            let (prefix, lower) = match family {
                "lambda" => ("LambdaFunction", "lambdaFunction"),
                "activity" => ("Activity", "activity"),
                _ => ("Task", "task"),
            };
            if family == "service" {
                set("resourceType", task["resourceType"].clone());
                set("resource", task["action"].clone());
            }
            match what {
                "Scheduled" => {
                    let seconds = |v: &Value| v.as_u64().map(|ms| ms / 1000);
                    set("timeoutInSeconds", json!(seconds(&d["timeout_ms"])));
                    if family != "lambda" {
                        set("heartbeatInSeconds", json!(seconds(&d["heartbeat_ms"])));
                    }
                    if family == "service" {
                        let region = x.info.id.split(':').nth(3).unwrap_or_default();
                        set("region", json!(region));
                        set("parameters", data(&d["input"]));
                    } else {
                        set("resource", task["resource"].clone());
                        set("input", data(&d["input"]));
                        set("inputDetails", exact);
                    }
                }
                "Started" => set("workerName", d["workerName"].clone()),
                "Submitted" | "Succeeded" => {
                    set("output", data(&d["output"]));
                    set("outputDetails", exact);
                }
                _ => {
                    set("error", d["error"].clone());
                    set("cause", d["cause"].clone());
                }
            }
            // A direct function ARN has no details on its Started event.
            let member =
                (!(what == "Started" && family == "lambda")).then(|| format!("{lower}{what}"));
            (format!("{prefix}{what}"), member)
        }
    };
    let details = member.map(|m| (format!("{m}EventDetails"), Value::Object(o)));
    (ty, details)
}

pub fn render(x: &Execution, events: &[Event], include: bool) -> Vec<Value> {
    // The Map Run of each scheduled Map task, by the event that follows it.
    let runs: std::collections::HashMap<u64, Value> = events
        .iter()
        .filter(|e| e.kind == "TaskScheduled" && e.data["task"]["family"] == "map")
        .map(|e| {
            let run = e.data["input"]["run"].as_str().unwrap_or_default();
            let sm = x.info.meta["stateMachineArn"].as_str().unwrap_or_default();
            let label = e.data["task"]["label"].as_str().unwrap_or_default();
            (e.id, json!(crate::map::run_arn(sm, label, run)))
        })
        .collect();
    events
        .iter()
        .map(|e| {
            let (ty, details) = details(x, e, include, runs.get(&e.previous));
            let mut o = json!({
                "timestamp": seconds(e.ms),
                "type": ty,
                "id": e.id,
                "previousEventId": e.previous,
            });
            if let Some((k, v)) = details {
                o[k] = v;
            }
            o
        })
        .collect()
}
