//! JSONata 2.x, written from the language documentation at docs.jsonata.org.
//!
//! Every evaluation is bounded in steps, time, recursion depth and memory.

mod datetime;
mod eval;
mod funcs;
mod numfmt;
mod parse;
mod regex;
mod value;

pub use eval::Evaluator;
pub use funcs::Builtin;
pub use parse::{Kind, Node};
pub use value::Val;

use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// The reference implementation's error code.
    pub code: &'static str,
    pub message: String,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub steps: u64,
    pub time: Duration,
    pub depth: usize,
    pub memory: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            steps: 5_000_000,
            time: Duration::from_secs(2),
            depth: 2_000,
            memory: 8_000_000,
        }
    }
}

/// Functions a host adds to the library.
#[derive(Clone, Copy, Default)]
pub struct Extensions(pub &'static [Builtin]);

/// Stack for one evaluation: recursion is bounded by `Limits::depth`, which needs more than a
/// worker thread has.
const STACK: usize = 64 << 20;

/// Runs `f` on a stack deep enough for the parser and evaluator.
pub fn on_deep_stack<T: Send>(f: impl FnOnce() -> T + Send) -> Result<T, Error> {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(s, f)
            .ok()
            .and_then(|t| t.join().ok())
            .ok_or_else(|| Error::new("U1001", "the expression could not be evaluated"))
    })
}

/// Parses an expression. The tree is not `Send`; use it on the thread that made it, inside
/// [`on_deep_stack`].
pub fn parse(source: &str) -> Result<Node, Error> {
    parse::parse(source)
}

/// What one evaluation is given besides the expression.
#[derive(Clone, Copy, Default)]
pub struct Request<'a> {
    /// The context value `$`; `None` is undefined.
    pub input: Option<&'a serde_json::Value>,
    pub bindings: &'a [(&'a str, &'a serde_json::Value)],
    pub now_ms: i64,
    /// Seeds `$random` and `$shuffle`, so a replay gives the same values.
    pub seed: u64,
    pub functions: Extensions,
    pub limits: Limits,
}

/// Parses and evaluates an expression. `Ok(None)` is JSONata's undefined.
pub fn evaluate(source: &str, request: Request<'_>) -> Result<Option<serde_json::Value>, Error> {
    on_deep_stack(move || {
        let expr = parse::parse(source)?;
        let input = match request.input {
            Some(v) => Val::from_json(v)?,
            None => Val::Undef,
        };
        let mut ev = Evaluator::new(request.limits, input.clone(), &expr);
        ev.now_ms = request.now_ms;
        ev.random = request.seed;
        ev.functions = request.functions;
        for (name, value) in request.bindings {
            ev.bind(name, Val::from_json(value)?);
        }
        let result = ev.evaluate(&expr, &input, 0)?;
        result.to_json()
    })?
}
