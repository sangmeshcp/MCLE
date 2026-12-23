//! A PromQL subset: selectors with `=`, `!=`, `=~`, `!~` matchers and `[range]`; `rate`,
//! `irate`, `increase`, `delta`, `*_over_time`, `abs`, `ceil`, `floor`, `round`, `vector`,
//! `time`; `sum`, `avg`, `min`, `max`, `count` with `by`/`without`; arithmetic and comparison
//! between vectors and scalars. Regular expressions support literals, `.`, classes, groups,
//! alternation and `*`, `+`, `?`.

use std::collections::{BTreeMap, BTreeSet};

pub type Labels = BTreeMap<String, String>;

pub const LOOKBACK_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Scalar(f64),
    Vector(Vec<(Labels, f64)>),
    Matrix(Vec<(Labels, Vec<(i64, f64)>)>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Matcher {
    pub label: String,
    pub op: &'static str,
    pub value: String,
}

impl Matcher {
    pub fn matches(&self, labels: &Labels) -> bool {
        let v = labels.get(&self.label).map_or("", String::as_str);
        match self.op {
            "=" => v == self.value,
            "!=" => v != self.value,
            "=~" => regex_match(&self.value, v),
            _ => !regex_match(&self.value, v),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Num(f64),
    Select(Vec<Matcher>, Option<i64>),
    Call(String, Vec<Expr>),
    Agg(String, Option<(bool, Vec<String>)>, Box<Expr>),
    Bin(Box<Expr>, String, Box<Expr>, bool),
    Neg(Box<Expr>),
}

/// Raw samples of every series a set of matchers selects, in `(start, end]`.
pub trait Source {
    fn select(&self, matchers: &[Matcher], start: i64, end: i64) -> Vec<(Labels, Vec<(i64, f64)>)>;
}

// ---------------------------------------------------------------------------------------------
// Regular expressions (fully anchored, as PromQL matchers are)

#[derive(Clone, Debug)]
enum Re {
    Char(char),
    Any,
    Class(Vec<(char, char)>, bool),
    Group(Vec<Vec<(Re, char)>>),
}

/// Patterns come from requests: their length and group nesting are bounded.
const MAX_PATTERN: usize = 1000;
const MAX_GROUPS: usize = 32;

fn re_parse(c: &[char], i: &mut usize, depth: usize) -> Result<Vec<Vec<(Re, char)>>, String> {
    if depth > MAX_GROUPS || c.len() > MAX_PATTERN {
        return Err("regular expression is too long or too deeply nested".into());
    }
    let mut alts = vec![vec![]];
    while *i < c.len() {
        let ch = c[*i];
        *i += 1;
        let atom = match ch {
            '|' => {
                alts.push(vec![]);
                continue;
            }
            ')' => {
                *i -= 1;
                break;
            }
            '(' => {
                if c.get(*i) == Some(&'?') && c.get(*i + 1) == Some(&':') {
                    *i += 2;
                }
                let g = re_parse(c, i, depth + 1)?;
                if c.get(*i) != Some(&')') {
                    return Err("unbalanced parenthesis in regex".into());
                }
                *i += 1;
                Re::Group(g)
            }
            '.' => Re::Any,
            '[' => {
                let neg = c.get(*i) == Some(&'^');
                if neg {
                    *i += 1;
                }
                let mut ranges = vec![];
                while *i < c.len() && c[*i] != ']' {
                    let mut a = c[*i];
                    if a == '\\' {
                        *i += 1;
                        a = *c.get(*i).ok_or("bad escape")?;
                    }
                    *i += 1;
                    if c.get(*i) == Some(&'-') && c.get(*i + 1).is_some_and(|x| *x != ']') {
                        ranges.push((a, c[*i + 1]));
                        *i += 2;
                    } else {
                        ranges.push((a, a));
                    }
                }
                if *i >= c.len() {
                    return Err("unterminated class in regex".into());
                }
                *i += 1;
                Re::Class(ranges, neg)
            }
            '\\' => {
                let e = *c.get(*i).ok_or("bad escape")?;
                *i += 1;
                match e {
                    'd' => Re::Class(vec![('0', '9')], false),
                    'w' => Re::Class(vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], false),
                    's' => Re::Class(vec![(' ', ' '), ('\t', '\t'), ('\n', '\n')], false),
                    other => Re::Char(other),
                }
            }
            '*' | '+' | '?' => return Err(format!("nothing to repeat before '{ch}'")),
            other => Re::Char(other),
        };
        let q = match c.get(*i) {
            Some(q @ ('*' | '+' | '?')) => {
                *i += 1;
                *q
            }
            _ => '1',
        };
        if let Some(last) = alts.last_mut() {
            last.push((atom, q));
        }
    }
    Ok(alts)
}

/// The positions where `r` can end, starting from any of `from`. Working on sets of positions
/// instead of backtracking keeps the time polynomial and the stack independent of the value.
fn re_one(r: &Re, s: &[char], from: &BTreeSet<usize>) -> BTreeSet<usize> {
    let step = |hit: &dyn Fn(char) -> bool| {
        from.iter()
            .filter(|at| s.get(**at).is_some_and(|c| hit(*c)))
            .map(|at| at + 1)
            .collect()
    };
    match r {
        Re::Char(c) => step(&|x| x == *c),
        Re::Any => step(&|_| true),
        Re::Class(ranges, neg) => {
            step(&|x| ranges.iter().any(|(a, b)| (a..=b).contains(&&x)) != *neg)
        }
        Re::Group(alts) => alts.iter().flat_map(|seq| re_seq(seq, s, from)).collect(),
    }
}

fn re_seq(seq: &[(Re, char)], s: &[char], from: &BTreeSet<usize>) -> BTreeSet<usize> {
    let mut at = from.clone();
    for (r, q) in seq {
        at = match q {
            '1' => re_one(r, s, &at),
            '?' => re_one(r, s, &at).into_iter().chain(at).collect(),
            q => {
                let mut reached = if *q == '+' {
                    BTreeSet::new()
                } else {
                    at.clone()
                };
                let mut frontier = at;
                while !frontier.is_empty() {
                    frontier = re_one(r, s, &frontier)
                        .difference(&reached)
                        .copied()
                        .collect();
                    reached.extend(&frontier);
                }
                reached
            }
        };
        if at.is_empty() {
            break;
        }
    }
    at
}

pub fn regex_match(pat: &str, v: &str) -> bool {
    let c: Vec<char> = pat.chars().collect();
    let mut i = 0;
    let Ok(alts) = re_parse(&c, &mut i, 0) else {
        return false;
    };
    let s: Vec<char> = v.chars().collect();
    Re::Group(alts).matches_all(&s)
}

impl Re {
    fn matches_all(&self, s: &[char]) -> bool {
        re_one(self, s, &BTreeSet::from([0])).contains(&s.len())
    }
}

pub fn regex_valid(pat: &str) -> bool {
    let c: Vec<char> = pat.chars().collect();
    let mut i = 0;
    re_parse(&c, &mut i, 0).is_ok() && i == c.len()
}

// ---------------------------------------------------------------------------------------------
// Parser

#[derive(Clone, Debug, PartialEq)]
enum T {
    Id(String),
    Str(String),
    Num(f64),
    Dur(i64),
    Sym(&'static str),
}

pub fn duration_ms(s: &str) -> Option<i64> {
    let mut total = 0i64;
    let mut num = String::new();
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_ascii_digit() {
            num.push(c[i]);
            i += 1;
            continue;
        }
        let unit = if c[i] == 'm' && c.get(i + 1) == Some(&'s') {
            i += 2;
            1
        } else {
            i += 1;
            match c[i - 1] {
                's' => 1000,
                'm' => 60_000,
                'h' => 3_600_000,
                'd' => 86_400_000,
                'w' => 604_800_000,
                'y' => 31_536_000_000,
                _ => return None,
            }
        };
        total += num.parse::<i64>().ok()? * unit;
        num.clear();
    }
    (num.is_empty() && total > 0).then_some(total)
}

const SYMS: &[&str] = &[
    "==", "!=", "=~", "!~", ">=", "<=", ">", "<", "=", "+", "-", "*", "/", "%", "(", ")", "{", "}",
    "[", "]", ",",
];

fn lex(src: &str) -> Result<Vec<T>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '"' || ch == '\'' || ch == '`' {
            let mut v = String::new();
            i += 1;
            while i < c.len() && c[i] != ch {
                if c[i] == '\\' && ch != '`' && i + 1 < c.len() {
                    i += 1;
                }
                v.push(c[i]);
                i += 1;
            }
            if i >= c.len() {
                return Err("unterminated string".into());
            }
            i += 1;
            out.push(T::Str(v));
        } else if ch.is_ascii_digit()
            || (ch == '.' && c.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let st = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '.') {
                i += 1;
            }
            let w: String = c[st..i].iter().collect();
            if out.last() == Some(&T::Sym("[")) || w.ends_with(|x: char| x.is_ascii_alphabetic()) {
                out.push(T::Dur(
                    duration_ms(&w).ok_or_else(|| format!("bad duration {w}"))?,
                ));
            } else {
                out.push(T::Num(w.parse().map_err(|_| format!("bad number {w}"))?));
            }
        } else if ch.is_alphabetic() || ch == '_' || ch == ':' {
            let st = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == ':') {
                i += 1;
            }
            out.push(T::Id(c[st..i].iter().collect()));
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            let s = SYMS
                .iter()
                .find(|s| two.starts_with(**s))
                .ok_or_else(|| format!("unexpected character '{ch}'"))?;
            out.push(T::Sym(s));
            i += s.len();
        }
    }
    Ok(out)
}

const AGGS: &[&str] = &["sum", "avg", "min", "max", "count"];
const RANGE_FNS: &[&str] = &[
    "rate",
    "irate",
    "increase",
    "delta",
    "avg_over_time",
    "sum_over_time",
    "min_over_time",
    "max_over_time",
    "count_over_time",
    "last_over_time",
];
const FNS: &[&str] = &["abs", "ceil", "floor", "round", "vector", "time"];

struct P {
    t: Vec<T>,
    i: usize,
    nesting: usize,
    operators: usize,
}

/// Parentheses, calls and prefix operators inside one another; each costs stack frames.
const MAX_NESTING: usize = 64;
/// Binary operators, which build a tree as tall as the chain is long.
const MAX_OPERATORS: usize = 200;

impl P {
    fn nested(&mut self, f: fn(&mut Self) -> Result<Expr, String>) -> Result<Expr, String> {
        if self.nesting == MAX_NESTING {
            return Err("the query is nested too deeply".into());
        }
        self.nesting += 1;
        let out = f(self);
        self.nesting -= 1;
        out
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
    fn sym(&mut self, s: &str) -> bool {
        let hit = matches!(self.peek(), Some(T::Sym(x)) if *x == s);
        if hit {
            self.i += 1;
        }
        hit
    }
    fn id(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(T::Id(x)) if x == w);
        if hit {
            self.i += 1;
        }
        hit
    }
    fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.sym(s) {
            Ok(())
        } else {
            Err(format!("expected '{s}', found {:?}", self.peek()))
        }
    }
    fn labels(&mut self) -> Result<Vec<String>, String> {
        self.expect("(")?;
        let mut out = vec![];
        while let Some(T::Id(w)) = self.peek().cloned() {
            self.i += 1;
            out.push(w);
            if !self.sym(",") {
                break;
            }
        }
        self.expect(")")?;
        Ok(out)
    }

    fn expr(&mut self) -> Result<Expr, String> {
        self.nested(Self::comparison)
    }
    fn comparison(&mut self) -> Result<Expr, String> {
        let l = self.add()?;
        for op in ["==", "!=", ">=", "<=", ">", "<"] {
            if self.sym(op) {
                let keep = self.id("bool");
                return Ok(Expr::Bin(
                    Box::new(l),
                    op.into(),
                    Box::new(self.add()?),
                    keep,
                ));
            }
        }
        Ok(l)
    }
    fn add(&mut self) -> Result<Expr, String> {
        let mut e = self.mul()?;
        loop {
            let op = if self.sym("+") {
                "+"
            } else if self.sym("-") {
                "-"
            } else {
                return Ok(e);
            };
            self.operator()?;
            e = Expr::Bin(Box::new(e), op.into(), Box::new(self.mul()?), false);
        }
    }
    fn mul(&mut self) -> Result<Expr, String> {
        let mut e = self.unary()?;
        loop {
            let op = ["*", "/", "%"].into_iter().find(|s| self.sym(s));
            let Some(op) = op else { return Ok(e) };
            self.operator()?;
            e = Expr::Bin(Box::new(e), op.into(), Box::new(self.unary()?), false);
        }
    }
    fn unary(&mut self) -> Result<Expr, String> {
        if self.sym("-") {
            return Ok(Expr::Neg(Box::new(self.nested(Self::unary)?)));
        }
        self.atom()
    }
    fn atom(&mut self) -> Result<Expr, String> {
        match self.peek().cloned() {
            Some(T::Num(n)) => {
                self.i += 1;
                Ok(Expr::Num(n))
            }
            Some(T::Sym("(")) => {
                self.i += 1;
                let e = self.expr()?;
                self.expect(")")?;
                Ok(e)
            }
            Some(T::Sym("{")) => self.selector(None),
            Some(T::Id(w)) if AGGS.contains(&w.as_str()) => {
                self.i += 1;
                let mut grouping = self.grouping()?;
                self.expect("(")?;
                let inner = self.expr()?;
                self.expect(")")?;
                if grouping.is_none() {
                    grouping = self.grouping()?;
                }
                Ok(Expr::Agg(w, grouping, Box::new(inner)))
            }
            Some(T::Id(w))
                if matches!(self.t.get(self.i + 1), Some(T::Sym("(")))
                    && (RANGE_FNS.contains(&w.as_str()) || FNS.contains(&w.as_str())) =>
            {
                self.i += 2;
                let mut args = vec![];
                if !self.sym(")") {
                    loop {
                        args.push(self.expr()?);
                        if !self.sym(",") {
                            break;
                        }
                    }
                    self.expect(")")?;
                }
                if RANGE_FNS.contains(&w.as_str())
                    && !matches!(args.first(), Some(Expr::Select(_, Some(_))))
                {
                    return Err(format!("{w}() expects a range vector"));
                }
                Ok(Expr::Call(w, args))
            }
            Some(T::Id(w)) if matches!(self.t.get(self.i + 1), Some(T::Sym("("))) => {
                Err(format!("unknown function {w}()"))
            }
            Some(T::Id(w)) => {
                self.i += 1;
                self.selector(Some(w))
            }
            other => Err(format!("unexpected {other:?}")),
        }
    }
    fn grouping(&mut self) -> Result<Option<(bool, Vec<String>)>, String> {
        if self.id("by") {
            return Ok(Some((true, self.labels()?)));
        }
        if self.id("without") {
            return Ok(Some((false, self.labels()?)));
        }
        Ok(None)
    }
    fn selector(&mut self, name: Option<String>) -> Result<Expr, String> {
        let mut ms = vec![];
        if let Some(n) = name {
            ms.push(Matcher {
                label: "__name__".into(),
                op: "=",
                value: n,
            });
        }
        if self.sym("{") {
            while let Some(T::Id(l)) = self.peek().cloned() {
                self.i += 1;
                let op = ["=~", "!~", "!=", "="]
                    .into_iter()
                    .find(|o| self.sym(o))
                    .ok_or("expected a label matcher operator")?;
                let Some(T::Str(v)) = self.peek().cloned() else {
                    return Err("expected a quoted label value".into());
                };
                self.i += 1;
                if op.contains('~') && !regex_valid(&v) {
                    return Err(format!("invalid regular expression {v:?}"));
                }
                ms.push(Matcher {
                    label: l,
                    op,
                    value: v,
                });
                if !self.sym(",") {
                    break;
                }
            }
            self.expect("}")?;
        }
        if ms.iter().all(|m| m.op != "=" || m.value.is_empty()) {
            return Err("vector selector must contain at least one non-empty matcher".into());
        }
        let range = if self.sym("[") {
            let Some(T::Dur(d)) = self.peek().cloned() else {
                return Err("expected a duration".into());
            };
            self.i += 1;
            self.expect("]")?;
            Some(d)
        } else {
            None
        };
        Ok(Expr::Select(ms, range))
    }
}

pub fn parse(src: &str) -> Result<Expr, String> {
    let mut p = P {
        t: lex(src)?,
        i: 0,
        nesting: 0,
        operators: 0,
    };
    let e = p.expr()?;
    if p.i != p.t.len() {
        return Err(format!("unexpected {:?}", p.t[p.i]));
    }
    Ok(e)
}

// ---------------------------------------------------------------------------------------------
// Evaluation

fn drop_name(mut l: Labels) -> Labels {
    l.remove("__name__");
    l
}

fn increase(pts: &[(i64, f64)]) -> f64 {
    pts.windows(2)
        .map(|w| {
            if w[1].1 >= w[0].1 {
                w[1].1 - w[0].1
            } else {
                w[1].1
            }
        })
        .sum()
}

fn range_fn(f: &str, pts: &[(i64, f64)], range_ms: i64) -> Option<f64> {
    let vals = || pts.iter().map(|p| p.1);
    Some(match f {
        "rate" if pts.len() >= 2 => increase(pts) / (range_ms as f64 / 1000.0),
        "increase" if pts.len() >= 2 => increase(pts),
        "delta" if pts.len() >= 2 => pts[pts.len() - 1].1 - pts[0].1,
        "irate" if pts.len() >= 2 => {
            let (a, b) = (pts[pts.len() - 2], pts[pts.len() - 1]);
            let d = if b.1 >= a.1 { b.1 - a.1 } else { b.1 };
            d / ((b.0 - a.0).max(1) as f64 / 1000.0)
        }
        "avg_over_time" if !pts.is_empty() => vals().sum::<f64>() / pts.len() as f64,
        "sum_over_time" => vals().sum(),
        "min_over_time" if !pts.is_empty() => vals().fold(f64::INFINITY, f64::min),
        "max_over_time" if !pts.is_empty() => vals().fold(f64::NEG_INFINITY, f64::max),
        "count_over_time" if !pts.is_empty() => pts.len() as f64,
        "last_over_time" => pts.last()?.1,
        _ => return None,
    })
}

fn arith(op: &str, a: f64, b: f64) -> Option<f64> {
    Some(match op {
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        "/" => a / b,
        "%" => a % b,
        "==" => f64::from(u8::from(a == b)),
        "!=" => f64::from(u8::from(a != b)),
        ">" => f64::from(u8::from(a > b)),
        "<" => f64::from(u8::from(a < b)),
        ">=" => f64::from(u8::from(a >= b)),
        "<=" => f64::from(u8::from(a <= b)),
        _ => return None,
    })
}

fn is_cmp(op: &str) -> bool {
    matches!(op, "==" | "!=" | ">" | "<" | ">=" | "<=")
}

fn vector(v: Val, what: &str) -> Result<Vec<(Labels, f64)>, String> {
    match v {
        Val::Vector(v) => Ok(v),
        Val::Scalar(s) => Ok(vec![(Labels::new(), s)]),
        Val::Matrix(_) => Err(format!(
            "{what} expects an instant vector, not a range vector"
        )),
    }
}

pub fn eval(e: &Expr, src: &dyn Source, t: i64) -> Result<Val, String> {
    Ok(match e {
        Expr::Num(n) => Val::Scalar(*n),
        Expr::Neg(x) => match eval(x, src, t)? {
            Val::Scalar(s) => Val::Scalar(-s),
            v => Val::Vector(
                vector(v, "-")?
                    .into_iter()
                    .map(|(l, x)| (drop_name(l), -x))
                    .collect(),
            ),
        },
        Expr::Select(ms, None) => Val::Vector(
            src.select(ms, t - LOOKBACK_MS, t)
                .into_iter()
                .filter_map(|(l, pts)| pts.last().map(|p| (l, p.1)))
                .collect(),
        ),
        Expr::Select(ms, Some(r)) => Val::Matrix(src.select(ms, t - r, t)),
        Expr::Call(f, args) => match (f.as_str(), args.first()) {
            ("time", _) => Val::Scalar(t as f64 / 1000.0),
            ("vector", Some(a)) => match eval(a, src, t)? {
                Val::Scalar(s) => Val::Vector(vec![(Labels::new(), s)]),
                _ => return Err("vector() expects a scalar".into()),
            },
            (f, Some(Expr::Select(ms, Some(r)))) if RANGE_FNS.contains(&f) => Val::Vector(
                src.select(ms, t - r, t)
                    .into_iter()
                    .filter_map(|(l, pts)| range_fn(f, &pts, *r).map(|v| (drop_name(l), v)))
                    .collect(),
            ),
            (f, Some(a)) => {
                let op: fn(f64) -> f64 = match f {
                    "abs" => f64::abs,
                    "ceil" => f64::ceil,
                    "floor" => f64::floor,
                    _ => f64::round,
                };
                Val::Vector(
                    vector(eval(a, src, t)?, f)?
                        .into_iter()
                        .map(|(l, v)| (drop_name(l), op(v)))
                        .collect(),
                )
            }
            (f, None) => return Err(format!("{f}() needs an argument")),
        },
        Expr::Agg(f, grouping, inner) => {
            let v = vector(eval(inner, src, t)?, f)?;
            let mut groups: Vec<(Labels, Vec<f64>)> = vec![];
            for (l, x) in v {
                let key: Labels = match grouping {
                    Some((true, keep)) => l.into_iter().filter(|(k, _)| keep.contains(k)).collect(),
                    Some((false, drop)) => drop_name(l)
                        .into_iter()
                        .filter(|(k, _)| !drop.contains(k))
                        .collect(),
                    None => Labels::new(),
                };
                match groups.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, xs)) => xs.push(x),
                    None => groups.push((key, vec![x])),
                }
            }
            Val::Vector(
                groups
                    .into_iter()
                    .map(|(k, xs)| {
                        let v = match f.as_str() {
                            "sum" => xs.iter().sum(),
                            "avg" => xs.iter().sum::<f64>() / xs.len() as f64,
                            "min" => xs.iter().copied().fold(f64::INFINITY, f64::min),
                            "max" => xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                            _ => xs.len() as f64,
                        };
                        (k, v)
                    })
                    .collect(),
            )
        }
        Expr::Bin(a, op, b, keep_bool) => {
            let (l, r) = (eval(a, src, t)?, eval(b, src, t)?);
            let filter = is_cmp(op) && !keep_bool;
            match (l, r) {
                (Val::Scalar(x), Val::Scalar(y)) => {
                    if filter {
                        return Err("comparisons between scalars must use the bool modifier".into());
                    }
                    Val::Scalar(arith(op, x, y).unwrap_or(f64::NAN))
                }
                (Val::Vector(v), Val::Scalar(s)) | (Val::Scalar(s), Val::Vector(v))
                    if !matches!(**a, Expr::Num(_)) || !filter =>
                {
                    let scalar_left = matches!(eval(a, src, t)?, Val::Scalar(_));
                    Val::Vector(
                        v.into_iter()
                            .filter_map(|(l, x)| {
                                let (p, q) = if scalar_left { (s, x) } else { (x, s) };
                                let r = arith(op, p, q)?;
                                if filter {
                                    (r == 1.0).then_some((l, x))
                                } else {
                                    Some((drop_name(l), r))
                                }
                            })
                            .collect(),
                    )
                }
                (l, r) => {
                    let (lv, rv) = (vector(l, op)?, vector(r, op)?);
                    Val::Vector(
                        lv.into_iter()
                            .filter_map(|(l, x)| {
                                let key = drop_name(l.clone());
                                let (_, y) =
                                    rv.iter().find(|(m, _)| drop_name(m.clone()) == key)?;
                                let r = arith(op, x, *y)?;
                                if filter {
                                    (r == 1.0).then_some((l, x))
                                } else {
                                    Some((key, r))
                                }
                            })
                            .collect(),
                    )
                }
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Mem(Vec<(Labels, Vec<(i64, f64)>)>);

    impl Source for Mem {
        fn select(&self, ms: &[Matcher], start: i64, end: i64) -> Vec<(Labels, Vec<(i64, f64)>)> {
            self.0
                .iter()
                .filter(|(l, _)| ms.iter().all(|m| m.matches(l)))
                .map(|(l, p)| {
                    (
                        l.clone(),
                        p.iter()
                            .filter(|x| x.0 > start && x.0 <= end)
                            .copied()
                            .collect(),
                    )
                })
                .filter(|(_, p): &(Labels, Vec<(i64, f64)>)| !p.is_empty())
                .collect()
        }
    }

    fn labels(pairs: &[(&str, &str)]) -> Labels {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn data() -> Mem {
        Mem(vec![
            (
                labels(&[
                    ("__name__", "http_requests_total"),
                    ("job", "api"),
                    ("code", "200"),
                ]),
                vec![(0, 0.0), (30_000, 30.0), (60_000, 60.0)],
            ),
            (
                labels(&[
                    ("__name__", "http_requests_total"),
                    ("job", "api"),
                    ("code", "500"),
                ]),
                vec![(0, 0.0), (60_000, 6.0)],
            ),
            (
                labels(&[
                    ("__name__", "http_requests_total"),
                    ("job", "web"),
                    ("code", "200"),
                ]),
                vec![(0, 10.0), (60_000, 5.0)],
            ),
        ])
    }

    fn run(q: &str) -> Val {
        eval(&parse(q).unwrap(), &data(), 60_000).unwrap()
    }

    #[test]
    fn queries() {
        let Val::Vector(v) = run(r#"http_requests_total{job="api",code=~"2.."}"#) else {
            panic!()
        };
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].1, 60.0);
        let Val::Vector(v) = run("sum by (job) (rate(http_requests_total[2m]))") else {
            panic!()
        };
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, labels(&[("job", "api")]));
        assert!((v[0].1 - 0.55).abs() < 1e-9 && (v[1].1 - 5.0 / 120.0).abs() < 1e-9);
        let Val::Vector(v) = run(r#"increase(http_requests_total{job="web"}[2m])"#) else {
            panic!()
        };
        assert_eq!(v[0].1, 5.0);
        let Val::Vector(v) = run("http_requests_total > 10") else {
            panic!()
        };
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0["__name__"], "http_requests_total");
        let Val::Vector(v) = run(r#"count(http_requests_total{code!~"5.*"}) * 2"#) else {
            panic!()
        };
        assert_eq!(v[0].1, 4.0);
        assert!(matches!(run("http_requests_total[1m]"), Val::Matrix(m) if m.len() == 3));
        assert_eq!(run("1 + 2 * 3"), Val::Scalar(7.0));
        assert!(parse("rate(http_requests_total)").is_err());
        assert!(parse(r#"{job=""}"#).is_err());
        assert!(parse("histogram_quantile(0.9, x)").is_err());
        assert!(regex_match("(api|web)-[0-9]+", "web-12") && !regex_match("api", "api2"));
        assert!(regex_match(".*", "") && regex_match("a?b+c*", "bbb"));
        assert_eq!(duration_ms("1h30m"), Some(5_400_000));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    use super::{parse, regex_match, regex_valid};

    #[test]
    fn deep_queries_and_patterns_are_refused() {
        for open in ["(", "-", "abs("] {
            assert!(parse(&format!("{}a", open.repeat(100_000))).is_err());
        }
        assert!(parse(&format!("a{}", " + a".repeat(100_000))).is_err());
        assert!(parse(&format!("{}a{}", "(".repeat(60), ")".repeat(60))).is_ok());
        assert!(!regex_valid(&"(".repeat(100_000)));
        let long = "a".repeat(100_000);
        assert!(regex_match("a*", &long));
        assert!(!regex_match("(a*)*b", &"a".repeat(2_000)));
        assert!(regex_match("(a|ab)+c?", "abaab"));
    }
}
