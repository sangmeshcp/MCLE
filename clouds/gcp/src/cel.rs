//! The CEL subset IAM conditions use (allow-policy binding conditions and deny-rule
//! `denialCondition`s).
//!
//! Supported: `&&`, `||`, `!`, parentheses, `==`, `!=`, `<`, `<=`, `>`, `>=`, `in [...]`,
//! string literals, integers, `true`/`false`, `resource.name`, `resource.type`,
//! `resource.service`, `request.time`, `timestamp('…')`, the string methods `startsWith`,
//! `endsWith` and `contains`, and the timestamp methods `getFullYear`, `getMonth`, `getDate`,
//! `getDayOfWeek`, `getHours` and `getMinutes`, in UTC unless the argument is a fixed offset such
//! as `+05:30`. Anything else, `matches()` and named zones such as `Europe/Berlin` included (MCLE
//! has no zone database), leaves the expression unknown: an allow binding then grants nothing and
//! a deny rule stays in force.

use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

pub struct Env {
    pub resource_name: String,
    pub resource_type: String,
    pub resource_service: String,
    pub now: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq)]
enum Val {
    Str(String),
    Int(i64),
    Bool(bool),
    Time(OffsetDateTime),
    List(Vec<Val>),
    Map(BTreeMap<String, Val>),
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Str(String),
    Int(i64),
    Ident(String),
    Op(&'static str),
}

const OPS: &[&str] = &[
    "&&", "||", "==", "!=", "<=", ">=", "!", "<", ">", "(", ")", "[", "]", ",", ".",
];

fn lex(src: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let rest: String = c[i..c.len().min(i + 2)].iter().collect();
        if c[i].is_whitespace() {
            i += 1;
        } else if c[i] == '\'' || c[i] == '"' {
            let q = c[i];
            let mut s = String::new();
            i += 1;
            while i < c.len() && c[i] != q {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                }
                s.push(c[i]);
                i += 1;
            }
            if i >= c.len() {
                return None;
            }
            out.push(Tok::Str(s));
            i += 1;
        } else if c[i].is_ascii_digit() {
            let start = i;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            out.push(Tok::Int(
                c[start..i].iter().collect::<String>().parse().ok()?,
            ));
        } else if c[i].is_alphabetic() || c[i] == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push(Tok::Ident(c[start..i].iter().collect()));
        } else {
            let op = OPS.iter().find(|o| rest.starts_with(**o))?;
            out.push(Tok::Op(op));
            i += op.len();
        }
    }
    Some(out)
}

struct Parser<'a> {
    toks: Vec<Tok>,
    at: usize,
    nesting: usize,
    vars: &'a BTreeMap<String, Val>,
}

/// `!`, parentheses, lists and calls inside one another; each costs a stack frame.
const MAX_NESTING: usize = 64;

impl Parser<'_> {
    fn peek_op(&self, op: &str) -> bool {
        matches!(self.toks.get(self.at), Some(Tok::Op(o)) if *o == op)
    }

    fn eat_op(&mut self, op: &str) -> bool {
        let hit = self.peek_op(op);
        if hit {
            self.at += 1;
        }
        hit
    }

    fn or(&mut self) -> Option<Val> {
        let first = self.and()?;
        if !self.peek_op("||") {
            return Some(first);
        }
        let mut v = truthy(&first)?;
        while self.eat_op("||") {
            v |= truthy(&self.and()?)?;
        }
        Some(Val::Bool(v))
    }

    fn and(&mut self) -> Option<Val> {
        let first = self.not()?;
        if !self.peek_op("&&") {
            return Some(first);
        }
        let mut v = truthy(&first)?;
        while self.eat_op("&&") {
            v &= truthy(&self.not()?)?;
        }
        Some(Val::Bool(v))
    }

    /// Every recursion in this grammar passes through here.
    fn not(&mut self) -> Option<Val> {
        if self.nesting == MAX_NESTING {
            return None;
        }
        self.nesting += 1;
        let out = self.operand();
        self.nesting -= 1;
        out
    }

    fn operand(&mut self) -> Option<Val> {
        if self.eat_op("!") {
            return Some(Val::Bool(!truthy(&self.not()?)?));
        }
        self.rel()
    }

    fn rel(&mut self) -> Option<Val> {
        let a = self.member()?;
        if matches!(self.toks.get(self.at), Some(Tok::Ident(w)) if w == "in") {
            self.at += 1;
            let Val::List(items) = self.member()? else {
                return None;
            };
            return Some(Val::Bool(items.contains(&a)));
        }
        for op in ["==", "!=", "<=", ">=", "<", ">"] {
            if self.eat_op(op) {
                let b = self.member()?;
                let ord = match (&a, &b) {
                    (Val::Int(x), Val::Int(y)) => Some(x.cmp(y)),
                    (Val::Str(x), Val::Str(y)) => Some(x.cmp(y)),
                    (Val::Time(x), Val::Time(y)) => Some(x.cmp(y)),
                    _ => None,
                };
                // CEL has no comparison across types.
                if std::mem::discriminant(&a) != std::mem::discriminant(&b) {
                    return None;
                }
                return Some(Val::Bool(match op {
                    "==" => a == b,
                    "!=" => a != b,
                    "<" => ord?.is_lt(),
                    "<=" => ord?.is_le(),
                    ">" => ord?.is_gt(),
                    _ => ord?.is_ge(),
                }));
            }
        }
        Some(a)
    }

    fn args(&mut self) -> Option<Vec<Val>> {
        let mut out = Vec::new();
        if self.eat_op(")") {
            return Some(out);
        }
        loop {
            out.push(self.or()?);
            if self.eat_op(")") {
                return Some(out);
            }
            if !self.eat_op(",") {
                return None;
            }
        }
    }

    fn member(&mut self) -> Option<Val> {
        let mut v = self.primary()?;
        while self.eat_op(".") {
            let Some(Tok::Ident(name)) = self.toks.get(self.at).cloned() else {
                return None;
            };
            self.at += 1;
            v = if self.eat_op("(") {
                let args = self.args()?;
                method(&v, &name, &args)?
            } else {
                match v {
                    Val::Map(m) => m.get(&name)?.clone(),
                    _ => return None,
                }
            };
        }
        Some(v)
    }

    fn primary(&mut self) -> Option<Val> {
        let t = self.toks.get(self.at)?.clone();
        self.at += 1;
        match t {
            Tok::Str(s) => Some(Val::Str(s)),
            Tok::Int(n) => Some(Val::Int(n)),
            Tok::Op("(") => {
                let v = self.or()?;
                self.eat_op(")").then_some(v)
            }
            Tok::Op("[") => {
                let mut items = Vec::new();
                if !self.eat_op("]") {
                    loop {
                        items.push(self.or()?);
                        if self.eat_op("]") {
                            break;
                        }
                        if !self.eat_op(",") {
                            return None;
                        }
                    }
                }
                Some(Val::List(items))
            }
            Tok::Ident(w) if w == "true" || w == "false" => Some(Val::Bool(w == "true")),
            Tok::Ident(w) if self.peek_op("(") => {
                self.at += 1;
                let args = self.args()?;
                match (w.as_str(), args.as_slice()) {
                    ("timestamp", [Val::Str(s)]) => {
                        OffsetDateTime::parse(s, &Rfc3339).ok().map(Val::Time)
                    }
                    _ => None,
                }
            }
            Tok::Ident(w) => self.vars.get(&w).cloned(),
            Tok::Op(_) => None,
        }
    }
}

fn truthy(v: &Val) -> Option<bool> {
    match v {
        Val::Bool(b) => Some(*b),
        _ => None,
    }
}

fn method(recv: &Val, name: &str, args: &[Val]) -> Option<Val> {
    match (recv, name, args) {
        (Val::Str(s), "startsWith", [Val::Str(p)]) => Some(Val::Bool(s.starts_with(p.as_str()))),
        (Val::Str(s), "endsWith", [Val::Str(p)]) => Some(Val::Bool(s.ends_with(p.as_str()))),
        (Val::Str(s), "contains", [Val::Str(p)]) => Some(Val::Bool(s.contains(p.as_str()))),
        (Val::Time(t), _, [] | [Val::Str(_)]) => {
            let zone = match args {
                [Val::Str(z)] => offset(z)?,
                _ => UtcOffset::UTC,
            };
            let t = t.checked_to_offset(zone)?;
            Some(Val::Int(match name {
                "getFullYear" => t.year().into(),
                "getMonth" => i64::from(u8::from(t.month())) - 1,
                "getDate" => t.day().into(),
                "getDayOfWeek" => t.weekday().number_days_from_sunday().into(),
                "getHours" => t.hour().into(),
                "getMinutes" => t.minute().into(),
                _ => return None,
            }))
        }
        _ => None,
    }
}

/// `UTC` under its usual names, or `[+-]hh:mm` (the sign is optional). Named zones are `None`.
fn offset(zone: &str) -> Option<UtcOffset> {
    if matches!(zone, "UTC" | "GMT" | "Etc/UTC" | "Etc/GMT") {
        return Some(UtcOffset::UTC);
    }
    let (sign, rest) = match zone.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, zone.strip_prefix('+').unwrap_or(zone)),
    };
    let (h, m) = rest.split_once(':')?;
    let two = |v: &str| {
        (v.len() == 2 && v.bytes().all(|b| b.is_ascii_digit()))
            .then(|| v.parse::<i8>().ok())
            .flatten()
    };
    let (h, m) = (two(h)?, two(m).filter(|m| *m < 60)?);
    UtcOffset::from_hms(sign * h, sign * m, 0).ok()
}

fn from_json(v: &serde_json::Value) -> Option<Val> {
    use serde_json::Value as J;
    Some(match v {
        J::String(s) => Val::Str(s.clone()),
        J::Bool(b) => Val::Bool(*b),
        J::Number(n) => Val::Int(n.as_i64()?),
        J::Array(a) => Val::List(a.iter().filter_map(from_json).collect()),
        J::Object(o) => Val::Map(
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), from_json(v)?)))
                .collect(),
        ),
        J::Null => return None,
    })
}

fn to_json(v: Val) -> Option<serde_json::Value> {
    use serde_json::Value as J;
    Some(match v {
        Val::Str(s) => J::String(s),
        Val::Int(n) => J::from(n),
        Val::Bool(b) => J::Bool(b),
        Val::List(a) => J::Array(a.into_iter().filter_map(to_json).collect()),
        Val::Map(_) | Val::Time(_) => return None,
    })
}

/// `expr` over the objects of `vars` (workload identity attribute mappings and conditions);
/// `None` when MCLE can't say.
pub fn value(
    expr: &str,
    vars: &serde_json::Map<String, serde_json::Value>,
) -> Option<serde_json::Value> {
    let vars = vars
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), from_json(v)?)))
        .collect();
    let mut p = Parser {
        toks: lex(expr)?,
        at: 0,
        nesting: 0,
        vars: &vars,
    };
    let out = p.or()?;
    (p.at == p.toks.len()).then(|| to_json(out))?
}

/// Whether `expr` evaluates to `true` in `env`.
pub fn evaluate(expr: &str, env: &Env) -> bool {
    judge(expr, env) == Some(true)
}

/// What `expr` evaluates to in `env`; `None` when MCLE can't say.
pub fn judge(expr: &str, env: &Env) -> Option<bool> {
    let toks = lex(expr)?;
    let s = |v: &str| Val::Str(v.to_string());
    let vars = BTreeMap::from([
        (
            "resource".to_string(),
            Val::Map(BTreeMap::from([
                ("name".to_string(), s(&env.resource_name)),
                ("type".to_string(), s(&env.resource_type)),
                ("service".to_string(), s(&env.resource_service)),
            ])),
        ),
        (
            "request".to_string(),
            Val::Map(BTreeMap::from([("time".to_string(), Val::Time(env.now))])),
        ),
    ]);
    let mut p = Parser {
        toks,
        at: 0,
        nesting: 0,
        vars: &vars,
    };
    let value = p.or()?;
    truthy(&value).filter(|_| p.at == p.toks.len())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn env() -> Env {
        Env {
            resource_name: "projects/p/secrets/prod-db".into(),
            resource_type: "secretmanager.googleapis.com/Secret".into(),
            resource_service: "secretmanager.googleapis.com".into(),
            now: OffsetDateTime::parse("2025-03-04T10:00:00Z", &Rfc3339).unwrap(),
        }
    }

    #[test]
    fn time_zones() {
        let e = env();
        for holds in [
            "request.time.getHours() == 10",
            "request.time.getHours('UTC') == 10",
            "request.time.getHours('Etc/UTC') == 10",
            "request.time.getHours('+05:30') == 15 && request.time.getMinutes('+05:30') == 30",
            "request.time.getHours('02:00') == 12",
            "request.time.getHours('-11:00') == 23",
            "request.time.getDate('-11:00') == 3 && request.time.getDayOfWeek('-11:00') == 1",
            "timestamp('2025-12-31T23:30:00Z').getFullYear('+01:00') == 2026",
            "timestamp('2025-12-31T23:30:00Z').getMonth('+01:00') == 0",
        ] {
            assert_eq!(judge(holds, &e), Some(true), "{holds}");
        }
        for unknown in [
            "request.time.getHours('Europe/Berlin') == 11",
            "!(request.time.getHours('America/New_York') == 5)",
            "request.time.getHours('+5') == 15",
            "request.time.getHours('+05:99') == 15",
            "request.time.getHours('+99:00') == 15",
            "request.time.getHours('') == 10",
            "timestamp('9999-12-31T23:00:00Z').getHours('+02:00') == 1",
        ] {
            assert_eq!(judge(unknown, &e), None, "{unknown}");
        }
    }

    #[test]
    fn conditions() {
        let e = env();
        assert!(evaluate(
            "resource.name.startsWith('projects/p/secrets/prod-')",
            &e
        ));
        assert!(!evaluate(
            "resource.name.startsWith(\"projects/p/secrets/dev-\")",
            &e
        ));
        assert!(evaluate(
            "resource.type == 'secretmanager.googleapis.com/Secret' && request.time < timestamp('2026-01-01T00:00:00Z')",
            &e
        ));
        assert!(!evaluate(
            "request.time > timestamp(\"2026-01-01T00:00:00Z\")",
            &e
        ));
        assert!(evaluate(
            "request.time.getHours('+01:00') == 11 && request.time.getDayOfWeek() in [1, 2, 3, 4, 5]",
            &e
        ));
        assert!(evaluate(
            "!(resource.service == 'storage.googleapis.com') || false",
            &e
        ));
        assert!(!evaluate("resource.name.matches('.*')", &e));
        assert!(!evaluate("resource.name", &e));
        assert!(!evaluate("(true", &e));
        assert_eq!(judge("resource.name == 'x'", &e), Some(false));
        for unknown in [
            "resource.name.matches('.*')",
            "resource.matchTag('1/env', 'prod')",
            "resource.name != 5",
            "resource.name",
            "(true",
            "true true",
            "#",
        ] {
            assert_eq!(judge(unknown, &e), None, "{unknown}");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn deeply_nested_conditions_never_hold() {
        let env = super::Env {
            resource_name: "n".into(),
            resource_type: "t".into(),
            resource_service: "s".into(),
            now: time::OffsetDateTime::UNIX_EPOCH,
        };
        for open in ["!", "(", "[", "timestamp(", "resource.name.startsWith("] {
            // Too deep to judge is unknown, not false: a deny rule with it stays in force.
            assert_eq!(
                super::judge(&format!("{}true", open.repeat(100_000)), &env),
                None
            );
        }
        let parens = format!("{}true{}", "(".repeat(63), ")".repeat(63));
        assert!(super::evaluate(&parens, &env));
    }
}
