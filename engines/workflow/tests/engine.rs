//! The engine with a toy dialect and runner, on a manual clock.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_engine_workflow::{
    Block, Dialect, Env, Handlers, Limits, Node, Program, Retry, StartRequest, Status, Step,
    TaskCtx, TaskError, TaskPoll, TaskRunner, Vars, WorkflowEngine, WorkflowError,
};
use mcle_sdk::{Host, SandboxId};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

struct Toy;

impl Dialect for Toy {
    fn eval(&self, e: &Value, env: &Env<'_>) -> Result<Value, WorkflowError> {
        Ok(match e.as_str() {
            Some("data") => env.data.clone(),
            _ => e.clone(),
        })
    }
    fn apply(&self, _: &Value, env: &Env<'_>, _: &mut Vars) -> Result<Value, WorkflowError> {
        Ok(env.result.unwrap_or(env.data).clone())
    }
    fn matches(&self, p: &Value, e: &WorkflowError) -> bool {
        p == &json!(e.error)
    }
    fn limit_error(&self, what: &str) -> WorkflowError {
        WorkflowError::fatal("Limit", what)
    }
    fn timeout_error(&self, _: bool) -> WorkflowError {
        WorkflowError::new("Timeout", "")
    }
}

/// `{"do": "fail"}` fails, `"await"` waits for its token, anything else echoes its input.
struct Echo;

#[async_trait::async_trait]
impl TaskRunner for Echo {
    async fn start(&self, _: &TaskCtx, task: &Value, input: Value) -> TaskPoll {
        match task["do"].as_str() {
            Some("fail") => TaskPoll::Done(Err(WorkflowError::new("Boom", "c"))),
            Some("await") => TaskPoll::Await { submitted: None },
            _ => TaskPoll::Done(Ok(input)),
        }
    }
    async fn poll(&self, _: &TaskCtx, _: &Value, state: Value) -> TaskPoll {
        TaskPoll::Done(Ok(state))
    }
}

fn host() -> Host {
    mcle_core::build_host(&mcle_core::CoreOptions {
        seed: 1,
        clock: "fixed:2030-01-01T00:00:00Z".into(),
        ..Default::default()
    })
    .unwrap()
}

fn engine(host: &Host) -> WorkflowEngine {
    WorkflowEngine::new(
        host,
        "toy",
        Arc::new(Toy),
        Arc::new(Echo),
        Limits::default(),
    )
}

fn program(steps: Vec<(&str, Node, Option<&str>)>) -> Program {
    let start = steps[0].0.to_string();
    let steps = steps
        .into_iter()
        .map(|(name, node, next)| {
            let step = Step {
                ty: "T".into(),
                node,
                next: next.map(str::to_string),
            };
            (name.to_string(), step)
        })
        .collect::<BTreeMap<_, _>>();
    Program {
        blocks: vec![Block { start, steps }],
        timeout_ms: None,
    }
}

fn task(kind: &str, retry: Vec<Retry>) -> Node {
    Node::Task {
        task: json!({ "do": kind }),
        input: json!("data"),
        output: Value::Null,
        timeout: None,
        heartbeat: None,
        handlers: Handlers {
            retry,
            catch: Vec::new(),
        },
    }
}

fn request(id: &str, program: Program) -> StartRequest {
    StartRequest {
        id: id.into(),
        name: id.into(),
        program,
        input: json!({ "n": 1 }),
        role: "r".into(),
        depth: 0,
        meta: Value::Null,
        record_history: true,
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

async fn done(e: &WorkflowEngine, sb: &SandboxId, id: &str) -> Status {
    e.wait(sb, id, Duration::from_secs(10))
        .await
        .unwrap()
        .status
}

fn hour_wait() -> Program {
    program(vec![
        (
            "W",
            Node::Wait {
                until: json!({ "ms": 3_600_000 }),
                output: Value::Null,
            },
            Some("T"),
        ),
        ("T", task("echo", Vec::new()), None),
    ])
}

#[tokio::test]
async fn advancing_the_clock_finishes_a_wait() {
    let host = host();
    let (e, sb) = (engine(&host), SandboxId::default());
    e.start(&sb, request("a", hour_wait())).unwrap();
    settle().await;
    assert_eq!(e.get(&sb, "a").unwrap().status, Status::Running);
    host.clock.advance(time::Duration::hours(1));
    assert_eq!(done(&e, &sb, "a").await, Status::Succeeded);
}

#[tokio::test]
async fn an_imported_state_resumes() {
    let (first, second) = (host(), host());
    let sb = SandboxId("s".into());
    let e = engine(&first);
    e.start(&sb, request("a", hour_wait())).unwrap();
    let snapshot = first.state.export();
    drop(e);

    let e = engine(&second);
    second.state.import(snapshot);
    second.clock.advance(time::Duration::hours(1));
    assert_eq!(done(&e, &sb, "a").await, Status::Succeeded);
    assert!(e.get(&SandboxId::default(), "a").is_none());
}

#[tokio::test]
async fn retries_wait_longer_each_time() {
    let host = host();
    let (e, sb) = (engine(&host), SandboxId::default());
    let retry = Retry {
        matches: json!("Boom"),
        max_attempts: 2,
        interval_ms: 1000,
        backoff: 4.0,
        max_delay_ms: None,
        jitter: false,
    };
    let p = program(vec![("T", task("fail", vec![retry]), None)]);
    e.start(&sb, request("a", p)).unwrap();
    for seconds in [1, 4] {
        settle().await;
        assert_eq!(e.get(&sb, "a").unwrap().status, Status::Running);
        host.clock.advance(time::Duration::seconds(seconds));
    }
    assert_eq!(done(&e, &sb, "a").await, Status::Failed);
    let x = e.get(&sb, "a").unwrap();
    let scheduled = e.history(&sb, &x);
    assert_eq!(
        scheduled
            .iter()
            .filter(|e| e.kind == "TaskScheduled")
            .count(),
        3
    );
}

#[tokio::test]
async fn a_loop_ends_at_the_history_limit() {
    let host = host();
    let (e, sb) = (engine(&host), SandboxId::default());
    let node = || Node::Assign {
        output: Value::Null,
    };
    let p = program(vec![("A", node(), Some("B")), ("B", node(), Some("A"))]);
    e.start(&sb, request("a", p)).unwrap();
    assert_eq!(done(&e, &sb, "a").await, Status::Failed);
    let x = e.get(&sb, "a").unwrap();
    assert_eq!(x.error.unwrap().cause, "events");
    assert!(x.events <= 25_010);
}

#[tokio::test]
async fn a_token_completes_its_task_once() {
    let host = host();
    let (e, sb) = (engine(&host), SandboxId::default());
    let p = program(vec![("T", task("await", Vec::new()), None)]);
    e.start(&sb, request("a", p)).unwrap();
    settle().await;
    let x = e.get(&sb, "a").unwrap();
    let history = e.history(&sb, &x);
    assert_eq!(history.last().unwrap().kind, "TaskStarted");
    // The runner never sees the token here; take it as a worker of a queued task would.
    let token = host.state.list("workflow-toy-token", &sb, "").remove(0).0;
    let other = SandboxId("other".into());
    assert_eq!(
        e.complete(&other, &token, Ok(json!(1))),
        Err(TaskError::Unknown)
    );
    e.complete(&sb, &token, Ok(json!(2))).unwrap();
    assert_eq!(done(&e, &sb, "a").await, Status::Succeeded);
    assert_eq!(e.get(&sb, "a").unwrap().output, json!(2));
    assert_eq!(e.complete(&sb, &token, Ok(json!(3))), Err(TaskError::Gone));
}
