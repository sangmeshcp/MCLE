//! Log queries over records `{"metadata": {…}, "labels": {…}, "userData": {…}}`.
//!
//! Lucene: `field:value`, `field:"phrase"`, `field:*wild*`, `field:>10`, bare terms (searched in
//! the user data), `AND`, `OR`, `NOT`/`-`, parentheses and implicit `AND`. Fields name the user
//! data (`level`, `req.path`) or a label (`applicationname`, `subsystemname`).
//!
//! DataPrime: `source logs | filter <cond> | orderby <path> [asc|desc] | limit <n>`, with
//! `$d.`, `$l.` and `$m.` paths, `==`, `!=`, `<`, `<=`, `>`, `>=`, `&&`/`and`, `||`/`or`,
//! `!`/`not`, parentheses and the `contains`, `startsWith` and `endsWith` methods.

use serde_json::Value;
use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq)]
pub enum Cond {
    All,
    Text(String),
    Cmp(Vec<String>, String, String),
    Method(Vec<String>, String, String),
    Not(Box<Cond>),
    And(Box<Cond>, Box<Cond>),
    Or(Box<Cond>, Box<Cond>),
}

#[derive(Debug)]
pub struct Query {
    pub cond: Cond,
    pub order: Option<(Vec<String>, bool)>,
    pub limit: Option<usize>,
}

const SEVERITIES: [&str; 6] = ["debug", "verbose", "info", "warning", "error", "critical"];

fn severity_rank(s: &str) -> Option<usize> {
    let s = s.to_ascii_lowercase();
    SEVERITIES
        .iter()
        .position(|x| *x == s || (s == "warn" && *x == "warning"))
}

fn select<'a>(r: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(r, |v, k| v.get(k))
}

/// A Lucene field: the user data, else a label, else metadata.
fn lucene_field(r: &Value, path: &[String]) -> Option<Value> {
    let lower = path.join(".").to_ascii_lowercase();
    select(&r["userData"], path)
        .or_else(|| r["labels"].get(&lower))
        .or_else(|| r["metadata"].get(&lower))
        .cloned()
}

fn dataprime_field(r: &Value, path: &[String]) -> Option<Value> {
    let (root, rest) = match path.first().map(String::as_str) {
        Some("$d") => ("userData", &path[1..]),
        Some("$l") => ("labels", &path[1..]),
        Some("$m") => ("metadata", &path[1..]),
        _ => ("userData", path),
    };
    let lowered: Vec<String> = if root == "userData" {
        rest.to_vec()
    } else {
        rest.iter().map(|k| k.to_ascii_lowercase()).collect()
    };
    select(&r[root], &lowered).cloned()
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

fn glob(pat: &str, v: &str) -> bool {
    let mut parts = pat.split('*');
    let Some(mut rest) = parts.next().and_then(|p| v.strip_prefix(p)) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for p in parts {
        let Some(at) = rest.find(p) else {
            return false;
        };
        rest = &rest[at + p.len()..];
    }
    rest.ends_with(last)
}

fn compare(have: &Value, want: &str, sev: bool) -> Option<Ordering> {
    if sev {
        return severity_rank(&text(have))?.partial_cmp(&severity_rank(want)?);
    }
    match (
        have.as_f64().or_else(|| text(have).parse().ok()),
        want.parse::<f64>(),
    ) {
        (Some(a), Ok(b)) => a.partial_cmp(&b),
        _ => Some(text(have).to_lowercase().cmp(&want.to_lowercase())),
    }
}

fn search(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s.to_lowercase().contains(needle),
        Value::Array(a) => a.iter().any(|x| search(x, needle)),
        Value::Object(m) => m.values().any(|x| search(x, needle)),
        other => other.to_string().contains(needle),
    }
}

impl Cond {
    fn eval(&self, r: &Value, field: &dyn Fn(&Value, &[String]) -> Option<Value>) -> bool {
        match self {
            Cond::All => true,
            Cond::Text(t) => search(&r["userData"], &t.to_lowercase()),
            Cond::Not(c) => !c.eval(r, field),
            Cond::And(a, b) => a.eval(r, field) && b.eval(r, field),
            Cond::Or(a, b) => a.eval(r, field) || b.eval(r, field),
            Cond::Method(path, m, arg) => field(r, path).is_some_and(|v| {
                let (h, n) = (text(&v), arg.as_str());
                match m.as_str() {
                    "contains" => h.contains(n),
                    "startsWith" => h.starts_with(n),
                    _ => h.ends_with(n),
                }
            }),
            Cond::Cmp(path, op, want) => {
                let Some(have) = field(r, path) else {
                    return op == "!=";
                };
                if want.contains('*') && (op == "=" || op == "!=") {
                    return glob(&want.to_lowercase(), &text(&have).to_lowercase()) == (op == "=");
                }
                let sev = path
                    .last()
                    .is_some_and(|k| k.eq_ignore_ascii_case("severity"));
                let Some(o) = compare(&have, want, sev) else {
                    return op == "!=";
                };
                match op.as_str() {
                    "=" => o.is_eq(),
                    "!=" => o.is_ne(),
                    "<" => o.is_lt(),
                    "<=" => o.is_le(),
                    ">" => o.is_gt(),
                    _ => o.is_ge(),
                }
            }
        }
    }
}

pub struct Compiled {
    q: Query,
    dataprime: bool,
}

impl Compiled {
    pub fn matches(&self, r: &Value) -> bool {
        if self.dataprime {
            self.q.cond.eval(r, &dataprime_field)
        } else {
            self.q.cond.eval(r, &lucene_field)
        }
    }

    pub fn order(&self, hits: &mut [Value]) {
        let Some((path, desc)) = &self.q.order else {
            return;
        };
        hits.sort_by(|a, b| {
            let (x, y) = (dataprime_field(a, path), dataprime_field(b, path));
            let o = match (
                x.as_ref().and_then(Value::as_f64),
                y.as_ref().and_then(Value::as_f64),
            ) {
                (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
                _ => x.map(|v| text(&v)).cmp(&y.map(|v| text(&v))),
            };
            if *desc {
                o.reverse()
            } else {
                o
            }
        });
    }

    pub fn limit(&self) -> Option<usize> {
        self.q.limit
    }
}

#[derive(Clone, Debug, PartialEq)]
enum T {
    W(String),
    S(String),
    Sym(&'static str),
}

fn lex(src: &str, syms: &[&'static str]) -> Result<Vec<T>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '"' || ch == '\'' {
            let mut v = String::new();
            i += 1;
            while i < c.len() && c[i] != ch {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                }
                v.push(c[i]);
                i += 1;
            }
            if i >= c.len() {
                return Err("unterminated string".into());
            }
            i += 1;
            out.push(T::S(v));
            continue;
        }
        let rest: String = c[i..(i + 2).min(c.len())].iter().collect();
        let joined = i > 0 && !c[i - 1].is_whitespace() && c[i - 1] != '(';
        if let Some(s) = syms
            .iter()
            .find(|s| rest.starts_with(**s) && !(joined && matches!(**s, "-" | "+")))
        {
            out.push(T::Sym(s));
            i += s.len();
            continue;
        }
        let st = i;
        while i < c.len()
            && !c[i].is_whitespace()
            && (matches!(c[i], '-' | '+') || !syms.iter().any(|s| s.starts_with(c[i])))
            && c[i] != '"'
            && c[i] != '\''
        {
            i += 1;
        }
        if st == i {
            return Err(format!("unexpected '{ch}'"));
        }
        out.push(T::W(c[st..i].iter().collect()));
    }
    Ok(out)
}

struct P {
    t: Vec<T>,
    i: usize,
    nesting: usize,
}

/// Negations and parentheses inside one another; each costs a stack frame.
const MAX_NESTING: usize = 64;

impl P {
    fn peek(&self) -> Option<&T> {
        self.t.get(self.i)
    }
    fn word(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(T::W(x)) if x.eq_ignore_ascii_case(w));
        if hit {
            self.i += 1;
        }
        hit
    }
    fn sym(&mut self, s: &str) -> bool {
        let hit = matches!(self.peek(), Some(T::Sym(x)) if *x == s);
        if hit {
            self.i += 1;
        }
        hit
    }
    fn value(&mut self) -> Result<String, String> {
        match self.t.get(self.i).cloned() {
            Some(T::W(w) | T::S(w)) => {
                self.i += 1;
                Ok(w)
            }
            other => Err(format!("expected a value, found {other:?}")),
        }
    }

    // ----- Lucene

    fn l_or(&mut self) -> Result<Cond, String> {
        let mut terms = vec![self.l_and()?];
        while self.word("OR") || self.sym("||") {
            terms.push(self.l_and()?);
        }
        let join = |a, b| Cond::Or(Box::new(a), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "empty expression".into())
    }
    fn l_and(&mut self) -> Result<Cond, String> {
        let mut terms = vec![self.l_unary()?];
        loop {
            if self.word("AND") || self.sym("&&") {
            } else if self.peek().is_none()
                || matches!(self.peek(), Some(T::W(w)) if w.eq_ignore_ascii_case("OR"))
                || matches!(self.peek(), Some(T::Sym(")" | "||")))
            {
                let join = |a, b| Cond::And(Box::new(a), Box::new(b));
                return balanced(terms, &join).ok_or_else(|| "empty expression".into());
            }
            terms.push(self.l_unary()?);
        }
    }
    /// Every recursion in this grammar passes through here.
    fn l_unary(&mut self) -> Result<Cond, String> {
        if self.nesting == MAX_NESTING {
            return Err("the query is nested too deeply".into());
        }
        self.nesting += 1;
        let out = self.l_primary();
        self.nesting -= 1;
        out
    }
    fn l_primary(&mut self) -> Result<Cond, String> {
        if self.word("NOT") || self.sym("-") || self.sym("!") {
            return Ok(Cond::Not(Box::new(self.l_unary()?)));
        }
        self.sym("+");
        if self.sym("(") {
            let c = self.l_or()?;
            if !self.sym(")") {
                return Err("expected ')'".into());
            }
            return Ok(c);
        }
        match self.t.get(self.i).cloned() {
            Some(T::S(s)) => {
                self.i += 1;
                Ok(Cond::Text(s))
            }
            Some(T::W(w)) => {
                self.i += 1;
                if !self.sym(":") {
                    return Ok(if w == "*" { Cond::All } else { Cond::Text(w) });
                }
                let op = [">=", "<=", ">", "<"]
                    .into_iter()
                    .find(|o| self.sym(o))
                    .unwrap_or("=");
                let v = self.value()?;
                Ok(Cond::Cmp(
                    w.split('.').map(str::to_string).collect(),
                    op.into(),
                    v,
                ))
            }
            other => Err(format!("unexpected {other:?}")),
        }
    }

    // ----- DataPrime

    fn d_or(&mut self) -> Result<Cond, String> {
        let mut terms = vec![self.d_and()?];
        while self.sym("||") || self.word("or") {
            terms.push(self.d_and()?);
        }
        let join = |a, b| Cond::Or(Box::new(a), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "empty expression".into())
    }
    fn d_and(&mut self) -> Result<Cond, String> {
        let mut terms = vec![self.d_unary()?];
        while self.sym("&&") || self.word("and") {
            terms.push(self.d_unary()?);
        }
        let join = |a, b| Cond::And(Box::new(a), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "empty expression".into())
    }
    /// Every recursion in this grammar passes through here.
    fn d_unary(&mut self) -> Result<Cond, String> {
        if self.nesting == MAX_NESTING {
            return Err("the query is nested too deeply".into());
        }
        self.nesting += 1;
        let out = self.d_primary();
        self.nesting -= 1;
        out
    }
    fn d_primary(&mut self) -> Result<Cond, String> {
        if self.sym("!") || self.word("not") {
            return Ok(Cond::Not(Box::new(self.d_unary()?)));
        }
        if self.sym("(") {
            let c = self.d_or()?;
            if !self.sym(")") {
                return Err("expected ')'".into());
            }
            return Ok(c);
        }
        let path = self.d_path()?;
        if let Some(T::W(m)) = path.last().map(|l| T::W(l.clone())) {
            if matches!(m.as_str(), "contains" | "startsWith" | "endsWith") && self.sym("(") {
                let arg = self.value()?;
                if !self.sym(")") {
                    return Err("expected ')'".into());
                }
                return Ok(Cond::Method(path[..path.len() - 1].to_vec(), m, arg));
            }
        }
        for op in ["==", "!=", "<=", ">=", "<", ">"] {
            if self.sym(op) {
                let op = if op == "==" { "=" } else { op };
                return Ok(Cond::Cmp(path, op.into(), self.value()?));
            }
        }
        Err(format!("expected a comparison after {}", path.join(".")))
    }
    fn d_path(&mut self) -> Result<Vec<String>, String> {
        match self.t.get(self.i).cloned() {
            Some(T::W(w)) => {
                self.i += 1;
                Ok(w.split('.').map(str::to_string).collect())
            }
            other => Err(format!("expected a field, found {other:?}")),
        }
    }
}

const LUCENE_SYMS: &[&str] = &[
    "&&", "||", ">=", "<=", "(", ")", ":", ">", "<", "-", "+", "!",
];
const DP_SYMS: &[&str] = &[
    "&&", "||", "==", "!=", ">=", "<=", "(", ")", "|", ">", "<", "!", ",",
];

/// Joins an `and` or `or` chain into a tree of logarithmic height, keeping the order, so that a
/// long chain can be evaluated and dropped without deep recursion.
fn balanced<T>(mut terms: Vec<T>, join: &dyn Fn(T, T) -> T) -> Option<T> {
    if terms.len() < 2 {
        return terms.pop();
    }
    let right = terms.split_off(terms.len().div_ceil(2));
    Some(join(balanced(terms, join)?, balanced(right, join)?))
}

pub fn lucene(src: &str) -> Result<Compiled, String> {
    let mut p = P {
        t: lex(src, LUCENE_SYMS)?,
        i: 0,
        nesting: 0,
    };
    let cond = if p.t.is_empty() { Cond::All } else { p.l_or()? };
    if p.i != p.t.len() {
        return Err(format!("unexpected {:?}", p.t[p.i]));
    }
    Ok(Compiled {
        q: Query {
            cond,
            order: None,
            limit: None,
        },
        dataprime: false,
    })
}

pub fn dataprime(src: &str) -> Result<Compiled, String> {
    let mut p = P {
        t: lex(src, DP_SYMS)?,
        i: 0,
        nesting: 0,
    };
    if !(p.word("source") && p.word("logs")) {
        return Err("a DataPrime query starts with 'source logs'".into());
    }
    let mut q = Query {
        cond: Cond::All,
        order: None,
        limit: None,
    };
    while p.sym("|") {
        if p.word("filter") || p.word("f") {
            let c = p.d_or()?;
            q.cond = match q.cond {
                Cond::All => c,
                prev => Cond::And(Box::new(prev), Box::new(c)),
            };
        } else if p.word("limit") || p.word("l") {
            q.limit = Some(p.value()?.parse().map_err(|_| "limit needs a number")?);
        } else if p.word("orderby") || p.word("sortby") {
            let path = p.d_path()?;
            let desc = p.word("desc");
            if !desc {
                p.word("asc");
            }
            q.order = Some((path, desc));
        } else {
            return Err(format!("unsupported command {:?}", p.peek()));
        }
    }
    if p.i != p.t.len() {
        return Err(format!("unexpected {:?}", p.t[p.i]));
    }
    Ok(Compiled { q, dataprime: true })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rec() -> Value {
        json!({"metadata": {"severity": "Error", "timestamp": "2026-01-01T00:00:00Z"},
               "labels": {"applicationname": "shop", "subsystemname": "api"},
               "userData": {"msg": "payment failed", "ms": 250, "req": {"path": "/pay"}}})
    }

    #[test]
    fn lucene_queries() {
        let r = rec();
        let m = |q: &str| lucene(q).unwrap().matches(&r);
        assert!(m("msg:payment*") && m(r#"msg:"payment failed""#) && m("ms:>200"));
        assert!(m("applicationname:shop AND req.path:/pay") && m("failed"));
        assert!(!m("NOT applicationname:shop") && m("-msg:ok OR ms:<1"));
        assert!(m("(ms:>=250 AND subsystemname:api) -nothing"));
        assert!(lucene("host:web-1")
            .unwrap()
            .matches(&json!({"userData": {"host": "web-1"}})));
    }

    #[test]
    fn dataprime_queries() {
        let r = rec();
        let m = |q: &str| dataprime(q).unwrap().matches(&r);
        assert!(m(
            "source logs | filter $m.severity >= WARNING && $l.applicationname == 'shop'"
        ));
        assert!(m(
            "source logs | filter $d.msg.contains('fail') || $d.ms < 10"
        ));
        assert!(!m("source logs | filter !($d.req.path == '/pay')"));
        assert!(m("source logs | filter ms > 100 | limit 5"));
        assert_eq!(dataprime("source logs | limit 5").unwrap().limit(), Some(5));
        assert!(dataprime("logs | filter x == 1").is_err());
        assert!(dataprime("source logs | groupby x").is_err());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    use super::*;

    #[test]
    fn deep_and_long_queries() {
        for open in ["NOT ", "("] {
            assert!(lucene(&format!("{}a:1", open.repeat(100_000))).is_err());
        }
        assert!(lucene(&format!("{}a:1{}", "(".repeat(60), ")".repeat(60))).is_ok());
        assert!(lucene(&vec!["a:1"; 20_000].join(" AND ")).is_ok());
        assert!(!glob(&"*a".repeat(30_000), &"a".repeat(100)));
        assert!(glob("a*b*c", "axxbyyc") && !glob("a*a", "a"));
    }
}
