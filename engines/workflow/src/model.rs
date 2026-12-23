//! The neutral workflow graph a dialect compiles its definitions into.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// An expression only the dialect that compiled it can read.
pub type Expr = Value;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Program {
    /// Block 0 is the entry point.
    pub blocks: Vec<Block>,
    /// The whole-execution timeout.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Steps run one after another. A `next` that names no step of the block is looked up in the
/// enclosing blocks, which leaves this one (loop `break`, a jump out of `try`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Block {
    pub start: String,
    pub steps: BTreeMap<String, Step>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    /// The dialect's name for the step's type, for history.
    pub ty: String,
    pub node: Node,
    /// `None` ends the block.
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Retry {
    pub matches: Value,
    pub max_attempts: u32,
    pub interval_ms: u64,
    pub backoff: f64,
    #[serde(default)]
    pub max_delay_ms: Option<u64>,
    #[serde(default)]
    pub jitter: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Catch {
    pub matches: Value,
    pub output: Expr,
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Handlers {
    #[serde(default)]
    pub retry: Vec<Retry>,
    #[serde(default)]
    pub catch: Vec<Catch>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Node {
    Task {
        /// Opaque to the engine; the dialect's [`TaskRunner`](crate::TaskRunner) reads it.
        task: Value,
        input: Expr,
        output: Expr,
        #[serde(default)]
        timeout: Option<Expr>,
        #[serde(default)]
        heartbeat: Option<Expr>,
        handlers: Handlers,
    },
    /// Transforms the step's data and variables.
    Assign { output: Expr },
    /// The first branch whose condition is true names the next step; else `default`, else
    /// `no_match` is the error.
    Choice {
        branches: Vec<(Expr, Option<String>, Expr)>,
        #[serde(default)]
        default: Option<(Option<String>, Expr)>,
        no_match: Option<String>,
    },
    /// `until` evaluates to `{"ms": n}` or `{"at_ms": epoch milliseconds}`.
    Wait { until: Expr, output: Expr },
    Parallel {
        input: Expr,
        branches: Vec<usize>,
        output: Expr,
        handlers: Handlers,
        #[serde(default)]
        shared: Vec<String>,
        /// Evaluates to the number of branches that may run at once; 0 means all.
        #[serde(default)]
        concurrency: Expr,
    },
    Map {
        input: Expr,
        items: Expr,
        /// Evaluated per item (`Env::item`) to the item's input.
        selector: Expr,
        body: usize,
        concurrency: Expr,
        output: Expr,
        handlers: Handlers,
        #[serde(default)]
        shared: Vec<String>,
    },
    /// Runs a block in its own variable scope; `args` evaluates to the initial variables.
    Call {
        block: usize,
        args: Expr,
        output: Expr,
        handlers: Handlers,
    },
    /// Runs a block sharing this scope's variables, so errors inside can be handled.
    Try { block: usize, handlers: Handlers },
    /// Ends the current block successfully.
    Succeed { output: Expr },
    /// `error` evaluates to `{"error": .., "cause": .., "value": ..}`.
    Fail { error: Expr },
    /// Leaves the innermost [`Node::Call`] (or the execution) with a value.
    Return { value: Expr },
}

impl Node {
    pub(crate) fn handlers(&self) -> Option<&Handlers> {
        match self {
            Node::Task { handlers, .. }
            | Node::Parallel { handlers, .. }
            | Node::Map { handlers, .. }
            | Node::Call { handlers, .. }
            | Node::Try { handlers, .. } => Some(handlers),
            _ => None,
        }
    }
}

/// An error raised by a step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowError {
    pub error: String,
    pub cause: String,
    /// The raised value, for dialects whose errors are data.
    #[serde(default)]
    pub value: Value,
    /// An error no retry or catch may handle.
    #[serde(default)]
    pub fatal: bool,
}

impl WorkflowError {
    pub fn new(error: impl Into<String>, cause: impl Into<String>) -> Self {
        WorkflowError {
            error: error.into(),
            cause: cause.into(),
            ..Default::default()
        }
    }
    pub fn fatal(error: impl Into<String>, cause: impl Into<String>) -> Self {
        WorkflowError {
            fatal: true,
            ..Self::new(error, cause)
        }
    }
}

pub type Vars = Map<String, Value>;

/// How deeply a value an execution holds may nest. Values are serialised, compared and dropped
/// recursively, and a state export must stay under the 128 levels an import reads.
pub const MAX_DEPTH: usize = 100;

/// Whether `v` nests deeper than [`MAX_DEPTH`], found without recursion.
pub fn too_deep(v: &Value) -> bool {
    let mut open = vec![(v, 1)];
    while let Some((v, depth)) = open.pop() {
        if depth > MAX_DEPTH && (v.is_array() || v.is_object()) {
            return true;
        }
        match v {
            Value::Array(a) => open.extend(a.iter().map(|v| (v, depth + 1))),
            Value::Object(o) => open.extend(o.values().map(|v| (v, depth + 1))),
            _ => {}
        }
    }
    false
}
