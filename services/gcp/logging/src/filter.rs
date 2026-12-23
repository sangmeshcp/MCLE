//! The Logging query language over log entries: comparisons (`severity>=ERROR`,
//! `resource.labels.zone="a"`, `jsonPayload.user:"bob"`, `labels.k:*`), `AND`, `OR`, `NOT`/`-`,
//! parentheses, implicit `AND`, and bare values searched in every string field. Regular
//! expressions (`=~`, `!~`) are rejected.

use mcle_sdk::util::percent_decode;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    All,
    Cmp(Vec<String>, Op, String),
    Search(String),
    Not(Box<Filter>),
    And(Box<Filter>, Box<Filter>),
    Or(Box<Filter>, Box<Filter>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Eq,
    Ne,
    Has,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Quoted(String),
    Op(Op),
    Open,
    Close,
    Minus,
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        match ch {
            _ if ch.is_whitespace() => i += 1,
            '(' => {
                out.push(Tok::Open);
                i += 1;
            }
            ')' => {
                out.push(Tok::Close);
                i += 1;
            }
            '"' => {
                let mut v = String::new();
                i += 1;
                while i < c.len() && c[i] != '"' {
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
                out.push(Tok::Quoted(v));
            }
            '=' | '!' | '<' | '>' | ':' => {
                let two: String = c[i..(i + 2).min(c.len())].iter().collect();
                let (op, n) = match two.as_str() {
                    "=~" | "!~" => return Err("regular expressions are not supported".into()),
                    "!=" => (Op::Ne, 2),
                    "<=" => (Op::Le, 2),
                    ">=" => (Op::Ge, 2),
                    _ => match ch {
                        '=' => (Op::Eq, 1),
                        '<' => (Op::Lt, 1),
                        '>' => (Op::Gt, 1),
                        ':' => (Op::Has, 1),
                        _ => return Err(format!("unexpected '{ch}'")),
                    },
                };
                out.push(Tok::Op(op));
                i += n;
            }
            '-' if out.last().is_none_or(|t| {
                matches!(t, Tok::Open | Tok::Word(_) | Tok::Quoted(_) | Tok::Close)
            }) =>
            {
                out.push(Tok::Minus);
                i += 1;
            }
            _ => {
                let st = i;
                while i < c.len() && !c[i].is_whitespace() && !"()=!<>:\"".contains(c[i]) {
                    i += 1;
                }
                out.push(Tok::Word(c[st..i].iter().collect()));
            }
        }
    }
    Ok(out)
}

struct P {
    t: Vec<Tok>,
    i: usize,
    nesting: usize,
}

/// The documented length limit of a Logging query.
const MAX_FILTER: usize = 20_000;
/// `NOT` and parentheses inside one another; each costs a stack frame.
const MAX_NESTING: usize = 64;

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(x)) if x == w)
    }
    fn or(&mut self) -> Result<Filter, String> {
        let mut terms = vec![self.and()?];
        while self.word("OR") {
            self.i += 1;
            terms.push(self.and()?);
        }
        Ok(balanced(terms, Filter::Or))
    }
    fn and(&mut self) -> Result<Filter, String> {
        let mut terms = vec![self.unary()?];
        loop {
            if self.word("AND") {
                self.i += 1;
            } else if self.peek().is_none() || self.word("OR") || self.peek() == Some(&Tok::Close) {
                return Ok(balanced(terms, Filter::And));
            }
            terms.push(self.unary()?);
        }
    }
    /// Every recursion in this grammar passes through here.
    fn unary(&mut self) -> Result<Filter, String> {
        if self.nesting == MAX_NESTING {
            return Err("the filter is nested too deeply".into());
        }
        self.nesting += 1;
        let out = self.primary();
        self.nesting -= 1;
        out
    }
    fn primary(&mut self) -> Result<Filter, String> {
        if self.word("NOT") || self.peek() == Some(&Tok::Minus) {
            self.i += 1;
            return Ok(Filter::Not(Box::new(self.unary()?)));
        }
        match self.t.get(self.i).cloned() {
            Some(Tok::Open) => {
                self.i += 1;
                let f = self.or()?;
                if self.peek() != Some(&Tok::Close) {
                    return Err("expected ')'".into());
                }
                self.i += 1;
                Ok(f)
            }
            Some(Tok::Quoted(v)) => {
                self.i += 1;
                Ok(Filter::Search(v))
            }
            Some(Tok::Word(w)) => {
                self.i += 1;
                let Some(Tok::Op(op)) = self.peek().cloned() else {
                    return Ok(Filter::Search(w));
                };
                self.i += 1;
                let value = match self.t.get(self.i).cloned() {
                    Some(Tok::Word(v) | Tok::Quoted(v)) => v,
                    other => return Err(format!("expected a value after {w}, found {other:?}")),
                };
                self.i += 1;
                Ok(Filter::Cmp(path(&w), op, value))
            }
            other => Err(format!("unexpected {other:?}")),
        }
    }
}

/// `labels."a.b".c` → `["labels", "a.b", "c"]`; the lexer keeps the quotes out, so dots split.
fn path(w: &str) -> Vec<String> {
    w.split('.').map(str::to_string).collect()
}

/// Joins an `AND` or `OR` chain into a tree of logarithmic height, keeping the order, so that a
/// long chain can be evaluated and dropped without deep recursion.
fn balanced(mut terms: Vec<Filter>, join: fn(Box<Filter>, Box<Filter>) -> Filter) -> Filter {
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

pub fn parse(src: &str) -> Result<Filter, String> {
    if src.trim().is_empty() {
        return Ok(Filter::All);
    }
    if src.len() > MAX_FILTER {
        return Err(format!("the filter is longer than {MAX_FILTER} characters"));
    }
    let mut p = P {
        t: lex(src)?,
        i: 0,
        nesting: 0,
    };
    let f = p.or()?;
    if p.i != p.t.len() {
        return Err(format!("unexpected {:?}", p.t[p.i]));
    }
    Ok(f)
}

pub fn severity_rank(s: &str) -> Option<f64> {
    Some(match s.to_ascii_uppercase().as_str() {
        "DEFAULT" => 0.0,
        "DEBUG" => 100.0,
        "INFO" => 200.0,
        "NOTICE" => 300.0,
        "WARNING" => 400.0,
        "ERROR" => 500.0,
        "CRITICAL" => 600.0,
        "ALERT" => 700.0,
        "EMERGENCY" => 800.0,
        n => return n.parse().ok(),
    })
}

/// RFC 3339, also with a `+0000` offset or none (UTC), as clients write them.
fn time_ms(s: &str) -> Option<i128> {
    let b = s.as_bytes();
    let fixed = if b.len() > 5
        && matches!(b[b.len() - 5], b'+' | b'-')
        && b[b.len() - 4..].iter().all(u8::is_ascii_digit)
    {
        format!("{}:{}", &s[..s.len() - 2], &s[s.len() - 2..])
    } else if s.len() >= 19 && !s.ends_with(['Z', 'z']) && !s[19..].contains(['+', '-']) {
        format!("{s}Z")
    } else {
        s.to_string()
    };
    OffsetDateTime::parse(&fixed, &Rfc3339)
        .ok()
        .map(|t| t.unix_timestamp_nanos())
}

fn select<'a>(e: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(e, |v, k| v.get(k))
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

fn compare(field: &[String], have: &Value, op: Op, want: &str) -> bool {
    if op == Op::Has {
        if want == "*" {
            return true;
        }
        return match have {
            Value::Object(m) => m.contains_key(want),
            Value::Array(a) => a.iter().any(|x| compare(field, x, op, want)),
            v => text(v).to_lowercase().contains(&want.to_lowercase()),
        };
    }
    let h = text(have);
    let ord = if field == ["severity"] {
        severity_rank(&h)
            .zip(severity_rank(want))
            .and_then(|(a, b)| a.partial_cmp(&b))
    } else if field.first().is_some_and(|f| f.ends_with("imestamp")) {
        time_ms(&h).zip(time_ms(want)).map(|(a, b)| a.cmp(&b))
    } else if field == ["logName"] {
        Some(percent_decode(&h).cmp(&percent_decode(want)))
    } else {
        match (h.parse::<f64>(), want.parse::<f64>()) {
            (Ok(a), Ok(b)) => a.partial_cmp(&b),
            _ => Some(h.as_str().cmp(want)),
        }
    };
    let Some(o) = ord else { return false };
    match op {
        Op::Eq => o.is_eq(),
        Op::Ne => !o.is_eq(),
        Op::Lt => o.is_lt(),
        Op::Le => o.is_le(),
        Op::Gt => o.is_gt(),
        Op::Ge => o.is_ge(),
        Op::Has => unreachable!(),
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

pub fn matches(f: &Filter, entry: &Value) -> bool {
    match f {
        Filter::All => true,
        Filter::Search(s) => search(entry, &s.to_lowercase()),
        Filter::Not(x) => !matches(x, entry),
        Filter::And(a, b) => matches(a, entry) && matches(b, entry),
        Filter::Or(a, b) => matches(a, entry) || matches(b, entry),
        Filter::Cmp(path, op, want) => match select(entry, path) {
            Some(v) => compare(path, v, *op, want),
            None if path == &["severity"] => compare(path, &Value::from("DEFAULT"), *op, want),
            None => *op == Op::Ne,
        },
    }
}

/// The value of `EXTRACT(field)` in a log-based metric's value extractor.
pub fn extract(expr: &str, entry: &Value) -> Option<Value> {
    let field = expr.trim().strip_prefix("EXTRACT(")?.strip_suffix(')')?;
    select(entry, &path(field.trim())).cloned()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn m(f: &str, e: &Value) -> bool {
        matches(&parse(f).unwrap(), e)
    }

    #[test]
    fn queries() {
        let e = json!({
            "logName": "projects/p/logs/app%2Fweb", "severity": "ERROR",
            "resource": {"type": "gce_instance", "labels": {"zone": "us-a"}},
            "jsonPayload": {"user": "Bob", "ms": 120}, "labels": {"env": "dev"},
            "timestamp": "2026-01-01T00:00:05Z",
        });
        assert!(m("severity>=WARNING", &e));
        assert!(!m("severity<ERROR", &e));
        assert!(m(
            r#"resource.type="gce_instance" AND resource.labels.zone="us-a""#,
            &e
        ));
        assert!(m("jsonPayload.ms > 100 jsonPayload.user:bob", &e));
        assert!(m(r#"logName="projects/p/logs/app/web""#, &e));
        assert!(m("labels.env:* -labels.missing:*", &e));
        assert!(m(
            r#"(severity=INFO OR severity=ERROR) AND NOT "nothing""#,
            &e
        ));
        assert!(m(
            r#"timestamp>="2026-01-01T00:00:00Z" timestamp<"2026-01-01T00:00:06.5Z""#,
            &e
        ));
        assert!(m(
            r#"timestamp>="2025-12-31T23:00:00.5+0000" timestamp<"2026-01-01T01:00:00-0100""#,
            &e
        ));
        assert!(m("bob", &e));
        assert!(!m("labels.env!=dev", &e));
        assert!(parse("textPayload=~\"a\"").is_err());
        assert_eq!(extract("EXTRACT(jsonPayload.ms)", &e), Some(json!(120)));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    use super::*;

    #[test]
    fn deep_and_long_filters_are_refused() {
        for open in ["NOT ", "(", "NOT -"] {
            assert!(parse(&format!("{}a=1", open.repeat(2_000))).is_err());
        }
        assert!(parse(&"a ".repeat(10_001)).is_err());
        let parens = format!("{}a=1{}", "(".repeat(63), ")".repeat(63));
        assert!(parse(&parens).is_ok());
        let chain = parse(&"x ".repeat(10_000)).unwrap();
        assert!(matches(&chain, &serde_json::json!({"textPayload": "x"})));
    }
}
