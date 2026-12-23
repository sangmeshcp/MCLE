//! CloudWatch Logs filter patterns: terms (`ERROR -DEBUG ?WARN "a phrase"`), JSON selectors
//! (`{ $.level = "error" && $.ms > 100 }`) and space-delimited fields
//! (`[ip, user, ..., status = 5*, bytes > 1000]`).

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    All,
    /// Every `all` term, at least one `any` term (when given), and no `not` term.
    Terms {
        all: Vec<String>,
        any: Vec<String>,
        not: Vec<String>,
    },
    Json(Expr),
    Fields {
        names: Vec<Option<String>>,
        conds: Vec<(usize, Op, Lit)>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Cmp(Vec<Seg>, Op, Lit),
    Exists(Vec<Seg>, bool),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Seg {
    Key(String),
    Index(usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    Str(String),
    Num(f64),
    Bool(bool),
    Null,
}

/// A match: the values the pattern named, for metric values and dimensions.
pub type Extracted = Map<String, Value>;

/// The documented length limit of a filter pattern.
const MAX_PATTERN: usize = 1024;
/// Parentheses inside one another; each costs a parser stack frame.
const MAX_NESTING: usize = 64;

pub fn parse(src: &str) -> Result<Pattern, String> {
    if src.len() > MAX_PATTERN {
        return Err(format!(
            "filter patterns are limited to {MAX_PATTERN} characters"
        ));
    }
    let s = src.trim();
    if s.is_empty() {
        return Ok(Pattern::All);
    }
    if let Some(inner) = s.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
        let mut p = Parser {
            s: inner.as_bytes(),
            i: 0,
            nesting: 0,
        };
        let e = p.or()?;
        p.ws();
        if p.i != p.s.len() {
            return Err(format!("unexpected input at {}", p.i));
        }
        return Ok(Pattern::Json(e));
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        return fields(inner);
    }
    if s.starts_with('%') {
        return Err("regular expression filter patterns are not supported".into());
    }
    let (mut all, mut any, mut not) = (vec![], vec![], vec![]);
    for t in terms(s) {
        if let Some(t) = t.strip_prefix('?') {
            any.push(unquote(t));
        } else if let Some(t) = t.strip_prefix('-') {
            not.push(unquote(t));
        } else {
            all.push(unquote(&t));
        }
    }
    Ok(Pattern::Terms { all, any, not })
}

fn terms(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn unquote(t: &str) -> String {
    t.strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(t)
        .to_string()
}

fn fields(inner: &str) -> Result<Pattern, String> {
    let mut names = vec![];
    let mut conds = vec![];
    for (i, part) in inner.split(',').map(str::trim).enumerate() {
        if part == "..." {
            names.push(None);
            continue;
        }
        let op = ["!=", "<=", ">=", "=", "<", ">"]
            .iter()
            .find_map(|o| part.find(o).map(|at| (at, *o)));
        match op {
            Some((at, o)) => {
                names.push(Some(part[..at].trim().to_string()));
                conds.push((i, op_of(o), lit(part[at + o.len()..].trim())?));
            }
            None => names.push(Some(part.to_string())),
        }
    }
    Ok(Pattern::Fields { names, conds })
}

fn op_of(o: &str) -> Op {
    match o {
        "!=" => Op::Ne,
        "<=" => Op::Le,
        ">=" => Op::Ge,
        "<" => Op::Lt,
        ">" => Op::Gt,
        _ => Op::Eq,
    }
}

fn lit(s: &str) -> Result<Lit, String> {
    if let Some(q) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        return Ok(Lit::Str(q.to_string()));
    }
    Ok(match s {
        "true" => Lit::Bool(true),
        "false" => Lit::Bool(false),
        "NULL" | "null" => Lit::Null,
        _ => match s.parse::<f64>() {
            Ok(n) => Lit::Num(n),
            Err(_) if !s.is_empty() => Lit::Str(s.to_string()),
            Err(_) => return Err("missing value".into()),
        },
    })
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    nesting: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.s[self.i..].starts_with(t.as_bytes()) {
            self.i += t.len();
            true
        } else {
            false
        }
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut terms = vec![self.and()?];
        while self.eat("||") {
            terms.push(self.and()?);
        }
        Ok(balanced(terms, Expr::Or))
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut terms = vec![self.term()?];
        while self.eat("&&") {
            terms.push(self.term()?);
        }
        Ok(balanced(terms, Expr::And))
    }

    fn term(&mut self) -> Result<Expr, String> {
        if self.eat("(") {
            if self.nesting == MAX_NESTING {
                return Err("the pattern is nested too deeply".into());
            }
            self.nesting += 1;
            let e = self.or()?;
            self.nesting -= 1;
            if !self.eat(")") {
                return Err("missing )".into());
            }
            return Ok(e);
        }
        let path = self.path()?;
        if self.eat("NOT EXISTS") {
            return Ok(Expr::Exists(path, false));
        }
        if self.eat("EXISTS") {
            return Ok(Expr::Exists(path, true));
        }
        if self.eat("IS NULL") {
            return Ok(Expr::Cmp(path, Op::Eq, Lit::Null));
        }
        if self.eat("IS TRUE") {
            return Ok(Expr::Cmp(path, Op::Eq, Lit::Bool(true)));
        }
        if self.eat("IS FALSE") {
            return Ok(Expr::Cmp(path, Op::Eq, Lit::Bool(false)));
        }
        let op = ["!=", "<=", ">=", "=", "<", ">"]
            .iter()
            .find(|o| self.eat(o))
            .map(|o| op_of(o))
            .ok_or("expected a comparison")?;
        self.ws();
        let start = self.i;
        if self.s.get(self.i) == Some(&b'"') {
            self.i += 1;
            while self.i < self.s.len() && self.s[self.i] != b'"' {
                self.i += if self.s[self.i] == b'\\' { 2 } else { 1 };
            }
            self.i += 1;
        } else {
            while self.i < self.s.len() && !b" \t)&|".contains(&self.s[self.i]) {
                self.i += 1;
            }
        }
        let raw = std::str::from_utf8(&self.s[start..self.i.min(self.s.len())])
            .map_err(|e| e.to_string())?;
        Ok(Expr::Cmp(path, op, lit(raw)?))
    }

    fn path(&mut self) -> Result<Vec<Seg>, String> {
        if !self.eat("$") {
            return Err("expected a $ selector".into());
        }
        let mut segs = vec![];
        loop {
            if self.s.get(self.i) == Some(&b'.') {
                self.i += 1;
                let start = self.i;
                while self.i < self.s.len()
                    && (self.s[self.i].is_ascii_alphanumeric() || b"_-@".contains(&self.s[self.i]))
                {
                    self.i += 1;
                }
                segs.push(Seg::Key(
                    String::from_utf8_lossy(&self.s[start..self.i]).into_owned(),
                ));
            } else if self.s.get(self.i) == Some(&b'[') {
                let end = self.s[self.i..]
                    .iter()
                    .position(|c| *c == b']')
                    .ok_or("missing ]")?
                    + self.i;
                let n = std::str::from_utf8(&self.s[self.i + 1..end])
                    .ok()
                    .and_then(|n| n.trim().parse().ok())
                    .ok_or("bad index")?;
                segs.push(Seg::Index(n));
                self.i = end + 1;
            } else {
                return Ok(segs);
            }
        }
    }
}

/// Joins an `&&` or `||` chain into a tree of logarithmic height, keeping the order, so that a
/// long chain can be evaluated and dropped without deep recursion.
fn balanced(mut terms: Vec<Expr>, join: fn(Box<Expr>, Box<Expr>) -> Expr) -> Expr {
    let right = terms.split_off(terms.len().div_ceil(2));
    let left = match terms.len() {
        1 => terms.remove(0),
        _ => balanced(terms, join),
    };
    if right.is_empty() {
        left
    } else {
        join(Box::new(left), Box::new(balanced(right, join)))
    }
}

fn wildcard(pattern: &str, s: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == s;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = s;
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(p) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(p);
        } else {
            match rest.find(p) {
                Some(at) => rest = &rest[at + p.len()..],
                None => return false,
            }
        }
    }
    true
}

fn compare(v: &Value, op: Op, l: &Lit) -> bool {
    let num = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    };
    match l {
        Lit::Num(n) => num.is_some_and(|x| match op {
            Op::Eq => x == *n,
            Op::Ne => x != *n,
            Op::Lt => x < *n,
            Op::Le => x <= *n,
            Op::Gt => x > *n,
            Op::Ge => x >= *n,
        }),
        Lit::Str(p) => {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Null => return op == Op::Ne,
                other => other.to_string(),
            };
            match op {
                Op::Eq => wildcard(p, &s),
                Op::Ne => !wildcard(p, &s),
                _ => false,
            }
        }
        Lit::Bool(b) => (v == &Value::Bool(*b)) == (op == Op::Eq),
        Lit::Null => v.is_null() == (op == Op::Eq),
    }
}

fn select<'a>(doc: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    path.iter().try_fold(doc, |v, s| match s {
        Seg::Key(k) => v.get(k),
        Seg::Index(i) => v.get(*i),
    })
}

fn path_name(path: &[Seg]) -> String {
    let mut s = "$".to_string();
    for p in path {
        match p {
            Seg::Key(k) => {
                s.push('.');
                s.push_str(k);
            }
            Seg::Index(i) => s.push_str(&format!("[{i}]")),
        }
    }
    s
}

fn eval(e: &Expr, doc: &Value, out: &mut Extracted) -> bool {
    match e {
        Expr::Cmp(p, op, l) => match select(doc, p) {
            Some(v) => {
                let ok = compare(v, *op, l);
                if ok {
                    out.insert(path_name(p), v.clone());
                }
                ok
            }
            None => false,
        },
        Expr::Exists(p, want) => select(doc, p).is_some() == *want,
        Expr::And(a, b) => eval(a, doc, out) && eval(b, doc, out),
        Expr::Or(a, b) => eval(a, doc, out) || eval(b, doc, out),
    }
}

/// Space-delimited fields of a message; `"quoted"` and `[bracketed]` runs are one field.
fn split_fields(msg: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut close: Option<char> = None;
    for c in msg.chars() {
        match (close, c) {
            (Some(end), c) if c == end => {
                close = None;
            }
            (Some(_), c) => cur.push(c),
            (None, '"') => close = Some('"'),
            (None, '[') => close = Some(']'),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Whether `msg` matches, with the values the pattern named.
pub fn matches(p: &Pattern, msg: &str) -> Option<Extracted> {
    let mut out = Extracted::new();
    let ok = match p {
        Pattern::All => true,
        Pattern::Terms { all, any, not } => {
            all.iter().all(|t| msg.contains(t.as_str()))
                && (any.is_empty() || any.iter().any(|t| msg.contains(t.as_str())))
                && !not.iter().any(|t| msg.contains(t.as_str()))
        }
        Pattern::Json(e) => match serde_json::from_str::<Value>(msg) {
            Ok(doc) => {
                if let Value::Object(m) = &doc {
                    for (k, v) in m {
                        out.insert(format!("$.{k}"), v.clone());
                    }
                }
                eval(e, &doc, &mut out)
            }
            Err(_) => false,
        },
        Pattern::Fields { names, conds } => {
            let vals = split_fields(msg);
            let fixed = names.iter().filter(|n| n.is_some()).count();
            let ellipsis = names.iter().any(Option::is_none);
            if vals.len() < fixed || (!ellipsis && vals.len() != names.len()) {
                return None;
            }
            // Fields before the first ellipsis align from the start, the rest from the end.
            let first_gap = names
                .iter()
                .position(Option::is_none)
                .unwrap_or(names.len());
            let at = |i: usize| -> Option<&String> {
                if i < first_gap {
                    vals.get(i)
                } else {
                    vals.get(vals.len() - (names.len() - i))
                }
            };
            let mut ok = true;
            for (i, n) in names.iter().enumerate() {
                if let (Some(n), Some(v)) = (n, at(i)) {
                    out.insert(format!("${n}"), Value::String(v.clone()));
                }
            }
            for (i, op, l) in conds {
                ok &= at(*i).is_some_and(|v| compare(&Value::String(v.clone()), *op, l));
            }
            ok
        }
    };
    ok.then_some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn m(p: &str, msg: &str) -> bool {
        matches(&parse(p).unwrap(), msg).is_some()
    }

    #[test]
    fn terms() {
        assert!(m("", "anything"));
        assert!(m("ERROR", "an ERROR here"));
        assert!(!m("ERROR", "an error here"));
        assert!(m("ERROR Exception", "ERROR: Exception thrown"));
        assert!(!m("ERROR Exception", "ERROR only"));
        assert!(m("?ERROR ?WARN", "WARN low disk"));
        assert!(!m("?ERROR ?WARN", "INFO"));
        assert!(m("ERROR -timeout", "ERROR crash"));
        assert!(!m("ERROR -timeout", "ERROR timeout"));
        assert!(m("\"disk full\"", "the disk full alarm"));
        assert!(parse("%ERR.*%").is_err());
    }

    #[test]
    fn json() {
        let msg = r#"{"level":"error","ms":250,"user":{"id":"u1"},"tags":["a","b"],"ok":false,"none":null}"#;
        assert!(m(r#"{ $.level = "error" }"#, msg));
        assert!(m(r#"{ $.level = "err*" }"#, msg));
        assert!(!m(r#"{ $.level = "info" }"#, msg));
        assert!(m(r#"{ $.level != "info" }"#, msg));
        assert!(m("{ $.ms > 100 && $.user.id = \"u1\" }", msg));
        assert!(!m("{ $.ms > 300 }", msg));
        assert!(m("{ $.ms > 300 || $.tags[1] = \"b\" }", msg));
        assert!(m("{ ($.ms >= 250) && ($.ok IS FALSE) }", msg));
        assert!(m("{ $.none IS NULL }", msg));
        assert!(m("{ $.user.id EXISTS }", msg));
        assert!(m("{ $.missing NOT EXISTS }", msg));
        assert!(!m("{ $.level = \"error\" }", "not json"));
        let got = matches(&parse("{ $.ms > 1 }").unwrap(), msg).unwrap();
        assert_eq!(got["$.ms"], 250);
    }

    #[test]
    fn space_delimited() {
        let line =
            r#"127.0.0.1 - frank [10/Oct/2000:13:25:15 -0700] "GET /index.html HTTP/1.0" 404 1534"#;
        assert!(m(
            "[ip, id, user, timestamp, request, status_code = 404, bytes]",
            line
        ));
        assert!(m(
            "[ip, id, user, timestamp, request, status_code = 4*, bytes > 1000]",
            line
        ));
        assert!(!m(
            "[ip, id, user, timestamp, request, status_code = 2*, bytes]",
            line
        ));
        assert!(m("[..., status_code = 404, bytes]", line));
        assert!(m("[ip = 127.0.0.1, ...]", line));
        assert!(!m("[a, b]", line));
        let got = matches(&parse("[..., code, bytes]").unwrap(), line).unwrap();
        assert_eq!(got["$bytes"], "1534");
        assert_eq!(got["$code"], "404");
    }
}

#[cfg(test)]
mod depth_tests {
    use super::*;

    #[test]
    fn deep_and_long_patterns_are_refused() {
        let deep = |n: usize| format!("{{{}$.a=1{}}}", "(".repeat(n), ")".repeat(n));
        assert!(parse(&deep(30_000)).is_err());
        assert!(parse(&deep(65)).is_err());
        assert!(parse(&deep(64)).is_ok());
        let chain = format!("{{{}}}", vec!["$.a=1"; 100].join("&&"));
        let msg = serde_json::json!({"a": 1}).to_string();
        assert!(matches(&parse(&chain).unwrap(), &msg).is_some());
    }
}
