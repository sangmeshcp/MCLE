//! A subset of the Kusto Query Language over in-memory tables.
//!
//! Sources: a table name or `union A, B`. Operators: `where`/`filter`, `project`,
//! `project-away`, `project-rename`, `extend`, `take`/`limit`, `top … by`, `sort`/`order by`,
//! `summarize … by`, `count`, `distinct`. Scalar expressions cover literals (strings, numbers,
//! timespans like `5m`, `datetime(…)`, `dynamic(…)`), arithmetic, comparisons, the string
//! operators (`contains`, `has`, `startswith`, `endswith`, their `!` and `_cs` forms, `=~`,
//! `!~`), `in`/`!in`/`in~`, `between`, `and`/`or`/`not()`, member access on dynamic values and
//! the common scalar functions. Anything else is a syntax error.

use mcle_cloud_azure::monitor::{iso, parse_time};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::HashMap;

const NS: i64 = 1_000_000_000;

#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Null,
    Bool(bool),
    Long(i64),
    Real(f64),
    Str(String),
    Time(i64),
    Span(i64),
    Dyn(Value),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ty {
    Bool,
    Long,
    Real,
    Str,
    Time,
    Span,
    Dyn,
}

impl Ty {
    pub fn name(self) -> &'static str {
        match self {
            Ty::Bool => "bool",
            Ty::Long => "long",
            Ty::Real => "real",
            Ty::Str => "string",
            Ty::Time => "datetime",
            Ty::Span => "timespan",
            Ty::Dyn => "dynamic",
        }
    }
}

impl V {
    fn ty(&self) -> Option<Ty> {
        Some(match self {
            V::Null => return None,
            V::Bool(_) => Ty::Bool,
            V::Long(_) => Ty::Long,
            V::Real(_) => Ty::Real,
            V::Str(_) => Ty::Str,
            V::Time(_) => Ty::Time,
            V::Span(_) => Ty::Span,
            V::Dyn(_) => Ty::Dyn,
        })
    }

    pub fn from_json(v: &Value, ty: Ty) -> V {
        match v {
            Value::Null => V::Null,
            Value::Bool(b) => V::Bool(*b),
            Value::Number(n) => match n.as_i64() {
                Some(i) if ty != Ty::Real => V::Long(i),
                _ => n.as_f64().map_or(V::Null, V::Real),
            },
            Value::String(s) => match ty {
                Ty::Time => parse_time(s).map_or(V::Null, V::Time),
                _ => V::Str(s.clone()),
            },
            other => V::Dyn(other.clone()),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            V::Null => Value::Null,
            V::Bool(b) => Value::from(*b),
            V::Long(i) => Value::from(*i),
            V::Real(f) if f.is_finite() => Value::from(*f),
            V::Real(_) => Value::Null,
            V::Str(s) => Value::from(s.as_str()),
            V::Time(t) => Value::from(iso(*t)),
            V::Span(s) => Value::from(span_text(*s)),
            V::Dyn(Value::String(s)) => Value::from(s.as_str()),
            V::Dyn(v) => Value::from(v.to_string()),
        }
    }

    fn text(&self) -> String {
        match self {
            V::Null => String::new(),
            V::Str(s) => s.clone(),
            V::Dyn(Value::String(s)) => s.clone(),
            other => match other.to_json() {
                Value::String(s) => s,
                v => v.to_string(),
            },
        }
    }

    fn num(&self) -> Option<f64> {
        match self {
            V::Long(i) => Some(*i as f64),
            V::Real(f) => Some(*f),
            V::Bool(b) => Some(f64::from(u8::from(*b))),
            V::Dyn(Value::Number(n)) => n.as_f64(),
            _ => None,
        }
    }

    fn truthy(&self) -> bool {
        matches!(self, V::Bool(true))
    }

    fn key(&self) -> String {
        format!("{self:?}")
    }
}

fn span_text(ns: i64) -> String {
    let neg = if ns < 0 { "-" } else { "" };
    let ns = ns.unsigned_abs();
    let s = ns / NS as u64;
    let (d, h, m, sec) = (s / 86400, s / 3600 % 24, s / 60 % 60, s % 60);
    let frac = ns % NS as u64 / 100;
    let mut out = String::from(neg);
    if d > 0 {
        out.push_str(&format!("{d}."));
    }
    out.push_str(&format!("{h:02}:{m:02}:{sec:02}"));
    if frac > 0 {
        out.push_str(&format!(".{frac:07}"));
    }
    out
}

/// `[d.]hh:mm:ss[.fffffff]`, as Application Insights durations are written.
pub fn parse_span_text(s: &str) -> Option<i64> {
    let (days, rest) = match s.split_once('.') {
        Some((d, r)) if r.contains(':') && !d.contains(':') => (d.parse::<i64>().ok()?, r),
        _ => (0, s),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let [h, m, sec] = parts.as_slice() else {
        return None;
    };
    let secs: f64 = sec.parse().ok()?;
    let whole = days * 86400 + h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60;
    Some(whole * NS + (secs * NS as f64).round() as i64)
}

fn unit_ns(u: &str) -> Option<f64> {
    Some(match u {
        "d" | "day" | "days" => 86400.0 * NS as f64,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0 * NS as f64,
        "m" | "min" | "minute" | "minutes" => 60.0 * NS as f64,
        "s" | "sec" | "second" | "seconds" => NS as f64,
        "ms" | "milli" | "millis" | "millisecond" | "milliseconds" => 1e6,
        "microsecond" | "microseconds" => 1e3,
        "tick" | "ticks" => 100.0,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// Lexer

#[derive(Clone, Debug, PartialEq)]
enum T {
    Id(String),
    Str(String),
    Num(f64, bool),
    Span(i64),
    Sym(&'static str),
}

const SYMS: &[&str] = &[
    "==", "!=", "=~", "!~", "<=", ">=", "<>", "<", ">", "=", "+", "-", "*", "/", "%", "(", ")",
    ",", ".", "[", "]", "|", ";",
];

fn lex(src: &str) -> Result<Vec<T>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '\'' || ch == '"' || (ch == '@' && matches!(c.get(i + 1), Some('\'' | '"')))
        {
            let verbatim = ch == '@';
            if verbatim {
                i += 1;
            }
            let q = c[i];
            i += 1;
            let mut s = String::new();
            loop {
                let Some(&x) = c.get(i) else {
                    return Err("unterminated string literal".into());
                };
                i += 1;
                if x == q {
                    break;
                }
                if x == '\\' && !verbatim {
                    let e = *c.get(i).ok_or("unterminated string literal")?;
                    i += 1;
                    s.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                } else {
                    s.push(x);
                }
            }
            out.push(T::Str(s));
        } else if ch.is_ascii_digit() {
            let st = i;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            let mut int = true;
            if c.get(i) == Some(&'.') && c.get(i + 1).is_some_and(char::is_ascii_digit) {
                int = false;
                i += 1;
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if matches!(c.get(i), Some('e' | 'E'))
                && c.get(i + 1)
                    .is_some_and(|x| x.is_ascii_digit() || *x == '-' || *x == '+')
            {
                int = false;
                i += 2;
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let n: f64 = c[st..i]
                .iter()
                .collect::<String>()
                .parse()
                .map_err(|_| "bad number")?;
            let us = i;
            while i < c.len() && c[i].is_ascii_alphabetic() {
                i += 1;
            }
            if us == i {
                out.push(T::Num(n, int));
            } else {
                let unit: String = c[us..i].iter().collect();
                let k = unit_ns(&unit).ok_or_else(|| format!("unknown timespan unit '{unit}'"))?;
                out.push(T::Span((n * k).round() as i64));
            }
        } else if ch.is_alphabetic()
            || ch == '_'
            || (ch == '!' && c.get(i + 1).is_some_and(|x| x.is_ascii_alphabetic()))
        {
            let st = i;
            i += 1;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let mut w: String = c[st..i].iter().collect();
            if matches!(w.as_str(), "in" | "!in") && c.get(i) == Some(&'~') {
                w.push('~');
                i += 1;
            }
            let raw = matches!(w.as_str(), "datetime" | "dynamic" | "timespan");
            out.push(T::Id(w));
            // Literal arguments of datetime(…), dynamic(…) and timespan(…) are raw text.
            let mut j = i;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if raw && c.get(j) == Some(&'(') && !matches!(c.get(j + 1), Some('\'' | '"')) {
                let mut depth = 0;
                let mut k = j;
                loop {
                    match c.get(k) {
                        None => return Err("unterminated literal".into()),
                        Some('(') => depth += 1,
                        Some(')') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    k += 1;
                }
                out.push(T::Sym("("));
                out.push(T::Str(c[j + 1..k].iter().collect::<String>().trim().into()));
                out.push(T::Sym(")"));
                i = k + 1;
            }
        } else {
            let rest: String = c[i..(i + 2).min(c.len())].iter().collect();
            let sym = SYMS
                .iter()
                .find(|s| rest.starts_with(**s))
                .ok_or_else(|| format!("unexpected character '{ch}'"))?;
            out.push(T::Sym(sym));
            i += sym.len();
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Parser

#[derive(Clone, Debug, PartialEq)]
pub enum E {
    Lit(V),
    Col(String),
    Call(String, Vec<E>),
    Bin(Box<E>, String, Box<E>),
    Neg(Box<E>),
    Member(Box<E>, Box<E>),
    In(Box<E>, Vec<E>, bool, bool),
    Between(Box<E>, Box<E>, Box<E>, bool),
}

#[derive(Clone, Debug, PartialEq)]
enum Op {
    Where(E),
    Project(Vec<(String, E)>),
    ProjectAway(Vec<String>),
    ProjectRename(Vec<(String, String)>),
    Extend(Vec<(String, E)>),
    Take(usize),
    Top(usize, Vec<(E, bool)>),
    Sort(Vec<(E, bool)>),
    Summarize(Vec<(String, E)>, Vec<(String, E)>),
    Count,
    Distinct(Vec<(String, E)>),
}

#[derive(Debug)]
pub struct Query {
    sources: Vec<String>,
    ops: Vec<Op>,
}

const STRING_OPS: &[&str] = &[
    "contains",
    "!contains",
    "contains_cs",
    "!contains_cs",
    "has",
    "!has",
    "has_cs",
    "!has_cs",
    "startswith",
    "!startswith",
    "startswith_cs",
    "!startswith_cs",
    "endswith",
    "!endswith",
    "endswith_cs",
    "!endswith_cs",
];

/// Parentheses, calls and prefix operators inside one another; each costs several stack frames.
const MAX_NESTING: usize = 96;
/// Arithmetic and member operators, which build a tree as tall as the chain is long.
const MAX_OPERATORS: usize = 200;

struct P {
    t: Vec<T>,
    i: usize,
    nesting: usize,
    operators: usize,
}

impl P {
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        if self.nesting == 0 {
            self.operators = 0;
        }
        if self.nesting == MAX_NESTING {
            return Err("the query is nested too deeply".into());
        }
        self.nesting += 1;
        let out = f(self);
        self.nesting -= 1;
        out
    }

    /// The terms of an `and` or `or` chain. They join into a balanced tree, so only the tallest
    /// of them counts towards the operators above it.
    fn terms<T>(
        &mut self,
        term: fn(&mut Self) -> Result<T, String>,
        more: impl Fn(&mut Self) -> bool,
    ) -> Result<Vec<T>, String> {
        let base = self.operators;
        let mut peak = base;
        let mut out = Vec::new();
        loop {
            self.operators = base;
            out.push(term(self)?);
            peak = peak.max(self.operators);
            if !more(self) {
                self.operators = peak;
                return Ok(out);
            }
        }
    }

    fn operator(&mut self) -> Result<(), String> {
        self.operators += 1;
        if self.operators > MAX_OPERATORS {
            return Err("the query has too many operators".into());
        }
        Ok(())
    }

    fn peek(&self) -> Option<&T> {
        self.t.get(self.i)
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(T::Sym(x)) if *x == s)
    }
    fn is_id(&self, w: &str) -> bool {
        matches!(self.peek(), Some(T::Id(x)) if x == w)
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        let y = self.is_sym(s);
        if y {
            self.i += 1;
        }
        y
    }
    fn eat_id(&mut self, w: &str) -> bool {
        let y = self.is_id(w);
        if y {
            self.i += 1;
        }
        y
    }
    fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            Err(format!("expected '{s}' but found {}", self.found()))
        }
    }
    fn found(&self) -> String {
        match self.peek() {
            None => "end of query".into(),
            Some(T::Id(w)) => format!("'{w}'"),
            Some(T::Sym(s)) => format!("'{s}'"),
            Some(t) => format!("{t:?}"),
        }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.peek().cloned() {
            Some(T::Id(w)) => {
                self.i += 1;
                Ok(w)
            }
            _ => Err(format!("expected a name but found {}", self.found())),
        }
    }
    fn count(&mut self) -> Result<usize, String> {
        match self.peek().cloned() {
            Some(T::Num(n, true)) if n >= 0.0 => {
                self.i += 1;
                Ok(n as usize)
            }
            _ => Err(format!("expected a row count but found {}", self.found())),
        }
    }

    fn query(&mut self) -> Result<Query, String> {
        let mut sources = vec![];
        if self.eat_id("union") {
            loop {
                sources.push(self.ident()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        } else {
            sources.push(self.ident()?);
        }
        let mut ops = vec![];
        while self.eat_sym("|") {
            ops.push(self.op()?);
        }
        self.eat_sym(";");
        if self.peek().is_some() {
            return Err(format!("unexpected {}", self.found()));
        }
        Ok(Query { sources, ops })
    }

    fn op_name(&mut self) -> Result<String, String> {
        let mut name = self.ident()?;
        if self.is_sym("-") {
            if let Some(T::Id(w)) = self.t.get(self.i + 1).cloned() {
                self.i += 2;
                name = format!("{name}-{w}");
            }
        }
        Ok(name)
    }

    fn op(&mut self) -> Result<Op, String> {
        let name = self.op_name()?;
        Ok(match name.as_str() {
            "where" | "filter" => Op::Where(self.expr()?),
            "project" => Op::Project(self.named_list(true)?),
            "extend" => Op::Extend(self.named_list(true)?),
            "project-away" => {
                let mut cols = vec![self.ident()?];
                while self.eat_sym(",") {
                    cols.push(self.ident()?);
                }
                Op::ProjectAway(cols)
            }
            "project-rename" => {
                let mut pairs = vec![];
                loop {
                    let new = self.ident()?;
                    self.expect("=")?;
                    pairs.push((new, self.ident()?));
                    if !self.eat_sym(",") {
                        break;
                    }
                }
                Op::ProjectRename(pairs)
            }
            "take" | "limit" => Op::Take(self.count()?),
            "top" => {
                let n = self.count()?;
                if !self.eat_id("by") {
                    return Err("expected 'by' after top N".into());
                }
                Op::Top(n, self.sort_keys()?)
            }
            "sort" | "order" => {
                if !self.eat_id("by") {
                    return Err(format!("expected 'by' after {name}"));
                }
                Op::Sort(self.sort_keys()?)
            }
            "summarize" => {
                let aggs = if self.is_id("by") {
                    vec![]
                } else {
                    self.named_list(false)?
                };
                let by = if self.eat_id("by") {
                    self.named_list(true)?
                } else {
                    vec![]
                };
                if aggs.is_empty() && by.is_empty() {
                    return Err("summarize needs an aggregate or a 'by' clause".into());
                }
                Op::Summarize(aggs, by)
            }
            "count" => Op::Count,
            "distinct" => Op::Distinct(self.named_list(true)?),
            other => return Err(format!("unsupported query operator '{other}'")),
        })
    }

    fn sort_keys(&mut self) -> Result<Vec<(E, bool)>, String> {
        let mut keys = vec![];
        loop {
            let e = self.expr()?;
            let desc = if self.eat_id("asc") {
                false
            } else {
                self.eat_id("desc");
                true
            };
            if self.eat_id("nulls") {
                self.ident()?;
            }
            keys.push((e, desc));
            if !self.eat_sym(",") {
                return Ok(keys);
            }
        }
    }

    /// `a, b = expr, f(x)`; unnamed expressions are named after their column or function.
    fn named_list(&mut self, plain: bool) -> Result<Vec<(String, E)>, String> {
        let mut out: Vec<(String, E)> = vec![];
        loop {
            let named = matches!(self.peek(), Some(T::Id(_)))
                && matches!(self.t.get(self.i + 1), Some(T::Sym("=")));
            let (name, e) = if named {
                let n = self.ident()?;
                self.i += 1;
                (Some(n), self.expr()?)
            } else {
                (None, self.expr()?)
            };
            let name = name.unwrap_or_else(|| default_name(&e, plain, out.len()));
            out.push((name, e));
            if !self.eat_sym(",") || self.is_id("by") {
                return Ok(out);
            }
        }
    }

    fn expr(&mut self) -> Result<E, String> {
        self.nested(Self::disjunction)
    }
    fn disjunction(&mut self) -> Result<E, String> {
        let terms = self.terms(Self::and, |p| p.eat_id("or"))?;
        let join = |a, b| E::Bin(Box::new(a), "or".into(), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "empty expression".into())
    }
    fn and(&mut self) -> Result<E, String> {
        let terms = self.terms(Self::cmp, |p| p.eat_id("and"))?;
        let join = |a, b| E::Bin(Box::new(a), "and".into(), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "empty expression".into())
    }
    fn cmp(&mut self) -> Result<E, String> {
        let l = self.add()?;
        for s in ["==", "!=", "<>", "=~", "!~", "<=", ">=", "<", ">"] {
            if self.eat_sym(s) {
                let s = if s == "<>" { "!=" } else { s };
                return Ok(E::Bin(Box::new(l), s.into(), Box::new(self.add()?)));
            }
        }
        let Some(T::Id(w)) = self.peek().cloned() else {
            return Ok(l);
        };
        if STRING_OPS.contains(&w.as_str()) {
            self.i += 1;
            return Ok(E::Bin(Box::new(l), w, Box::new(self.add()?)));
        }
        if matches!(
            w.as_str(),
            "matches" | "has_any" | "has_all" | "contains_any"
        ) {
            return Err(format!("the '{w}' operator is not supported"));
        }
        if matches!(w.as_str(), "in" | "!in" | "in~" | "!in~") {
            self.i += 1;
            self.expect("(")?;
            let mut items = vec![];
            if !self.is_sym(")") {
                loop {
                    items.push(self.expr()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            self.expect(")")?;
            return Ok(E::In(
                Box::new(l),
                items,
                w.starts_with('!'),
                w.ends_with('~'),
            ));
        }
        if matches!(w.as_str(), "between" | "!between") {
            self.i += 1;
            self.expect("(")?;
            let lo = self.add()?;
            self.expect(".")?;
            self.expect(".")?;
            let hi = self.add()?;
            self.expect(")")?;
            return Ok(E::Between(
                Box::new(l),
                Box::new(lo),
                Box::new(hi),
                w.starts_with('!'),
            ));
        }
        Ok(l)
    }
    fn add(&mut self) -> Result<E, String> {
        let mut e = self.mul()?;
        loop {
            let op = if self.eat_sym("+") {
                "+"
            } else if self.eat_sym("-") {
                "-"
            } else {
                return Ok(e);
            };
            self.operator()?;
            e = E::Bin(Box::new(e), op.into(), Box::new(self.mul()?));
        }
    }
    fn mul(&mut self) -> Result<E, String> {
        let mut e = self.unary()?;
        loop {
            let op = ["*", "/", "%"].into_iter().find(|s| self.is_sym(s));
            let Some(op) = op else { return Ok(e) };
            self.i += 1;
            self.operator()?;
            e = E::Bin(Box::new(e), op.into(), Box::new(self.unary()?));
        }
    }
    fn unary(&mut self) -> Result<E, String> {
        if self.eat_sym("-") {
            return Ok(E::Neg(Box::new(self.nested(Self::unary)?)));
        }
        let mut e = self.primary()?;
        loop {
            if self.is_sym(".") && matches!(self.t.get(self.i + 1), Some(T::Id(_))) {
                self.i += 1;
                self.operator()?;
                let k = self.ident()?;
                e = E::Member(Box::new(e), Box::new(E::Lit(V::Str(k))));
            } else if self.eat_sym("[") {
                self.operator()?;
                let k = self.expr()?;
                self.expect("]")?;
                e = E::Member(Box::new(e), Box::new(k));
            } else {
                return Ok(e);
            }
        }
    }
    fn primary(&mut self) -> Result<E, String> {
        let t = self
            .peek()
            .cloned()
            .ok_or("unexpected end of query".to_string())?;
        self.i += 1;
        Ok(match t {
            T::Str(s) => E::Lit(V::Str(s)),
            T::Num(n, true) if n.abs() < 9.2e18 => E::Lit(V::Long(n as i64)),
            T::Num(n, _) => E::Lit(V::Real(n)),
            T::Span(s) => E::Lit(V::Span(s)),
            T::Sym("(") => {
                let e = self.expr()?;
                self.expect(")")?;
                e
            }
            T::Id(w) if self.is_sym("(") => {
                self.i += 1;
                let mut args = vec![];
                if !self.is_sym(")") {
                    loop {
                        args.push(self.expr()?);
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                }
                self.expect(")")?;
                E::Call(w, args)
            }
            T::Id(w) => match w.as_str() {
                "true" => E::Lit(V::Bool(true)),
                "false" => E::Lit(V::Bool(false)),
                "null" => E::Lit(V::Null),
                _ => E::Col(w),
            },
            other => return Err(format!("unexpected {other:?}")),
        })
    }
}

/// Joins an `and` or `or` chain into a tree of logarithmic height, keeping the order, so that a
/// long chain can be evaluated and dropped without deep recursion.
fn balanced<T>(mut terms: Vec<T>, join: &dyn Fn(T, T) -> T) -> Option<T> {
    if terms.len() < 2 {
        return terms.pop();
    }
    let right = terms.split_off(terms.len().div_ceil(2));
    Some(join(balanced(terms, join)?, balanced(right, join)?))
}

/// Longer strings would let a few `strcat`s of a column with itself exhaust memory.
const MAX_TEXT: usize = 1 << 20;

fn default_name(e: &E, plain: bool, i: usize) -> String {
    match e {
        E::Col(c) => c.clone(),
        E::Member(b, k) => match (&**b, &**k) {
            (E::Col(c), E::Lit(V::Str(k))) => format!("{c}_{k}"),
            _ => format!("Column{}", i + 1),
        },
        E::Call(f, args) if f == "bin" || f == "floor" => match args.first() {
            Some(E::Col(c)) => c.clone(),
            _ => format!("Column{}", i + 1),
        },
        E::Call(f, args) if !plain => {
            let arg = match args.first() {
                Some(E::Col(c)) => format!("_{c}"),
                _ => "_".into(),
            };
            match f.as_str() {
                "count" | "countif" => format!("{f}_"),
                "percentile" => {
                    let p = match args.get(1) {
                        Some(E::Lit(v)) => v.text(),
                        _ => String::new(),
                    };
                    format!("percentile{arg}_{p}")
                }
                _ => format!("{f}{arg}"),
            }
        }
        _ => format!("Column{}", i + 1),
    }
}

pub fn parse(src: &str) -> Result<Query, String> {
    let mut p = P {
        t: lex(src)?,
        i: 0,
        nesting: 0,
        operators: 0,
    };
    p.query()
}

// ---------------------------------------------------------------------------------------------
// Evaluation

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub cols: Vec<(String, Ty)>,
    pub rows: Vec<Vec<V>>,
}

impl Table {
    fn index(&self) -> HashMap<&str, usize> {
        self.cols
            .iter()
            .enumerate()
            .map(|(i, (n, _))| (n.as_str(), i))
            .collect()
    }

    /// The table of JSON rows: columns in order of first appearance, typed by their values.
    pub fn from_rows(rows: &[Value]) -> Table {
        let mut names: Vec<String> = vec![];
        for r in rows {
            for k in r.as_object().into_iter().flat_map(|o| o.keys()) {
                if !names.contains(k) {
                    names.push(k.clone());
                }
            }
        }
        let cols: Vec<(String, Ty)> = names
            .iter()
            .map(|n| (n.clone(), json_type(n, rows.iter().map(|r| &r[n.as_str()]))))
            .collect();
        let rows = rows
            .iter()
            .map(|r| {
                cols.iter()
                    .map(|(n, t)| V::from_json(&r[n.as_str()], *t))
                    .collect()
            })
            .collect();
        Table { cols, rows }
    }

    pub fn to_json(&self, name: &str) -> Value {
        serde_json::json!({
            "name": name,
            "columns": self.cols.iter()
                .map(|(n, t)| serde_json::json!({"name": n, "type": t.name()}))
                .collect::<Vec<_>>(),
            "rows": self.rows.iter()
                .map(|r| r.iter().map(V::to_json).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
        })
    }
}

fn json_type<'a>(name: &str, mut vals: impl Iterator<Item = &'a Value>) -> Ty {
    let present: Vec<&Value> = vals.by_ref().filter(|v| !v.is_null()).collect();
    if name == "TimeGenerated"
        || (!present.is_empty()
            && present.iter().all(|v| {
                v.as_str()
                    .is_some_and(|s| s.len() >= 19 && parse_time(s).is_some())
            }))
    {
        return Ty::Time;
    }
    if present.iter().all(|v| v.is_i64()) && !present.is_empty() {
        return Ty::Long;
    }
    match present.first() {
        Some(Value::Bool(_)) => Ty::Bool,
        Some(Value::Number(_)) => Ty::Real,
        Some(Value::Object(_) | Value::Array(_)) => Ty::Dyn,
        _ => Ty::Str,
    }
}

struct Ctx<'a> {
    idx: HashMap<&'a str, usize>,
    now: i64,
}

fn columns(e: &E, out: &mut Vec<String>) {
    match e {
        E::Col(c) => out.push(c.clone()),
        E::Lit(_) => {}
        E::Call(_, a) => a.iter().for_each(|x| columns(x, out)),
        E::Bin(a, _, b) | E::Member(a, b) => {
            columns(a, out);
            columns(b, out);
        }
        E::Neg(a) => columns(a, out),
        E::In(a, l, ..) => {
            columns(a, out);
            l.iter().for_each(|x| columns(x, out));
        }
        E::Between(a, b, c, _) => {
            columns(a, out);
            columns(b, out);
            columns(c, out);
        }
    }
}

fn check(t: &Table, e: &E, op: &str) -> Result<(), String> {
    let mut cols = vec![];
    columns(e, &mut cols);
    match cols.iter().find(|c| !t.cols.iter().any(|(n, _)| n == *c)) {
        Some(c) => Err(format!(
            "'{op}' operator: Failed to resolve scalar expression named '{c}'"
        )),
        None => Ok(()),
    }
}

fn cmp(a: &V, b: &V) -> Option<Ordering> {
    match (a, b) {
        (V::Null, V::Null) => Some(Ordering::Equal),
        (V::Null, _) | (_, V::Null) => None,
        (V::Time(x), V::Time(y)) | (V::Span(x), V::Span(y)) => Some(x.cmp(y)),
        (V::Long(x), V::Long(y)) => Some(x.cmp(y)),
        (V::Str(x), V::Str(y)) => Some(x.cmp(y)),
        (V::Bool(x), V::Bool(y)) => Some(x.cmp(y)),
        (V::Time(x), V::Str(s)) => parse_time(s).map(|y| x.cmp(&y)),
        (V::Str(s), V::Time(y)) => parse_time(s).map(|x| x.cmp(y)),
        _ => match (a.num(), b.num()) {
            (Some(x), Some(y)) => x.partial_cmp(&y),
            _ => Some(a.text().cmp(&b.text())),
        },
    }
}

/// Sort order: nulls first ascending.
fn order(a: &V, b: &V) -> Ordering {
    match (a, b) {
        (V::Null, V::Null) => Ordering::Equal,
        (V::Null, _) => Ordering::Less,
        (_, V::Null) => Ordering::Greater,
        _ => cmp(a, b).unwrap_or(Ordering::Equal),
    }
}

fn has_term(hay: &str, needle: &str) -> bool {
    let (hay, needle) = (hay.to_lowercase(), needle.to_lowercase());
    if needle.is_empty() {
        return true;
    }
    let alnum = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    hay.match_indices(&needle).any(|(i, _)| {
        !alnum(hay[..i].chars().next_back()) && !alnum(hay[i + needle.len()..].chars().next())
    })
}

fn string_op(op: &str, l: &V, r: &V) -> bool {
    let neg = op.starts_with('!');
    let base = op.trim_start_matches('!');
    let cs = base.ends_with("_cs");
    let base = base.trim_end_matches("_cs");
    let (mut h, mut n) = (l.text(), r.text());
    if !cs {
        h = h.to_lowercase();
        n = n.to_lowercase();
    }
    let hit = match base {
        "contains" => h.contains(&n),
        "has" => has_term(&h, &n),
        "startswith" => h.starts_with(&n),
        _ => h.ends_with(&n),
    };
    hit != neg
}

fn arith(op: &str, a: V, b: V) -> Result<V, String> {
    use V::*;
    Ok(match (op, a, b) {
        (_, Null, _) | (_, _, Null) => Null,
        ("+", Time(t), Span(s)) | ("+", Span(s), Time(t)) => Time(t + s),
        ("-", Time(t), Span(s)) => Time(t - s),
        ("-", Time(x), Time(y)) => Span(x - y),
        ("+", Span(x), Span(y)) => Span(x + y),
        ("-", Span(x), Span(y)) => Span(x - y),
        ("*", Span(s), n) | ("*", n, Span(s)) => Span((s as f64 * n.num().unwrap_or(0.0)) as i64),
        ("/", Span(x), Span(y)) if y != 0 => Real(x as f64 / y as f64),
        ("/", Span(s), n) => match n.num() {
            Some(d) if d != 0.0 => Span((s as f64 / d) as i64),
            _ => Null,
        },
        (op, Long(x), Long(y)) => match op {
            "+" => Long(x.wrapping_add(y)),
            "-" => Long(x.wrapping_sub(y)),
            "*" => Long(x.wrapping_mul(y)),
            "/" if y != 0 => Long(x / y),
            "%" if y != 0 => Long(x % y),
            _ => Null,
        },
        (op, a, b) => match (a.num(), b.num()) {
            (Some(x), Some(y)) => match op {
                "+" => Real(x + y),
                "-" => Real(x - y),
                "*" => Real(x * y),
                "/" if y != 0.0 => Real(x / y),
                "%" if y != 0.0 => Real(x % y),
                _ => Null,
            },
            _ => return Err(format!("operator '{op}' does not apply to these operands")),
        },
    })
}

fn bin(v: V, size: V) -> V {
    match (v, size) {
        (V::Time(t), V::Span(s)) if s > 0 => V::Time(t.div_euclid(s) * s),
        (V::Span(t), V::Span(s)) if s > 0 => V::Span(t.div_euclid(s) * s),
        (V::Long(x), V::Long(s)) if s > 0 => V::Long(x.div_euclid(s) * s),
        (v, s) => match (v.num(), s.num()) {
            (Some(x), Some(s)) if s > 0.0 => V::Real((x / s).floor() * s),
            _ => V::Null,
        },
    }
}

fn to_long(v: &V) -> V {
    match v {
        V::Long(i) => V::Long(*i),
        V::Real(f) => V::Long(*f as i64),
        V::Bool(b) => V::Long(i64::from(*b)),
        V::Time(t) | V::Span(t) => V::Long(*t / 100),
        other => {
            let s = other.text();
            s.trim()
                .parse::<i64>()
                .map(V::Long)
                .or_else(|_| s.trim().parse::<f64>().map(|f| V::Long(f as i64)))
                .unwrap_or(V::Null)
        }
    }
}

fn to_real(v: &V) -> V {
    match v.num() {
        Some(f) => V::Real(f),
        None => v.text().trim().parse().map_or(V::Null, V::Real),
    }
}

fn arg_count(f: &str, args: &[V], lo: usize, hi: usize) -> Result<(), String> {
    if args.len() < lo || args.len() > hi {
        return Err(format!("function '{f}' got {} arguments", args.len()));
    }
    Ok(())
}

fn call(f: &str, a: Vec<V>, now: i64) -> Result<V, String> {
    let one = |a: &[V]| a.first().cloned().unwrap_or(V::Null);
    Ok(match f {
        "ago" => {
            arg_count(f, &a, 1, 1)?;
            match &a[0] {
                V::Span(s) => V::Time(now - s),
                _ => return Err("ago() expects a timespan".into()),
            }
        }
        "now" => match a.first() {
            Some(V::Span(s)) => V::Time(now + s),
            _ => V::Time(now),
        },
        "datetime" | "todatetime" => match one(&a) {
            V::Time(t) => V::Time(t),
            V::Null => V::Null,
            v => match parse_time(&v.text()) {
                Some(t) => V::Time(t),
                None if f == "datetime" => return Err(format!("invalid datetime '{}'", v.text())),
                None => V::Null,
            },
        },
        "timespan" | "totimespan" => match one(&a) {
            V::Span(s) => V::Span(s),
            v => {
                let s = v.text();
                lex(&s)
                    .ok()
                    .and_then(|t| match t.as_slice() {
                        [T::Span(n)] => Some(*n),
                        _ => None,
                    })
                    .or_else(|| parse_span_text(&s))
                    .map_or(V::Null, V::Span)
            }
        },
        "dynamic" | "parse_json" | "todynamic" => match one(&a) {
            V::Dyn(v) => V::Dyn(v),
            V::Str(s) => serde_json::from_str(&s).map_or(V::Str(s), V::Dyn),
            v => V::Dyn(v.to_json()),
        },
        "bin" | "floor" => {
            arg_count(f, &a, 2, 2)?;
            bin(a[0].clone(), a[1].clone())
        }
        "tostring" => match one(&a) {
            V::Null => V::Str(String::new()),
            v => V::Str(v.text()),
        },
        "toint" | "tolong" => to_long(&one(&a)),
        "todouble" | "toreal" => to_real(&one(&a)),
        "tobool" | "toboolean" => match one(&a) {
            V::Bool(b) => V::Bool(b),
            V::Long(i) => V::Bool(i != 0),
            v => match v.text().to_lowercase().as_str() {
                "true" => V::Bool(true),
                "false" => V::Bool(false),
                _ => V::Null,
            },
        },
        "strlen" => V::Long(one(&a).text().chars().count() as i64),
        "tolower" => V::Str(one(&a).text().to_lowercase()),
        "toupper" => V::Str(one(&a).text().to_uppercase()),
        "strcat" => {
            let mut out = String::new();
            for v in &a {
                out.push_str(&v.text());
                if out.len() > MAX_TEXT {
                    return Err("strcat(): the result is too long".into());
                }
            }
            V::Str(out)
        }
        "substring" => {
            arg_count(f, &a, 2, 3)?;
            let s: Vec<char> = a[0].text().chars().collect();
            let st = to_long(&a[1]);
            let V::Long(st) = st else { return Ok(V::Null) };
            let st = (st.max(0) as usize).min(s.len());
            let len = match a.get(2).map(to_long) {
                Some(V::Long(n)) => n.max(0) as usize,
                _ => s.len(),
            };
            V::Str(s[st..(st + len).min(s.len())].iter().collect())
        }
        "replace_string" => {
            arg_count(f, &a, 3, 3)?;
            let (text, from, to) = (a[0].text(), a[1].text(), a[2].text());
            let hits = text.matches(&from).count();
            if text.len().saturating_add(hits.saturating_mul(to.len())) > MAX_TEXT {
                return Err("replace_string(): the result is too long".into());
            }
            V::Str(text.replace(&from, &to))
        }
        "indexof" => {
            arg_count(f, &a, 2, 2)?;
            let s = a[0].text();
            V::Long(
                s.find(&a[1].text())
                    .map_or(-1, |i| s[..i].chars().count() as i64),
            )
        }
        "split" => {
            arg_count(f, &a, 2, 2)?;
            V::Dyn(Value::from(
                a[0].text()
                    .split(a[1].text().as_str())
                    .map(Value::from)
                    .collect::<Vec<_>>(),
            ))
        }
        "array_length" => match one(&a) {
            V::Dyn(Value::Array(x)) => V::Long(x.len() as i64),
            _ => V::Null,
        },
        "iff" | "iif" => {
            arg_count(f, &a, 3, 3)?;
            if a[0].truthy() {
                a[1].clone()
            } else {
                a[2].clone()
            }
        }
        "case" => {
            if a.len().is_multiple_of(2) {
                return Err("case() needs an else value".into());
            }
            a.chunks(2)
                .find(|c| c.len() == 1 || c[0].truthy())
                .map(|c| c.last().cloned().unwrap_or(V::Null))
                .unwrap_or(V::Null)
        }
        "coalesce" => a
            .into_iter()
            .find(|v| !matches!(v, V::Null) && !matches!(v, V::Str(s) if s.is_empty()))
            .unwrap_or(V::Null),
        "isempty" => V::Bool(matches!(one(&a), V::Null) || one(&a).text().is_empty()),
        "isnotempty" => V::Bool(!matches!(one(&a), V::Null) && !one(&a).text().is_empty()),
        "isnull" => V::Bool(matches!(one(&a), V::Null)),
        "isnotnull" => V::Bool(!matches!(one(&a), V::Null)),
        "not" => match one(&a) {
            V::Bool(b) => V::Bool(!b),
            _ => V::Null,
        },
        "abs" => match one(&a) {
            V::Long(i) => V::Long(i.abs()),
            V::Span(s) => V::Span(s.abs()),
            v => v.num().map_or(V::Null, |x| V::Real(x.abs())),
        },
        "round" => {
            let p = match a.get(1).map(to_long) {
                Some(V::Long(p)) => p as i32,
                _ => 0,
            };
            let k = 10f64.powi(p);
            one(&a)
                .num()
                .map_or(V::Null, |x| V::Real((x * k).round() / k))
        }
        "startofday" => match one(&a) {
            V::Time(t) => V::Time(t.div_euclid(86400 * NS) * 86400 * NS),
            _ => V::Null,
        },
        other => return Err(format!("unknown function '{other}'")),
    })
}

fn member(base: V, key: V) -> V {
    let v = match base {
        V::Dyn(v) => v,
        V::Str(s) => match serde_json::from_str(&s) {
            Ok(v) => v,
            Err(_) => return V::Null,
        },
        _ => return V::Null,
    };
    let got = match (&v, key) {
        (Value::Object(o), k) => o.get(&k.text()).cloned(),
        (Value::Array(x), V::Long(i)) => {
            let i = if i < 0 { x.len() as i64 + i } else { i };
            usize::try_from(i).ok().and_then(|i| x.get(i)).cloned()
        }
        _ => None,
    };
    match got {
        None | Some(Value::Null) => V::Null,
        Some(Value::Object(o)) => V::Dyn(Value::Object(o)),
        Some(Value::Array(a)) => V::Dyn(Value::Array(a)),
        Some(other) => V::Dyn(other),
    }
}

/// Unwraps a scalar inside a dynamic value so it compares and computes like the scalar.
fn scalar(v: V) -> V {
    match v {
        V::Dyn(Value::String(s)) => V::Str(s),
        V::Dyn(Value::Bool(b)) => V::Bool(b),
        V::Dyn(Value::Number(n)) => n
            .as_i64()
            .map_or(V::Real(n.as_f64().unwrap_or(0.0)), V::Long),
        other => other,
    }
}

fn eval(e: &E, row: &[V], cx: &Ctx) -> Result<V, String> {
    Ok(match e {
        E::Lit(v) => v.clone(),
        E::Col(c) => cx
            .idx
            .get(c.as_str())
            .and_then(|i| row.get(*i))
            .cloned()
            .ok_or_else(|| format!("Failed to resolve scalar expression named '{c}'"))?,
        E::Neg(x) => match scalar(eval(x, row, cx)?) {
            V::Long(i) => V::Long(-i),
            V::Real(f) => V::Real(-f),
            V::Span(s) => V::Span(-s),
            _ => V::Null,
        },
        E::Member(b, k) => member(eval(b, row, cx)?, scalar(eval(k, row, cx)?)),
        E::Call(f, args) => {
            let vals = args
                .iter()
                .map(|x| eval(x, row, cx).map(scalar))
                .collect::<Result<Vec<_>, _>>()?;
            if AGGREGATES.contains(&f.as_str()) {
                return Err(format!("aggregate '{f}' is only valid in summarize"));
            }
            call(f, vals, cx.now)?
        }
        E::In(x, items, neg, ci) => {
            let v = scalar(eval(x, row, cx)?);
            let mut hit = false;
            for it in items {
                let w = eval(it, row, cx)?;
                let list = match w {
                    V::Dyn(Value::Array(a)) => a.iter().map(|j| V::from_json(j, Ty::Str)).collect(),
                    w => vec![scalar(w)],
                };
                hit |= list.iter().any(|w| {
                    if *ci {
                        v.text().to_lowercase() == w.text().to_lowercase()
                    } else {
                        cmp(&v, w) == Some(Ordering::Equal)
                    }
                });
            }
            V::Bool(hit != *neg)
        }
        E::Between(x, lo, hi, neg) => {
            let v = scalar(eval(x, row, cx)?);
            let (lo, hi) = (eval(lo, row, cx)?, eval(hi, row, cx)?);
            let inside = matches!(cmp(&v, &lo), Some(Ordering::Greater | Ordering::Equal))
                && matches!(cmp(&v, &hi), Some(Ordering::Less | Ordering::Equal));
            V::Bool(inside != *neg)
        }
        E::Bin(a, op, b) => {
            if op == "and" || op == "or" {
                let l = eval(a, row, cx)?.truthy();
                if (op == "and" && !l) || (op == "or" && l) {
                    return Ok(V::Bool(l));
                }
                return Ok(V::Bool(eval(b, row, cx)?.truthy()));
            }
            let (l, r) = (scalar(eval(a, row, cx)?), scalar(eval(b, row, cx)?));
            match op.as_str() {
                "==" => V::Bool(cmp(&l, &r) == Some(Ordering::Equal) && l != V::Null),
                "!=" => V::Bool(cmp(&l, &r) != Some(Ordering::Equal)),
                "=~" => V::Bool(l.text().to_lowercase() == r.text().to_lowercase()),
                "!~" => V::Bool(l.text().to_lowercase() != r.text().to_lowercase()),
                "<" => V::Bool(cmp(&l, &r) == Some(Ordering::Less)),
                ">" => V::Bool(cmp(&l, &r) == Some(Ordering::Greater)),
                "<=" => V::Bool(matches!(
                    cmp(&l, &r),
                    Some(Ordering::Less | Ordering::Equal)
                )),
                ">=" => V::Bool(matches!(
                    cmp(&l, &r),
                    Some(Ordering::Greater | Ordering::Equal)
                )),
                o if STRING_OPS.contains(&o) => V::Bool(string_op(o, &l, &r)),
                o => arith(o, l, r)?,
            }
        }
    })
}

const AGGREGATES: &[&str] = &[
    "count",
    "countif",
    "sum",
    "sumif",
    "avg",
    "avgif",
    "min",
    "max",
    "dcount",
    "make_list",
    "make_set",
    "any",
    "take_any",
    "percentile",
];

fn aggregate(e: &E, rows: &[&Vec<V>], cx: &Ctx) -> Result<V, String> {
    let E::Call(f, args) = e else {
        return Err("summarize expects an aggregation function such as count()".into());
    };
    let col = |i: usize| -> Result<Vec<V>, String> {
        let x = args
            .get(i)
            .ok_or_else(|| format!("function '{f}' needs an argument"))?;
        rows.iter().map(|r| eval(x, r, cx).map(scalar)).collect()
    };
    let pred =
        |i: usize| -> Result<Vec<bool>, String> { Ok(col(i)?.iter().map(V::truthy).collect()) };
    let sum = |vals: Vec<V>| -> V {
        let vals: Vec<V> = vals.into_iter().filter(|v| *v != V::Null).collect();
        if vals.iter().all(|v| matches!(v, V::Long(_))) {
            V::Long(vals.iter().map(|v| v.num().unwrap_or(0.0) as i64).sum())
        } else if vals.iter().all(|v| matches!(v, V::Span(_))) {
            V::Span(
                vals.iter()
                    .map(|v| if let V::Span(s) = v { *s } else { 0 })
                    .sum(),
            )
        } else {
            V::Real(vals.iter().filter_map(V::num).sum())
        }
    };
    let avg = |vals: Vec<V>| -> V {
        let n: Vec<f64> = vals.iter().filter_map(V::num).collect();
        if n.is_empty() {
            V::Null
        } else {
            V::Real(n.iter().sum::<f64>() / n.len() as f64)
        }
    };
    let pick = |vals: Vec<V>, want: Ordering| -> V {
        vals.into_iter()
            .filter(|v| *v != V::Null)
            .reduce(|a, b| if order(&b, &a) == want { b } else { a })
            .unwrap_or(V::Null)
    };
    let mask = |vals: Vec<V>, keep: Vec<bool>| -> Vec<V> {
        vals.into_iter()
            .zip(keep)
            .filter(|(_, k)| *k)
            .map(|(v, _)| v)
            .collect()
    };
    Ok(match f.as_str() {
        "count" => V::Long(rows.len() as i64),
        "countif" => V::Long(pred(0)?.into_iter().filter(|b| *b).count() as i64),
        "sum" => sum(col(0)?),
        "sumif" => sum(mask(col(0)?, pred(1)?)),
        "avg" => avg(col(0)?),
        "avgif" => avg(mask(col(0)?, pred(1)?)),
        "min" => pick(col(0)?, Ordering::Less),
        "max" => pick(col(0)?, Ordering::Greater),
        "dcount" => {
            let mut k: Vec<String> = col(0)?
                .iter()
                .filter(|v| **v != V::Null)
                .map(V::key)
                .collect();
            k.sort();
            k.dedup();
            V::Long(k.len() as i64)
        }
        "make_list" | "make_set" => {
            let mut out: Vec<Value> = vec![];
            for v in col(0)? {
                let j = match v {
                    V::Null => continue,
                    V::Dyn(j) => j,
                    other => other.to_json(),
                };
                if f == "make_list" || !out.contains(&j) {
                    out.push(j);
                }
            }
            V::Dyn(Value::Array(out))
        }
        "any" | "take_any" => col(0)?
            .into_iter()
            .find(|v| *v != V::Null)
            .unwrap_or(V::Null),
        "percentile" => {
            let p = match args.get(1) {
                Some(E::Lit(v)) => v.num().unwrap_or(50.0),
                _ => return Err("percentile() needs a literal percentage".into()),
            };
            let mut vals: Vec<V> = col(0)?.into_iter().filter(|v| *v != V::Null).collect();
            vals.sort_by(order);
            if vals.is_empty() {
                V::Null
            } else {
                let rank = ((p / 100.0) * vals.len() as f64).ceil() as usize;
                vals[rank.clamp(1, vals.len()) - 1].clone()
            }
        }
        other => return Err(format!("unknown aggregation function '{other}'")),
    })
}

fn infer(rows: &[Vec<V>], i: usize, default: Ty) -> Ty {
    rows.iter()
        .find_map(|r| r.get(i).and_then(V::ty))
        .unwrap_or(default)
}

fn project(t: &Table, items: &[(String, E)], op: &str, now: i64) -> Result<Table, String> {
    for (_, e) in items {
        check(t, e, op)?;
    }
    let cx = Ctx {
        idx: t.index(),
        now,
    };
    let rows = t
        .rows
        .iter()
        .map(|r| items.iter().map(|(_, e)| eval(e, r, &cx)).collect())
        .collect::<Result<Vec<Vec<V>>, _>>()?;
    let cols = items
        .iter()
        .enumerate()
        .map(|(i, (n, e))| {
            let declared = match e {
                E::Col(c) => cx.idx.get(c.as_str()).map(|j| t.cols[*j].1),
                _ => None,
            };
            (n.clone(), infer(&rows, i, declared.unwrap_or(Ty::Str)))
        })
        .collect();
    Ok(Table { cols, rows })
}

fn sort(t: &mut Table, keys: &[(E, bool)], now: i64) -> Result<(), String> {
    for (e, _) in keys {
        check(t, e, "sort")?;
    }
    let rows = std::mem::take(&mut t.rows);
    let cx = Ctx {
        idx: t.index(),
        now,
    };
    let mut keyed = rows
        .into_iter()
        .map(|r| {
            let k = keys
                .iter()
                .map(|(e, _)| eval(e, &r, &cx).map(scalar))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((k, r))
        })
        .collect::<Result<Vec<_>, String>>()?;
    keyed.sort_by(|(a, _), (b, _)| {
        for (i, (_, desc)) in keys.iter().enumerate() {
            let o = order(&a[i], &b[i]);
            let o = if *desc { o.reverse() } else { o };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    });
    t.rows = keyed.into_iter().map(|(_, r)| r).collect();
    Ok(())
}

fn group_by(
    t: &Table,
    aggs: &[(String, E)],
    by: &[(String, E)],
    now: i64,
) -> Result<Table, String> {
    for (_, e) in by.iter().chain(aggs) {
        check(t, e, "summarize")?;
    }
    let cx = Ctx {
        idx: t.index(),
        now,
    };
    let mut order_keys: Vec<(Vec<V>, Vec<&Vec<V>>)> = vec![];
    let mut seen: HashMap<String, usize> = HashMap::new();
    for r in &t.rows {
        let k = by
            .iter()
            .map(|(_, e)| eval(e, r, &cx).map(scalar))
            .collect::<Result<Vec<_>, _>>()?;
        let ks = k.iter().map(V::key).collect::<Vec<_>>().join("\u{1f}");
        match seen.get(&ks) {
            Some(i) => order_keys[*i].1.push(r),
            None => {
                seen.insert(ks, order_keys.len());
                order_keys.push((k, vec![r]));
            }
        }
    }
    if by.is_empty() && order_keys.is_empty() {
        order_keys.push((vec![], vec![]));
    }
    let rows = order_keys
        .iter()
        .map(|(k, rows)| {
            let mut out = k.clone();
            for (_, a) in aggs {
                out.push(aggregate(a, rows, &cx)?);
            }
            Ok(out)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let cols = by
        .iter()
        .chain(aggs)
        .enumerate()
        .map(|(i, (n, e))| {
            let default = match e {
                E::Call(f, _) if matches!(f.as_str(), "count" | "countif" | "dcount") => Ty::Long,
                E::Call(f, _) if f.starts_with("make_") => Ty::Dyn,
                E::Call(f, _) if f.starts_with("avg") => Ty::Real,
                E::Col(c) => cx.idx.get(c.as_str()).map_or(Ty::Str, |j| t.cols[*j].1),
                _ => Ty::Str,
            };
            (n.clone(), infer(&rows, i, default))
        })
        .collect();
    Ok(Table { cols, rows })
}

/// Runs a query; `load` returns a source table by name. `now` is in nanoseconds.
pub fn run(q: &Query, load: &dyn Fn(&str) -> Option<Table>, now: i64) -> Result<Table, String> {
    let mut t = Table::default();
    for name in &q.sources {
        let s = load(name).ok_or_else(|| {
            format!(
                "'{name}' could not be resolved: Failed to resolve table expression named '{name}'"
            )
        })?;
        t = union(t, s);
    }
    for op in &q.ops {
        t = match op {
            Op::Where(e) => {
                check(&t, e, "where")?;
                let cx = Ctx {
                    idx: t.index(),
                    now,
                };
                let mut keep = vec![];
                for r in &t.rows {
                    keep.push(eval(e, r, &cx)?.truthy());
                }
                let mut k = keep.into_iter();
                t.rows.retain(|_| k.next().unwrap_or(false));
                t
            }
            Op::Project(items) => project(&t, items, "project", now)?,
            Op::Extend(items) => {
                let added = project(&t, items, "extend", now)?;
                let mut out = t.clone();
                for (j, (name, ty)) in added.cols.iter().enumerate() {
                    let at = out.cols.iter().position(|(n, _)| n == name);
                    let i = at.unwrap_or_else(|| {
                        out.cols.push((name.clone(), *ty));
                        out.cols.len() - 1
                    });
                    out.cols[i].1 = *ty;
                    for (r, src) in out.rows.iter_mut().zip(&added.rows) {
                        if r.len() <= i {
                            r.push(V::Null);
                        }
                        r[i] = src[j].clone();
                    }
                }
                out
            }
            Op::ProjectAway(names) => {
                let items: Vec<(String, E)> = t
                    .cols
                    .iter()
                    .filter(|(n, _)| !names.contains(n))
                    .map(|(n, _)| (n.clone(), E::Col(n.clone())))
                    .collect();
                project(&t, &items, "project-away", now)?
            }
            Op::ProjectRename(pairs) => {
                for (new, old) in pairs {
                    let c = t.cols.iter_mut().find(|(n, _)| n == old).ok_or_else(|| {
                        format!("'project-rename' operator: Failed to resolve column '{old}'")
                    })?;
                    c.0 = new.clone();
                }
                t
            }
            Op::Take(n) => {
                t.rows.truncate(*n);
                t
            }
            Op::Top(n, keys) => {
                sort(&mut t, keys, now)?;
                t.rows.truncate(*n);
                t
            }
            Op::Sort(keys) => {
                sort(&mut t, keys, now)?;
                t
            }
            Op::Summarize(aggs, by) => group_by(&t, aggs, by, now)?,
            Op::Count => Table {
                cols: vec![("Count".into(), Ty::Long)],
                rows: vec![vec![V::Long(t.rows.len() as i64)]],
            },
            Op::Distinct(items) => {
                let p = project(&t, items, "distinct", now)?;
                let mut seen = std::collections::HashSet::new();
                let rows = p
                    .rows
                    .into_iter()
                    .filter(|r| {
                        seen.insert(r.iter().map(V::key).collect::<Vec<_>>().join("\u{1f}"))
                    })
                    .collect();
                Table { cols: p.cols, rows }
            }
        };
    }
    Ok(t)
}

fn union(a: Table, b: Table) -> Table {
    if a.cols.is_empty() {
        return b;
    }
    let mut cols = a.cols.clone();
    for c in &b.cols {
        if !cols.iter().any(|(n, _)| *n == c.0) {
            cols.push(c.clone());
        }
    }
    let widen = |t: &Table| -> Vec<Vec<V>> {
        let idx = t.index();
        t.rows
            .iter()
            .map(|r| {
                cols.iter()
                    .map(|(n, _)| idx.get(n.as_str()).map_or(V::Null, |i| r[*i].clone()))
                    .collect()
            })
            .collect()
    };
    let mut rows = widen(&a);
    rows.extend(widen(&b));
    Table { cols, rows }
}

/// The tables a query reads.
pub fn sources(q: &Query) -> &[String] {
    &q.sources
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_767_225_600 * NS; // 2026-01-01T00:00:00Z

    fn data() -> Table {
        Table::from_rows(&[
            json!({"TimeGenerated": "2025-12-31T23:50:00Z", "Computer": "web1", "Level": "Error", "Ms": 120, "Props": {"user": "bob", "tags": ["a"]}}),
            json!({"TimeGenerated": "2025-12-31T23:55:00Z", "Computer": "web2", "Level": "Info", "Ms": 30, "Props": {"user": "amy"}}),
            json!({"TimeGenerated": "2025-12-31T23:58:00Z", "Computer": "web1", "Level": "Info", "Ms": 45.5}),
            json!({"TimeGenerated": "2025-12-31T22:00:00Z", "Computer": "db1", "Level": "Warning", "Ms": 900}),
        ])
    }

    fn q(src: &str) -> Table {
        let t = data();
        run(
            &parse(src).unwrap(),
            &|n| (n == "Logs").then(|| t.clone()),
            NOW,
        )
        .unwrap()
    }

    fn col(t: &Table, name: &str) -> Vec<Value> {
        let i = t.cols.iter().position(|(n, _)| n == name).unwrap();
        t.rows.iter().map(|r| r[i].to_json()).collect()
    }

    #[test]
    fn filters_and_projections() {
        let t = q("Logs | where TimeGenerated > ago(30m) and Computer startswith 'WEB' | project Computer, Ms | order by Ms asc");
        assert_eq!(
            col(&t, "Computer"),
            [json!("web2"), json!("web1"), json!("web1")]
        );
        assert_eq!(t.cols[1], ("Ms".into(), Ty::Real));
        let t = q("Logs | where Level in ('Error', 'Warning') | extend Slow = Ms > 500 | project-away Props | take 5");
        assert_eq!(col(&t, "Slow"), [json!(false), json!(true)]);
        assert!(!t.cols.iter().any(|(n, _)| n == "Props"));
        let t = q("Logs | where Props.user == 'bob' or tostring(Props['user']) =~ 'AMY' | project U = Props.user, Tags = array_length(Props.tags)");
        assert_eq!(col(&t, "U"), [json!("bob"), json!("amy")]);
        assert_eq!(col(&t, "Tags"), [json!(1), Value::Null]);
        let t = q("Logs | where Level !has 'info' and Ms between (100 .. 1000) | top 1 by Ms");
        assert_eq!(col(&t, "Computer"), [json!("db1")]);
        let t = q("Logs | where TimeGenerated >= datetime(2025-12-31 23:55) | count");
        assert_eq!(col(&t, "Count"), [json!(2)]);
        let t = q("Logs | project-rename Host = Computer | distinct Host");
        assert_eq!(
            col(&t, "Host"),
            [json!("web1"), json!("web2"), json!("db1")]
        );
    }

    #[test]
    fn summaries() {
        let t = q("Logs | summarize count(), avg(Ms), Max = max(Ms), Hosts = dcount(Computer) by Level | sort by Level asc");
        assert_eq!(
            col(&t, "Level"),
            [json!("Error"), json!("Info"), json!("Warning")]
        );
        assert_eq!(col(&t, "count_"), [json!(1), json!(2), json!(1)]);
        assert_eq!(
            col(&t, "avg_Ms"),
            [json!(120.0), json!(37.75), json!(900.0)]
        );
        assert_eq!(col(&t, "Max"), [json!(120.0), json!(45.5), json!(900.0)]);
        let t = q("Logs | where TimeGenerated > ago(1h) | summarize n = count() by bin(TimeGenerated, 10m) | order by TimeGenerated asc");
        assert_eq!(col(&t, "TimeGenerated"), [json!("2025-12-31T23:50:00Z")]);
        assert_eq!(t.cols[0].1, Ty::Time);
        assert_eq!(col(&t, "n"), [json!(3)]);
        let t = q("Logs | where Computer == 'none' | summarize count()");
        assert_eq!(col(&t, "count_"), [json!(0)]);
        let t = q("Logs | summarize Users = make_set(Props.user), p = percentile(Ms, 50)");
        assert_eq!(col(&t, "Users"), [json!("[\"bob\",\"amy\"]")]);
        assert_eq!(col(&t, "p"), [json!(45.5)]);
    }

    #[test]
    fn errors() {
        let t = data();
        let load = |n: &str| (n == "Logs").then(|| t.clone());
        let run_err = |s: &str| run(&parse(s).unwrap(), &load, NOW).unwrap_err();
        assert!(run_err("Nope | take 1").contains("'Nope'"));
        assert!(run_err("Logs | where Missing == 1").contains("'Missing'"));
        assert!(parse("Logs | where x matches regex 'a'").is_err());
        assert!(parse("Logs | render timechart").is_err());
        assert!(parse("Logs | where 'unterminated").is_err());
        assert_eq!(
            parse_span_text("1.02:03:04.5"),
            Some(((86400 + 7384) * NS) + NS / 2)
        );
        assert_eq!(span_text(90 * NS + NS / 4), "00:01:30.2500000");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    use super::parse;

    #[test]
    fn deep_and_long_queries_are_refused() {
        for open in ["(", "-", "not(", "a["] {
            assert!(parse(&format!("t | where {}1", open.repeat(100_000))).is_err());
        }
        for tail in [" + 1", ".a", "[0]", " * 2"] {
            assert!(parse(&format!("t | where a{} > 0", tail.repeat(100_000))).is_err());
        }
    }

    #[test]
    fn the_largest_accepted_expressions_evaluate() {
        let table = || super::Table::from_rows(&[serde_json::json!({"a": 1})]);
        let parens = format!("t | where {}a{} == 1", "(".repeat(90), ")".repeat(90));
        let sum = format!("t | where a{} > 0", " + a".repeat(200));
        let any = format!("t | where {}", vec!["a == 1"; 20_000].join(" or "));
        for query in [parens, sum, any] {
            let q = parse(&query).unwrap();
            let out = super::run(&q, &|_| Some(table()), 0).unwrap();
            assert_eq!(out.rows.len(), 1);
        }
    }
}
