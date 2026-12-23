//! The Logging Search query language: `search "compartment/logGroup/log", "…"` followed by
//! `| where …` (comparisons on `logContent` fields such as `data.level`, `type`, `source`;
//! `and`, `or`, `not`, parentheses; `*` wildcards in string equality), `| sort by f [asc|desc]`
//! and `| limit n` (or `head n`).

use serde_json::Value;
use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Num(f64),
    Sym(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Cmp(Vec<String>, &'static str, Lit),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Str(String),
    Num(f64),
}

#[derive(Debug, Default)]
pub struct Query {
    pub sources: Vec<String>,
    pub filters: Vec<Expr>,
    pub sort: Vec<(Vec<String>, bool)>,
    pub limit: Option<usize>,
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '\'' || ch == '"' {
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
            out.push(Tok::Str(v));
        } else if ch.is_ascii_digit()
            || (ch == '-' && c.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let st = i;
            i += 1;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            let n: String = c[st..i].iter().collect();
            out.push(Tok::Num(n.parse().map_err(|_| format!("bad number {n}"))?));
        } else if ch.is_alphabetic() || ch == '_' {
            let st = i;
            while i < c.len() && (c[i].is_alphanumeric() || matches!(c[i], '_' | '.' | '-')) {
                i += 1;
            }
            out.push(Tok::Word(c[st..i].iter().collect()));
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            let sym = ["!=", ">=", "<=", "=", ">", "<", "|", ",", "(", ")"]
                .into_iter()
                .find(|s| two.starts_with(s))
                .ok_or_else(|| format!("unexpected '{ch}'"))?;
            out.push(Tok::Sym(sym));
            i += sym.len();
        }
    }
    Ok(out)
}

struct P {
    t: Vec<Tok>,
    i: usize,
    nesting: usize,
}

/// `not` and parentheses inside one another; each costs a stack frame.
const MAX_NESTING: usize = 64;

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn kw(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w));
        if hit {
            self.i += 1;
        }
        hit
    }
    fn sym(&mut self, s: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Sym(x)) if *x == s);
        if hit {
            self.i += 1;
        }
        hit
    }
    fn field(&mut self) -> Result<Vec<String>, String> {
        match self.peek().cloned() {
            Some(Tok::Word(w)) => {
                self.i += 1;
                let w = w.strip_prefix("logContent.").unwrap_or(&w).to_string();
                Ok(w.split('.').map(str::to_string).collect())
            }
            other => Err(format!("expected a field name, found {other:?}")),
        }
    }
    fn count(&mut self) -> Result<usize, String> {
        match self.peek().cloned() {
            Some(Tok::Num(n)) if n >= 0.0 => {
                self.i += 1;
                Ok(n as usize)
            }
            other => Err(format!("expected a count, found {other:?}")),
        }
    }
    fn or(&mut self) -> Result<Expr, String> {
        let mut terms = vec![self.and()?];
        while self.kw("or") {
            terms.push(self.and()?);
        }
        let join = |a, b| Expr::Or(Box::new(a), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "empty expression".into())
    }
    fn and(&mut self) -> Result<Expr, String> {
        let mut terms = vec![self.unary()?];
        while self.kw("and") {
            terms.push(self.unary()?);
        }
        let join = |a, b| Expr::And(Box::new(a), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "empty expression".into())
    }
    /// Every recursion in this grammar passes through here.
    fn unary(&mut self) -> Result<Expr, String> {
        if self.nesting == MAX_NESTING {
            return Err("the query is nested too deeply".into());
        }
        self.nesting += 1;
        let out = self.primary();
        self.nesting -= 1;
        out
    }
    fn primary(&mut self) -> Result<Expr, String> {
        if self.kw("not") {
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        if self.sym("(") {
            let e = self.or()?;
            if !self.sym(")") {
                return Err("expected ')'".into());
            }
            return Ok(e);
        }
        let f = self.field()?;
        let op = match self.peek().cloned() {
            Some(Tok::Sym(s)) if matches!(s, "=" | "!=" | ">" | "<" | ">=" | "<=") => {
                self.i += 1;
                s
            }
            other => {
                return Err(format!(
                    "expected a comparison after {}, found {other:?}",
                    f.join(".")
                ))
            }
        };
        let v = match self.peek().cloned() {
            Some(Tok::Str(s)) => Lit::Str(s),
            Some(Tok::Num(n)) => Lit::Num(n),
            Some(Tok::Word(w)) => Lit::Str(w),
            other => return Err(format!("expected a value, found {other:?}")),
        };
        self.i += 1;
        Ok(Expr::Cmp(f, op, v))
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

pub fn parse(src: &str) -> Result<Query, String> {
    let mut p = P {
        t: lex(src)?,
        i: 0,
        nesting: 0,
    };
    if !p.kw("search") {
        return Err("a query starts with: search \"<compartment>/<log group>/<log>\"".into());
    }
    let mut q = Query::default();
    loop {
        match p.peek().cloned() {
            Some(Tok::Str(s)) => {
                p.i += 1;
                q.sources.push(s.trim_end_matches('/').to_string());
            }
            other => return Err(format!("expected a quoted log scope, found {other:?}")),
        }
        if !p.sym(",") {
            break;
        }
    }
    while p.sym("|") {
        if p.kw("where") {
            q.filters.push(p.or()?);
        } else if p.kw("sort") {
            if !p.kw("by") {
                return Err("expected 'by' after sort".into());
            }
            loop {
                let f = p.field()?;
                let desc = p.kw("desc");
                if !desc {
                    p.kw("asc");
                }
                q.sort.push((f, desc));
                if !p.sym(",") {
                    break;
                }
            }
        } else if p.kw("limit") || p.kw("head") {
            q.limit = Some(p.count()?);
        } else {
            return Err(format!("unsupported command {:?}", p.peek()));
        }
    }
    if p.i != p.t.len() {
        return Err(format!("unexpected {:?}", p.t[p.i]));
    }
    Ok(q)
}

fn select<'a>(v: &'a Value, path: &[String]) -> Option<&'a Value> {
    let path: Vec<&str> = match path.first().map(String::as_str) {
        Some("datetime") => vec!["time"],
        _ => path.iter().map(String::as_str).collect(),
    };
    path.iter().try_fold(v, |v, k| v.get(*k))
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

fn compare(have: &Value, want: &Lit) -> Option<Ordering> {
    match (have, want) {
        (Value::Number(n), Lit::Num(w)) => n.as_f64()?.partial_cmp(w),
        (Value::String(s), Lit::Num(w)) => s.parse::<f64>().ok()?.partial_cmp(w),
        (v, Lit::Str(w)) => {
            let s = v.as_str().map_or_else(|| v.to_string(), str::to_string);
            Some(s.to_lowercase().cmp(&w.to_lowercase()))
        }
        (v, Lit::Num(w)) => v.as_bool().map(f64::from).and_then(|b| b.partial_cmp(w)),
    }
}

impl Expr {
    fn eval(&self, v: &Value) -> bool {
        match self {
            Expr::Not(e) => !e.eval(v),
            Expr::And(a, b) => a.eval(v) && b.eval(v),
            Expr::Or(a, b) => a.eval(v) || b.eval(v),
            Expr::Cmp(path, op, want) => {
                let Some(have) = select(v, path) else {
                    return *op == "!=";
                };
                if let (Lit::Str(w), "=" | "!=") = (want, *op) {
                    if w.contains('*') {
                        let s = have
                            .as_str()
                            .map_or_else(|| have.to_string(), str::to_string);
                        return glob(&w.to_lowercase(), &s.to_lowercase()) == (*op == "=");
                    }
                }
                let Some(o) = compare(have, want) else {
                    return *op == "!=";
                };
                match *op {
                    "=" => o.is_eq(),
                    "!=" => !o.is_eq(),
                    ">" => o.is_gt(),
                    "<" => o.is_lt(),
                    ">=" => o.is_ge(),
                    _ => o.is_le(),
                }
            }
        }
    }
}

impl Query {
    pub fn matches(&self, content: &Value) -> bool {
        self.filters.iter().all(|f| f.eval(content))
    }

    pub fn sort(&self, hits: &mut [(i64, Value)]) {
        if self.sort.is_empty() {
            return;
        }
        hits.sort_by(|(ta, a), (tb, b)| {
            for (path, desc) in &self.sort {
                let o = if path.first().is_some_and(|p| p == "datetime" || p == "time") {
                    ta.cmp(tb)
                } else {
                    let (x, y) = (select(a, path), select(b, path));
                    match (x.and_then(Value::as_f64), y.and_then(Value::as_f64)) {
                        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
                        _ => x.map(Value::to_string).cmp(&y.map(Value::to_string)),
                    }
                };
                let o = if *desc { o.reverse() } else { o };
                if o.is_ne() {
                    return o;
                }
            }
            Ordering::Equal
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queries() {
        let q = parse(r#"search "c/lg/l", "c/lg2" | where data.level = 'ERR*' and not (type = 'audit' or data.ms < 100) | sort by datetime desc | limit 5"#).unwrap();
        assert_eq!(q.sources, ["c/lg/l", "c/lg2"]);
        assert_eq!(q.limit, Some(5));
        let e = json!({"type": "app", "data": {"level": "error", "ms": 120}});
        assert!(q.matches(&e));
        assert!(!q.matches(&json!({"type": "audit", "data": {"level": "error", "ms": 120}})));
        assert!(!q.matches(&json!({"type": "app", "data": {"level": "info", "ms": 120}})));
        assert!(parse("where x = 1").is_err());
        assert!(parse(r#"search "c" | stats count"#).is_err());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    use super::*;

    #[test]
    fn deep_and_long_queries() {
        let q = |filter: String| parse(&format!("search \"c\" | where {filter}"));
        for open in ["not ", "("] {
            assert!(q(format!("{}a = 1", open.repeat(100_000))).is_err());
        }
        let chain = q(vec!["a = 1"; 20_000].join(" and ")).unwrap();
        assert!(chain.matches(&serde_json::json!({"a": 1})));
        assert!(!glob(&"*a".repeat(30_000), &"a".repeat(100)));
        assert!(glob("a*b*c", "axxbyyc") && glob("*", "") && !glob("a*a", "a"));
    }
}
