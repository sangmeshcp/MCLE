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
    on_deep_stack(move || evaluate_here(source, request))?
}

/// [`evaluate`] for a caller already inside [`on_deep_stack`].
pub fn evaluate_here(
    source: &str,
    request: Request<'_>,
) -> Result<Option<serde_json::Value>, Error> {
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
    if result.is_func() {
        return Err(Error::new("D3001", "the result is a function, not a value"));
    }
    result.to_json()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::time::Instant;

    fn run(source: &str) -> Result<Option<serde_json::Value>, Error> {
        evaluate(source, Request::default())
    }

    fn code(source: &str) -> &'static str {
        run(source).map_or_else(|e| e.code, |_| "none")
    }

    /// Expressions built to exhaust time, stack or memory end with an error.
    #[test]
    fn hostile_expressions_are_stopped() {
        let start = Instant::now();
        for source in [
            "($f := function(){$f()}; $f())",
            "($f := function($n){1 + $f($n)}; $f(1))",
            "$count([1..9999999])",
            "$reduce([1..100000], function($a,$b){{'a': $a}}, 1)",
            "$reduce([1..100], function($a,$b){{'a': $a, 'b': $a}}, 1)",
            "($f := function($g, $n){$n = 0 ? $g : $f($g ~> $sum, $n - 1)}; $f($sum, 100000))",
            "($f := function($g, $n){$n = 0 ? $g : $f($substring(?, $g), $n - 1)}; $f(1, 100000))",
            "$reduce([1..60], function($a,$b){$a & $a}, 'x')",
            "($s := $pad('', 1000000, 'x'); $map([1..100000], function(){$length($s)}))",
        ] {
            assert_eq!(code(source), "U1001", "{source}");
        }
        assert_eq!(code(&"(".repeat(10_000)), "U1001");
        assert_eq!(code(&format!("1{}", "+1".repeat(30_000))), "U1001");
        assert!(start.elapsed().as_secs() < 60);
    }

    #[test]
    fn backtracking_patterns_are_linear() {
        let found = run("$contains($pad('', 5000, 'a') & '!', /^(a+)+$/)").unwrap();
        assert_eq!(found, Some(serde_json::json!(false)));
    }

    /// Odd input to the parsers of pictures and patterns gives a value or an error, not a panic.
    #[test]
    fn odd_pictures_do_not_panic() {
        for source in [
            "$formatNumber(1, ',.0')",
            "$formatNumber(0/0, '0.0e0')",
            "$formatNumber(1/0, '0')",
            "$formatBase(0/0, 2)",
            "$fromMillis(1, '[Y]', '-9223372036854775808')",
            "$fromMillis(1e300)",
            "$toMillis('9999999999999999 1', '[d] [H]')",
            "$toMillis('é', '[Y]')",
            "$contains('a{2', /a{2/)",
            "$split('héllo', /l*é/)",
            "$substring('héllo', -1e300, 1e300)",
            "$formatInteger(1e60, 'Ww')",
            "$parseInteger('trillion', 'w')",
        ] {
            let _ = run(source);
        }
    }

    #[test]
    fn a_seed_and_a_clock_repeat_the_result() {
        let request = Request {
            now_ms: 86_400_000,
            seed: 7,
            ..Request::default()
        };
        let source = "[$now(), $millis(), $random(), $shuffle([1,2,3,4])]";
        let first = evaluate(source, request).unwrap();
        assert_eq!(first, evaluate(source, request).unwrap());
        assert_eq!(first.unwrap()[0], "1970-01-02T00:00:00.000Z");
    }
}
