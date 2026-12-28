#![forbid(unsafe_code)]
//! Workflow executions shared by every workflow facade (RFC 0012). A facade compiles its
//! definition language into a [`Program`] and supplies a [`Dialect`] (expressions) and a
//! [`TaskRunner`] (what a task does). The engine owns control flow, retries, timers, callbacks,
//! history and persistence.

mod engine;
mod model;

pub use engine::{
    Env, Event, ExecInfo, Execution, Limits, RedriveError, StartError, StartRequest, Status,
    TaskCtx, TaskError, WorkflowEngine,
};
pub use model::{
    too_deep, Block, Catch, Expr, Handlers, Node, Program, Retry, Step, Vars, WorkflowError,
    MAX_DEPTH,
};

use serde_json::Value;

/// The expression language of one definition language.
pub trait Dialect: Send + Sync + 'static {
    fn eval(&self, expr: &Expr, env: &Env<'_>) -> Result<Value, WorkflowError>;
    /// Evaluates a step's output: returns the data passed on, and may change `vars`.
    fn apply(&self, expr: &Expr, env: &Env<'_>, vars: &mut Vars) -> Result<Value, WorkflowError>;
    /// Whether a [`Retry`] or [`Catch`] predicate handles an error.
    fn matches(&self, predicate: &Value, error: &WorkflowError) -> bool;
    /// The error for data over [`Limits::payload`], or a resource limit of the engine.
    fn limit_error(&self, what: &str) -> WorkflowError;
    /// The error for a step or execution that ran out of time.
    fn timeout_error(&self, heartbeat: bool) -> WorkflowError;
}

pub enum TaskPoll {
    Done(Result<Value, WorkflowError>),
    /// Ask again after this long on the emulator's clock, with `state`.
    Again {
        after_ms: u64,
        state: Value,
    },
    /// Completed by [`WorkflowEngine::complete`] with the task's token. `submitted` is what
    /// the request that handed out the token returned.
    Await {
        submitted: Option<Value>,
    },
}

#[async_trait::async_trait]
pub trait TaskRunner: Send + Sync + 'static {
    async fn start(&self, x: &TaskCtx, task: &Value, input: Value) -> TaskPoll;
    async fn poll(&self, x: &TaskCtx, task: &Value, state: Value) -> TaskPoll;
}
