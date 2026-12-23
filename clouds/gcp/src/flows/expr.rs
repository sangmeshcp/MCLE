//! The `${…}` expression language and the standard-library functions expressions may call.

use base64::Engine as _;
use mcle_engine_workflow::{Env, Vars, WorkflowError};
use serde_json::{json, Map, Number, Value};

/// Google's limit on the length of one expression. It also bounds how deep a parsed
/// expression, which is evaluated and dropped recursively, can be.
const MAX_EXPRESSION: usize = 400;

/// How deep evaluation may recurse; a chain of binary operators is walked in a loop instead.
const MAX_HEIGHT: usize = 64;

/// The longest string or list a function builds.
const MAX_SIZE: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Ex {
    Lit(Value),
    Var(String),
    Member(Box<Ex>, String),
    Index(Box<Ex>, Box<Ex>),
    Call(String, Vec<Ex>),
    List(Vec<Ex>),
    Map(Vec<(Ex, Ex)>),
    Not(Box<Ex>),
    Neg(Box<Ex>),
    Binary(&'static str, Box<Ex>, Box<Ex>),
}

/// Every function an expression may call.
pub const FUNCTIONS: &[&str] = &[
    "default",
    "if",
    "len",
    "int",
    "double",
    "string",
    "bool",
    "keys",
    "type",
    "text.split",
    "text.to_upper",
    "text.to_lower",
    "text.substring",
    "text.replace_all",
    "text.url_encode",
    "text.url_decode",
    "text.url_encode_plus",
    "text.encode",
    "text.decode",
    "list.concat",
    "list.prepend",
    "map.get",
    "map.delete",
    "map.merge",
    "map.merge_nested",
    "json.decode",
    "json.encode",
    "json.encode_to_string",
    "base64.encode",
    "base64.decode",
    "math.abs",
    "math.max",
    "math.min",
    "math.floor",
    "uuid.generate",
    "sys.now",
    "sys.get_env",
    "time.format",
    "time.parse",
];

pub fn error(tag: &str, message: impl Into<String>) -> WorkflowError {
    let message = message.into();
    WorkflowError {
        value: json!({ "message": message, "tags": [tag] }),
        ..WorkflowError::new(tag, message)
    }
}

fn type_error(message: impl Into<String>) -> WorkflowError {
    error("TypeError", message)
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Name(String),
    Value(Value),
    Op(&'static str),
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    const OPS: [&str; 19] = [
        "==", "!=", "<=", ">=", "//", "<", ">", "+", "-", "*", "/", "%", "(", ")", "[", "]", "{",
        "}", ",",
    ];
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let word: String = c[start..i].iter().collect();
            out.push(match word.as_str() {
                "true" | "True" => Tok::Value(json!(true)),
                "false" | "False" => Tok::Value(json!(false)),
                "null" | "None" => Tok::Value(Value::Null),
                _ => Tok::Name(word),
            });
        } else if ch.is_ascii_digit() {
            let start = i;
            while i < c.len()
                && (c[i].is_ascii_alphanumeric()
                    || c[i] == '.'
                    || (matches!(c[i], '+' | '-') && matches!(c[i - 1], 'e' | 'E')))
            {
                i += 1;
            }
            let text: String = c[start..i].iter().collect();
            let n: Number =
                serde_json::from_str(&text).map_err(|_| format!("bad number {text}"))?;
            out.push(Tok::Value(Value::Number(n)));
        } else if ch == '"' || ch == '\'' {
            i += 1;
            let mut text = String::new();
            loop {
                let Some(&n) = c.get(i) else {
                    return Err("unterminated string".into());
                };
                i += 1;
                if n == ch {
                    break;
                }
                if n == '\\' {
                    let e = *c.get(i).ok_or("unterminated string")?;
                    i += 1;
                    text.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        e => e,
                    });
                } else {
                    text.push(n);
                }
            }
            out.push(Tok::Value(Value::String(text)));
        } else if ch == '.' {
            out.push(Tok::Op("."));
            i += 1;
        } else if ch == ':' {
            out.push(Tok::Op(":"));
            i += 1;
        } else {
            let rest: String = c[i..c.len().min(i + 2)].iter().collect();
            let op = OPS
                .iter()
                .find(|o| rest.starts_with(**o))
                .ok_or_else(|| format!("unexpected character {ch:?}"))?;
            out.push(Tok::Op(op));
            i += op.len();
        }
    }
    Ok(out)
}

struct Parser {
    t: Vec<Tok>,
    i: usize,
    depth: u8,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn op(&mut self, op: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Op(o)) if *o == op);
        self.i += usize::from(hit);
        hit
    }
    fn word(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Name(n)) if n == w);
        self.i += usize::from(hit);
        hit
    }
    fn expect(&mut self, op: &str) -> Result<(), String> {
        if self.op(op) {
            Ok(())
        } else {
            Err(format!("expected {op:?}"))
        }
    }

    fn expr(&mut self) -> Result<Ex, String> {
        self.depth += 1;
        if self.depth > 40 {
            return Err("the expression is nested too deeply".into());
        }
        let e = self.binary(0);
        self.depth -= 1;
        e
    }

    fn binary(&mut self, level: usize) -> Result<Ex, String> {
        const LEVELS: [&[&str]; 5] = [
            &["or"],
            &["and"],
            &["==", "!=", "<=", ">=", "<", ">", "in"],
            &["+", "-"],
            &["*", "//", "/", "%"],
        ];
        let Some(ops) = LEVELS.get(level) else {
            return self.unary();
        };
        // `not` binds looser than comparisons.
        if level == 2 && self.word("not") {
            self.depth += 1;
            if self.depth > 40 {
                return Err("the expression is nested too deeply".into());
            }
            let e = self.binary(level);
            self.depth -= 1;
            return Ok(Ex::Not(Box::new(e?)));
        }
        let mut left = self.binary(level + 1)?;
        let mut terms = 0;
        loop {
            let found = ops
                .iter()
                .find(|o| match o.chars().all(char::is_alphabetic) {
                    true => self.word(o),
                    false => self.op(o),
                });
            let found = match found {
                Some(o) => Some(*o),
                None if level == 2
                    && matches!(self.peek(), Some(Tok::Name(n)) if n == "not")
                    && matches!(self.t.get(self.i + 1), Some(Tok::Name(n)) if n == "in") =>
                {
                    self.i += 2;
                    Some("not in")
                }
                None => None,
            };
            let Some(op) = found else { return Ok(left) };
            terms += 1;
            if terms > 200 {
                return Err("the expression is too long".into());
            }
            left = Ex::Binary(op, Box::new(left), Box::new(self.binary(level + 1)?));
        }
    }

    fn unary(&mut self) -> Result<Ex, String> {
        if self.op("-") {
            self.depth += 1;
            if self.depth > 40 {
                return Err("the expression is nested too deeply".into());
            }
            let e = self.unary();
            self.depth -= 1;
            return Ok(Ex::Neg(Box::new(e?)));
        }
        self.postfix()
    }

    fn list(&mut self, end: &str) -> Result<Vec<Ex>, String> {
        let mut out = Vec::new();
        loop {
            if self.op(end) {
                return Ok(out);
            }
            out.push(self.expr()?);
            if !self.op(",") {
                self.expect(end)?;
                return Ok(out);
            }
        }
    }

    fn postfix(&mut self) -> Result<Ex, String> {
        let token = self.peek().cloned().ok_or("unexpected end of expression")?;
        self.i += 1;
        let mut e = match token {
            Tok::Value(v) => Ex::Lit(v),
            Tok::Name(n) => Ex::Var(n),
            Tok::Op("(") => {
                let e = self.expr()?;
                self.expect(")")?;
                e
            }
            Tok::Op("[") => Ex::List(self.list("]")?),
            Tok::Op("{") => {
                let mut pairs = Vec::new();
                while !self.op("}") {
                    let k = self.expr()?;
                    self.expect(":")?;
                    pairs.push((k, self.expr()?));
                    if !self.op(",") {
                        self.expect("}")?;
                        break;
                    }
                }
                Ex::Map(pairs)
            }
            Tok::Op(o) => return Err(format!("unexpected {o:?}")),
        };
        for n in 0.. {
            if n > 100 {
                return Err("the expression is too long".into());
            }
            if self.op(".") {
                let Some(Tok::Name(n)) = self.peek().cloned() else {
                    return Err("expected a name after '.'".into());
                };
                self.i += 1;
                e = Ex::Member(Box::new(e), n);
            } else if self.op("[") {
                let k = self.expr()?;
                self.expect("]")?;
                e = Ex::Index(Box::new(e), Box::new(k));
            } else if self.op("(") {
                let name = dotted(&e).ok_or("only functions can be called")?;
                if !FUNCTIONS.contains(&name.as_str()) {
                    return Err(format!("MCLE: the function {name} is not supported"));
                }
                e = Ex::Call(name, self.list(")")?);
            } else {
                break;
            }
        }
        Ok(e)
    }
}

fn dotted(e: &Ex) -> Option<String> {
    match e {
        Ex::Var(n) => Some(n.clone()),
        Ex::Member(base, n) => Some(format!("{}.{n}", dotted(base)?)),
        _ => None,
    }
}

pub fn parse(source: &str) -> Result<Ex, String> {
    if source.chars().nth(MAX_EXPRESSION).is_some() {
        return Err(format!(
            "the expression is longer than {MAX_EXPRESSION} characters"
        ));
    }
    let mut p = Parser {
        t: lex(source)?,
        i: 0,
        depth: 0,
    };
    let e = p.expr()?;
    if p.i != p.t.len() {
        return Err(format!("unexpected text in ${{{source}}}"));
    }
    if too_high(&e) {
        return Err("the expression is nested too deeply".into());
    }
    Ok(e)
}

/// Whether evaluating `e` would recurse deeper than [`MAX_HEIGHT`], found without recursion.
fn too_high(e: &Ex) -> bool {
    let mut open = vec![(e, 1)];
    while let Some((e, height)) = open.pop() {
        if height > MAX_HEIGHT {
            return true;
        }
        let below = height + 1;
        match e {
            Ex::Lit(_) | Ex::Var(_) => {}
            Ex::Member(a, _) | Ex::Not(a) | Ex::Neg(a) => open.push((a, below)),
            Ex::Index(a, b) => open.extend([(a.as_ref(), below), (b.as_ref(), below)]),
            Ex::Call(_, items) | Ex::List(items) => {
                open.extend(items.iter().map(|i| (i, below)));
            }
            Ex::Map(pairs) => {
                open.extend(pairs.iter().flat_map(|(k, v)| [(k, below), (v, below)]));
            }
            // The left operand continues the chain.
            Ex::Binary(_, a, b) => {
                let left = match a.as_ref() {
                    Ex::Binary(..) => height,
                    _ => below,
                };
                open.extend([(a.as_ref(), left), (b.as_ref(), below)]);
            }
        }
    }
    false
}

/// The expression inside a `${…}` string.
pub fn inner(s: &str) -> Option<&str> {
    s.strip_prefix("${")?.strip_suffix('}')
}

/// Parses every `${…}` in a value.
pub fn check(v: &Value) -> Result<(), String> {
    match v {
        Value::String(s) => match inner(s) {
            Some(e) => parse(e).map(|_| ()),
            None => Ok(()),
        },
        Value::Array(a) => a.iter().try_for_each(check),
        Value::Object(o) => o.values().try_for_each(check),
        _ => Ok(()),
    }
}

/// What an evaluation reads.
pub struct Scope<'a, 'e> {
    pub env: &'a Env<'e>,
    pub vars: &'a Vars,
    pub calls: std::cell::Cell<u32>,
}

fn int_of(v: &Value) -> Option<i64> {
    v.as_i64()
}

fn float(v: f64) -> Result<Value, WorkflowError> {
    Number::from_f64(v)
        .map(Value::Number)
        .ok_or_else(|| error("ValueError", "the result is not a finite number"))
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "double",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "list",
        Value::Object(_) => "map",
    }
}

fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

fn bounded(len: usize) -> Result<(), WorkflowError> {
    if len > MAX_SIZE {
        return Err(error("ResourceLimitError", "the result is too large"));
    }
    Ok(())
}

fn binary(op: &str, a: Value, b: Value) -> Result<Value, WorkflowError> {
    let mismatch = || {
        type_error(format!(
            "unsupported operand types for {op}: {} and {}",
            kind(&a),
            kind(&b)
        ))
    };
    let numbers = || Some((a.as_f64()?, b.as_f64()?));
    let ints = || Some((int_of(&a)?, int_of(&b)?));
    let overflow = || error("ValueError", "integer overflow");
    let zero = || error("ZeroDivisionError", "division by zero");
    Ok(match op {
        "==" => json!(equal(&a, &b)),
        "!=" => json!(!equal(&a, &b)),
        "<" | ">" | "<=" | ">=" => {
            let order = match (&a, &b) {
                (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
                _ => numbers().and_then(|(x, y)| x.partial_cmp(&y)),
            }
            .ok_or_else(mismatch)?;
            json!(match op {
                "<" => order.is_lt(),
                ">" => order.is_gt(),
                "<=" => order.is_le(),
                _ => order.is_ge(),
            })
        }
        "in" | "not in" => {
            let found = match &b {
                Value::Array(items) => items.iter().any(|i| equal(i, &a)),
                Value::Object(o) => a.as_str().is_some_and(|k| o.contains_key(k)),
                Value::String(s) => a.as_str().is_some_and(|k| s.contains(k)),
                _ => return Err(mismatch()),
            };
            json!(found == (op == "in"))
        }
        "+" => match (&a, &b) {
            (Value::String(x), Value::String(y)) => {
                bounded(x.len() + y.len())?;
                Value::String(format!("{x}{y}"))
            }
            _ => match ints() {
                Some((x, y)) => json!(x.checked_add(y).ok_or_else(overflow)?),
                None => {
                    let (x, y) = numbers().ok_or_else(mismatch)?;
                    float(x + y)?
                }
            },
        },
        "-" | "*" => match ints() {
            Some((x, y)) => json!(if op == "-" {
                x.checked_sub(y)
            } else {
                x.checked_mul(y)
            }
            .ok_or_else(overflow)?),
            None => {
                let (x, y) = numbers().ok_or_else(mismatch)?;
                float(if op == "-" { x - y } else { x * y })?
            }
        },
        "/" => {
            let (x, y) = numbers().ok_or_else(mismatch)?;
            if y == 0.0 {
                return Err(zero());
            }
            float(x / y)?
        }
        "//" | "%" => match ints() {
            Some((x, y)) => {
                if y == 0 {
                    return Err(zero());
                }
                // Floor division, so the remainder takes the divisor's sign.
                let (q, r) = (x.checked_div(y), x.checked_rem(y));
                let (mut q, mut r) = q.zip(r).ok_or_else(overflow)?;
                if r != 0 && (r < 0) != (y < 0) {
                    q -= 1;
                    r += y;
                }
                json!(if op == "%" { r } else { q })
            }
            None => {
                let (x, y) = numbers().ok_or_else(mismatch)?;
                if y == 0.0 {
                    return Err(zero());
                }
                let q = (x / y).floor();
                float(if op == "%" { x - q * y } else { q })?
            }
        },
        _ => return Err(mismatch()),
    })
}

fn text_of(v: &Value) -> Result<String, WorkflowError> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(_) | Value::Bool(_) => Ok(v.to_string()),
        _ => Err(type_error(format!("cannot convert {} to string", kind(v)))),
    }
}

fn merge(into: &mut Map<String, Value>, from: &Map<String, Value>, nested: bool) {
    for (k, v) in from {
        match (into.get_mut(k), v) {
            (Some(Value::Object(a)), Value::Object(b)) if nested => merge(a, b, true),
            _ => {
                into.insert(k.clone(), v.clone());
            }
        }
    }
}

fn rfc3339(seconds: f64) -> Result<String, WorkflowError> {
    time::OffsetDateTime::from_unix_timestamp_nanos((seconds * 1e9) as i128)
        .ok()
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .ok_or_else(|| error("ValueError", "the time is out of range"))
}

impl Scope<'_, '_> {
    pub fn new<'a, 'e>(env: &'a Env<'e>, vars: &'a Vars) -> Scope<'a, 'e> {
        Scope {
            env,
            vars,
            calls: std::cell::Cell::new(0),
        }
    }

    /// Evaluates every `${…}` in a value.
    pub fn value(&self, v: &Value) -> Result<Value, WorkflowError> {
        Ok(match v {
            Value::String(s) => match inner(s) {
                Some(e) => self.eval(&parse(e).map_err(|m| error("SyntaxError", m))?)?,
                None => v.clone(),
            },
            Value::Array(a) => {
                Value::Array(a.iter().map(|v| self.value(v)).collect::<Result<_, _>>()?)
            }
            Value::Object(o) => {
                let mut out = Map::new();
                for (k, v) in o {
                    out.insert(k.clone(), self.value(v)?);
                }
                Value::Object(out)
            }
            v => v.clone(),
        })
    }

    pub fn eval(&self, e: &Ex) -> Result<Value, WorkflowError> {
        Ok(match e {
            Ex::Lit(v) => v.clone(),
            Ex::Var(n) => self
                .vars
                .get(n)
                .cloned()
                .ok_or_else(|| error("KeyError", format!("variable '{n}' is not defined")))?,
            Ex::Member(base, n) => {
                let base = self.eval(base)?;
                match &base {
                    Value::Object(o) => o
                        .get(n)
                        .cloned()
                        .ok_or_else(|| error("KeyError", format!("key '{n}' was not found")))?,
                    v => return Err(type_error(format!("cannot read '{n}' of {}", kind(v)))),
                }
            }
            Ex::Index(base, key) => {
                let (base, key) = (self.eval(base)?, self.eval(key)?);
                match (&base, &key) {
                    (Value::Object(o), Value::String(k)) => o
                        .get(k)
                        .cloned()
                        .ok_or_else(|| error("KeyError", format!("key '{k}' was not found")))?,
                    (Value::Array(a), Value::Number(_)) => int_of(&key)
                        .and_then(|i| usize::try_from(i).ok())
                        .and_then(|i| a.get(i))
                        .cloned()
                        .ok_or_else(|| error("IndexError", "list index out of range"))?,
                    (b, k) => {
                        return Err(type_error(format!(
                            "cannot index {} with {}",
                            kind(b),
                            kind(k)
                        )))
                    }
                }
            }
            Ex::List(items) => Value::Array(
                items
                    .iter()
                    .map(|i| self.eval(i))
                    .collect::<Result<_, _>>()?,
            ),
            Ex::Map(pairs) => {
                let mut out = Map::new();
                for (k, v) in pairs {
                    let k = text_of(&self.eval(k)?)?;
                    out.insert(k, self.eval(v)?);
                }
                Value::Object(out)
            }
            Ex::Not(e) => match self.eval(e)? {
                Value::Bool(b) => json!(!b),
                v => {
                    return Err(type_error(format!(
                        "'not' needs a boolean, not {}",
                        kind(&v)
                    )))
                }
            },
            Ex::Neg(e) => binary("-", json!(0), self.eval(e)?)?,
            Ex::Binary(..) => self.chain(e)?,
            Ex::Call(name, args) => {
                let args = args
                    .iter()
                    .map(|a| self.eval(a))
                    .collect::<Result<Vec<_>, _>>()?;
                self.call(name, &args)?
            }
        })
    }

    /// A chain of binary operators, folded from its leftmost operand without recursing down it.
    fn chain(&self, e: &Ex) -> Result<Value, WorkflowError> {
        let mut rest = Vec::new();
        let mut first = e;
        while let Ex::Binary(op, a, b) = first {
            rest.push((*op, b.as_ref()));
            first = a;
        }
        let mut value = self.eval(first)?;
        for (op, right) in rest.into_iter().rev() {
            value = match op {
                "and" | "or" => {
                    let boolean = |v: Value| {
                        v.as_bool()
                            .ok_or_else(|| type_error(format!("'{op}' needs booleans")))
                    };
                    let left = boolean(value)?;
                    match left == (op == "or") {
                        true => json!(left),
                        false => json!(boolean(self.eval(right)?)?),
                    }
                }
                _ => binary(op, value, self.eval(right)?)?,
            };
        }
        Ok(value)
    }

    pub fn call(&self, name: &str, args: &[Value]) -> Result<Value, WorkflowError> {
        let arg = |i: usize| {
            args.get(i)
                .ok_or_else(|| type_error(format!("{name} needs more arguments")))
        };
        let string = |i: usize| {
            arg(i)?
                .as_str()
                .ok_or_else(|| type_error(format!("argument {} of {name} must be a string", i + 1)))
        };
        let list = |i: usize| {
            arg(i)?
                .as_array()
                .ok_or_else(|| type_error(format!("argument {} of {name} must be a list", i + 1)))
        };
        let map = |i: usize| {
            arg(i)?
                .as_object()
                .ok_or_else(|| type_error(format!("argument {} of {name} must be a map", i + 1)))
        };
        let number = |i: usize| {
            arg(i)?
                .as_f64()
                .ok_or_else(|| type_error(format!("argument {} of {name} must be a number", i + 1)))
        };
        Ok(match name {
            "default" => match arg(0)? {
                Value::Null => arg(1)?.clone(),
                v => v.clone(),
            },
            "if" => match arg(0)? {
                Value::Bool(true) => arg(1)?.clone(),
                Value::Bool(false) => arg(2)?.clone(),
                _ => return Err(type_error("'if' needs a boolean")),
            },
            "len" => json!(match arg(0)? {
                Value::Array(a) => a.len(),
                Value::Object(o) => o.len(),
                Value::String(s) => s.chars().count(),
                v => return Err(type_error(format!("{} has no length", kind(v)))),
            }),
            "int" => match arg(0)? {
                Value::String(s) => json!(s
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| error("ValueError", format!("cannot convert '{s}' to int")))?),
                v => json!(v.as_i64().unwrap_or(number(0)? as i64)),
            },
            "double" => match arg(0)? {
                Value::String(s) => float(
                    s.trim()
                        .parse::<f64>()
                        .map_err(|_| error("ValueError", format!("cannot convert '{s}'")))?,
                )?,
                _ => float(number(0)?)?,
            },
            "string" => Value::String(text_of(arg(0)?)?),
            "bool" => match arg(0)? {
                Value::Bool(b) => json!(b),
                Value::String(s) if s.eq_ignore_ascii_case("true") => json!(true),
                Value::String(s) if s.eq_ignore_ascii_case("false") => json!(false),
                _ => return Err(error("ValueError", "cannot convert to bool")),
            },
            "keys" => json!(map(0)?.keys().collect::<Vec<_>>()),
            "type" => json!(kind(arg(0)?)),
            "text.split" => {
                let separator = string(1)?;
                if separator.is_empty() {
                    return Err(error("ValueError", "the separator is empty"));
                }
                json!(string(0)?.split(separator).collect::<Vec<_>>())
            }
            "text.to_upper" => json!(string(0)?.to_uppercase()),
            "text.to_lower" => json!(string(0)?.to_lowercase()),
            "text.substring" => {
                let index = |i| number(i).map(|n| n.max(0.0) as usize);
                let (from, to) = (index(1)?, index(2)?);
                json!(string(0)?
                    .chars()
                    .skip(from)
                    .take(to.saturating_sub(from))
                    .collect::<String>())
            }
            "text.replace_all" => {
                let (s, from, to) = (string(0)?, string(1)?, string(2)?);
                let hits = if from.is_empty() {
                    s.len() + 1
                } else {
                    s.matches(from).count()
                };
                bounded(s.len().saturating_add(hits.saturating_mul(to.len())))?;
                json!(s.replace(from, to))
            }
            "text.url_encode" => json!(mcle_sdk::util::percent_encode(string(0)?)),
            "text.url_encode_plus" => {
                json!(mcle_sdk::util::percent_encode(string(0)?).replace("%20", "+"))
            }
            "text.url_decode" => json!(mcle_sdk::util::percent_decode(string(0)?)),
            // Bytes are carried as their text.
            "text.encode" | "text.decode" => json!(string(0)?),
            "list.concat" => {
                let mut out = list(0)?.clone();
                out.push(arg(1)?.clone());
                Value::Array(out)
            }
            "list.prepend" => {
                let mut out = list(0)?.clone();
                out.insert(0, arg(1)?.clone());
                Value::Array(out)
            }
            "map.get" => {
                let keys = match arg(1)? {
                    Value::Array(a) => a.clone(),
                    k => vec![k.clone()],
                };
                let mut at = arg(0)?.clone();
                for k in keys {
                    at = k
                        .as_str()
                        .and_then(|k| at.get(k).cloned())
                        .unwrap_or(Value::Null);
                }
                at
            }
            "map.delete" => {
                let mut out = map(0)?.clone();
                out.remove(string(1)?);
                Value::Object(out)
            }
            "map.merge" | "map.merge_nested" => {
                let mut out = map(0)?.clone();
                merge(&mut out, map(1)?, name == "map.merge_nested");
                Value::Object(out)
            }
            "json.decode" => {
                serde_json::from_str(string(0)?).map_err(|e| error("ValueError", e.to_string()))?
            }
            "json.encode" | "json.encode_to_string" => json!(arg(0)?.to_string()),
            "base64.encode" => {
                json!(base64::engine::general_purpose::STANDARD.encode(string(0)?))
            }
            "base64.decode" => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(string(0)?)
                    .map_err(|e| error("ValueError", e.to_string()))?;
                json!(String::from_utf8_lossy(&bytes))
            }
            "math.abs" => match arg(0)? {
                v if v.is_i64() => json!(v.as_i64().unwrap_or(0).saturating_abs()),
                _ => float(number(0)?.abs())?,
            },
            "math.max" | "math.min" => {
                let (a, b) = (number(0)?, number(1)?);
                let first = if name == "math.max" { a >= b } else { a <= b };
                arg(usize::from(!first))?.clone()
            }
            "math.floor" => json!(number(0)?.floor() as i64),
            "uuid.generate" => {
                self.calls.set(self.calls.get() + 1);
                let mut b: [u8; 16] = std::array::from_fn(|i| self.env.seed[i]);
                b[0] ^= self.calls.get() as u8;
                json!(uuid::Builder::from_random_bytes(b).into_uuid().to_string())
            }
            "sys.now" => float(self.env.now_ms as f64 / 1000.0)?,
            "sys.get_env" => {
                let value = &self.env.exec.meta["env"][string(0)?];
                match value {
                    Value::Null => args.get(1).cloned().unwrap_or(Value::Null),
                    v => v.clone(),
                }
            }
            "time.format" => json!(rfc3339(number(0)?)?),
            "time.parse" => {
                let t = time::OffsetDateTime::parse(
                    string(0)?,
                    &time::format_description::well_known::Rfc3339,
                )
                .map_err(|e| error("ValueError", e.to_string()))?;
                float(t.unix_timestamp_nanos() as f64 / 1e9)?
            }
            other => return Err(error("SyntaxError", format!("unknown function {other}"))),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use mcle_engine_workflow::ExecInfo;

    fn eval(source: &str) -> Result<Value, String> {
        let exec = ExecInfo {
            id: String::new(),
            name: String::new(),
            uid: String::new(),
            input: Value::Null,
            role: String::new(),
            start_ms: 0,
            depth: 0,
            meta: json!({ "env": {} }),
        };
        let vars = json!({ "m": { "a": [1, { "b": "x" }] }, "n": 7 });
        let vars = vars.as_object().unwrap();
        let env = Env {
            data: &Value::Null,
            result: None,
            error: None,
            vars,
            exec: &exec,
            step: "",
            entered_ms: 0,
            retry_count: 0,
            token: None,
            item: None,
            now_ms: 1_500,
            seed: [1; 32],
        };
        Scope::new(&env, vars)
            .eval(&parse(source)?)
            .map_err(|e| e.error)
    }

    #[test]
    fn operators_and_functions() {
        let ok = |s: &str, v: Value| assert_eq!(eval(s), Ok(v), "{s}");
        ok("1 + 2 * 3 - 4 // 3", json!(6));
        ok("-7 % 3", json!(2));
        ok("n / 2", json!(3.5));
        ok("m.a[1][\"b\"] + 'y'", json!("xy"));
        ok("not n > 8 and 'a' in m", json!(true));
        ok("3 not in m.a or false", json!(true));
        ok("default(null, {\"k\": [n]})", json!({"k": [7]}));
        ok("map.get(m, [\"a\", \"zz\"])", Value::Null);
        ok("text.substring(\"héllo\", 1, 3)", json!("él"));
        ok("int(\"42\") + len(keys(m))", json!(43));
        ok("time.format(sys.now())", json!("1970-01-01T00:00:01.5Z"));
        assert_eq!(eval("1 + \"a\""), Err("TypeError".into()));
        assert_eq!(eval("m.zz"), Err("KeyError".into()));
        assert_eq!(eval("m.a[9]"), Err("IndexError".into()));
        assert_eq!(eval("9223372036854775807 + 1"), Err("ValueError".into()));
        assert!(parse("1 +").is_err());
        assert!(parse("os.system(1)").is_err());
        assert!(parse(&format!("{}1{}", "(".repeat(100), ")".repeat(100))).is_err());
        for deep in ["not ", "-", "(", "[", "{1:", "int("] {
            assert!(
                parse(&format!("{}1", deep.repeat(30_000))).is_err(),
                "{deep}"
            );
            assert!(parse(&format!("{}1", deep.repeat(399 / deep.len()))).is_err());
        }
        // The longest chains allowed evaluate and drop on a test thread's stack.
        assert!(parse(&"not ".repeat(39)).is_err());
        assert_eq!(eval(&format!("{}true", "not ".repeat(38))), Ok(json!(true)));
        assert_eq!(eval(&format!("1{}", "+1".repeat(199))), Ok(json!(200)));
        let parens = format!("{}1{}", "(".repeat(39), ")".repeat(39));
        assert_eq!(eval(&parens), Ok(json!(1)));
        assert!(parse(&format!("m{}", ".a".repeat(100))).is_err());
        assert_eq!(
            eval(&format!("m{}", ".a".repeat(62))),
            Err("TypeError".into())
        );
        assert!(parse(&"1+".repeat(300)).is_err());
    }
}
