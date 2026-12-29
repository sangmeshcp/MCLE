//! The subset of X-Ray filter expressions MCLE evaluates; anything else is rejected.

use crate::trace::{Node, TraceView};

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Word(String),
    Text(String),
    Number(f64),
    Op(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flag {
    Ok,
    Error,
    Fault,
    Throttle,
    Partial,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    ResponseTime,
    Duration,
    Status,
    Url,
    Method,
    UserAgent,
    ClientIp,
    User,
    Annotation(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Text(String),
    Number(f64),
    Bool(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Flag(Flag),
    Compare(Field, &'static str, Value),
    Present(Field),
    Service(Option<String>, Option<Box<Expr>>),
    Edge(String, String),
}

/// Deeper nesting than any real expression, to bound recursion.
const MAX_DEPTH: usize = 64;
/// Bounds the tree a long `AND`/`OR` chain builds, which is walked recursively.
const MAX_LENGTH: usize = 4096;

fn lex(text: &str) -> Option<Vec<Token>> {
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '"' {
            let mut s = String::new();
            i += 1;
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                }
                s.push(c[i]);
                i += 1;
            }
            if i == c.len() {
                return None;
            }
            i += 1;
            out.push(Token::Text(s));
        } else if ch.is_ascii_digit() {
            let start = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            out.push(Token::Number(
                c[start..i].iter().collect::<String>().parse().ok()?,
            ));
        } else if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || "._".contains(c[i])) {
                i += 1;
            }
            out.push(Token::Word(c[start..i].iter().collect()));
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            let op = ["!=", "<=", ">=", "&&", "||"]
                .into_iter()
                .find(|o| *o == two)
                .or_else(|| {
                    ["=", "<", ">", "!", "(", ")", "{", "}", "[", "]", ",", ":"]
                        .into_iter()
                        .find(|o| o.starts_with(ch))
                })?;
            i += op.len();
            out.push(Token::Op(op));
        }
    }
    Some(out)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.at).cloned();
        self.at += 1;
        t
    }

    fn take(&mut self, want: &str) -> bool {
        let hit = match self.peek() {
            Some(Token::Op(o)) => *o == want,
            Some(Token::Word(w)) => w.eq_ignore_ascii_case(want),
            _ => false,
        };
        if hit {
            self.at += 1;
        }
        hit
    }

    fn or(&mut self) -> Option<Expr> {
        let mut left = self.and()?;
        while self.take("OR") || self.take("||") {
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        Some(left)
    }

    fn and(&mut self) -> Option<Expr> {
        let mut left = self.unary()?;
        while self.take("AND") || self.take("&&") {
            left = Expr::And(Box::new(left), Box::new(self.unary()?));
        }
        Some(left)
    }

    fn unary(&mut self) -> Option<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let out = if self.take("!") || self.take("NOT") {
            Some(Expr::Not(Box::new(self.unary()?)))
        } else {
            self.atom()
        };
        self.depth -= 1;
        out
    }

    fn text(&mut self) -> Option<String> {
        match self.next()? {
            Token::Text(s) => Some(s),
            _ => None,
        }
    }

    fn atom(&mut self) -> Option<Expr> {
        if self.take("(") {
            let e = self.or()?;
            return self.take(")").then_some(e);
        }
        let Token::Word(word) = self.next()? else {
            return None;
        };
        match word.as_str() {
            "service" => {
                if !self.take("(") {
                    return None;
                }
                let name = match self.peek() {
                    Some(Token::Text(_)) => Some(self.text()?),
                    _ => None,
                };
                if !self.take(")") {
                    return None;
                }
                let mut inner = None;
                if self.take("{") {
                    inner = Some(Box::new(self.or()?));
                    if !self.take("}") {
                        return None;
                    }
                }
                Some(Expr::Service(name, inner))
            }
            "edge" => {
                if !self.take("(") {
                    return None;
                }
                let from = self.text()?;
                if !self.take(",") {
                    return None;
                }
                let to = self.text()?;
                self.take(")").then_some(Expr::Edge(from, to))
            }
            "ok" => Some(Expr::Flag(Flag::Ok)),
            "error" => self.flag_or_compare(Flag::Error),
            "fault" => self.flag_or_compare(Flag::Fault),
            "throttle" => self.flag_or_compare(Flag::Throttle),
            "partial" => self.flag_or_compare(Flag::Partial),
            _ => {
                let field = match word.as_str() {
                    "responsetime" => Field::ResponseTime,
                    "duration" => Field::Duration,
                    "http.status" => Field::Status,
                    "http.url" => Field::Url,
                    "http.method" => Field::Method,
                    "http.useragent" => Field::UserAgent,
                    "http.clientip" => Field::ClientIp,
                    "user" => Field::User,
                    "annotation" => {
                        if !self.take("[") {
                            return None;
                        }
                        let key = match self.next()? {
                            Token::Text(s) | Token::Word(s) => s,
                            _ => return None,
                        };
                        if !self.take("]") {
                            return None;
                        }
                        Field::Annotation(key)
                    }
                    w => Field::Annotation(w.strip_prefix("annotation.")?.to_string()),
                };
                self.comparison(field)
            }
        }
    }

    /// `fault` on its own, or `fault = true`.
    fn flag_or_compare(&mut self, flag: Flag) -> Option<Expr> {
        let negate = if self.take("=") {
            false
        } else if self.take("!=") {
            true
        } else {
            return Some(Expr::Flag(flag));
        };
        let Token::Word(w) = self.next()? else {
            return None;
        };
        let want: bool = w.parse().ok()?;
        let e = Expr::Flag(flag);
        Some(if want ^ negate {
            e
        } else {
            Expr::Not(Box::new(e))
        })
    }

    fn comparison(&mut self, field: Field) -> Option<Expr> {
        let op = [
            "=",
            "!=",
            "<=",
            ">=",
            "<",
            ">",
            "CONTAINS",
            "BEGINSWITH",
            "ENDSWITH",
        ]
        .into_iter()
        .find(|o| self.take(o));
        let Some(op) = op else {
            return matches!(field, Field::Annotation(_)).then_some(Expr::Present(field));
        };
        let value = match self.next()? {
            Token::Text(s) => Value::Text(s),
            Token::Number(n) => Value::Number(n),
            Token::Word(w) => Value::Bool(w.parse().ok()?),
            Token::Op(_) => return None,
        };
        let text = matches!(op, "CONTAINS" | "BEGINSWITH" | "ENDSWITH");
        let ordered = matches!(op, "<" | ">" | "<=" | ">=");
        if (text && !matches!(value, Value::Text(_)))
            || (ordered && !matches!(value, Value::Number(_)))
        {
            return None;
        }
        Some(Expr::Compare(field, op, value))
    }
}

pub fn parse(text: &str) -> Option<Expr> {
    if text.len() > MAX_LENGTH {
        return None;
    }
    let mut p = Parser {
        tokens: lex(text)?,
        at: 0,
        depth: 0,
    };
    let e = p.or()?;
    (p.at == p.tokens.len()).then_some(e)
}

fn text_holds(have: &str, op: &str, want: &Value) -> bool {
    let Value::Text(w) = want else { return false };
    match op {
        "=" => have == w,
        "!=" => have != w,
        "CONTAINS" => have.contains(w.as_str()),
        "BEGINSWITH" => have.starts_with(w.as_str()),
        "ENDSWITH" => have.ends_with(w.as_str()),
        _ => false,
    }
}

fn number_holds(have: f64, op: &str, want: &Value) -> bool {
    let Value::Number(w) = *want else {
        return false;
    };
    match op {
        "=" => have == w,
        "!=" => have != w,
        "<" => have < w,
        ">" => have > w,
        "<=" => have <= w,
        ">=" => have >= w,
        _ => false,
    }
}

fn value_holds(have: &serde_json::Value, op: &str, want: &Value) -> bool {
    match have {
        serde_json::Value::String(s) => text_holds(s, op, want),
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|n| number_holds(n, op, want)),
        serde_json::Value::Bool(b) => match (want, op) {
            (Value::Bool(w), "=") => b == w,
            (Value::Bool(w), "!=") => b != w,
            _ => false,
        },
        _ => false,
    }
}

impl Expr {
    /// Whether the expression holds for `trace`, looking at `nodes` (all of them, or those of
    /// one service inside `service() {}`).
    pub fn holds(&self, trace: &TraceView, nodes: &[&Node]) -> bool {
        match self {
            Expr::And(a, b) => a.holds(trace, nodes) && b.holds(trace, nodes),
            Expr::Or(a, b) => a.holds(trace, nodes) || b.holds(trace, nodes),
            Expr::Not(a) => !a.holds(trace, nodes),
            Expr::Flag(f) => match f {
                Flag::Ok => nodes.iter().any(|n| n.ok()),
                Flag::Error => nodes.iter().any(|n| n.flag("error")),
                Flag::Fault => nodes.iter().any(|n| n.flag("fault")),
                Flag::Throttle => nodes.iter().any(|n| n.flag("throttle")),
                Flag::Partial => nodes.iter().any(|n| n.flag("in_progress")),
            },
            Expr::Service(name, inner) => {
                let of: Vec<&Node> = nodes
                    .iter()
                    .copied()
                    .filter(|n| name.as_ref().is_none_or(|w| *w == n.service))
                    .collect();
                !of.is_empty() && inner.as_ref().is_none_or(|e| e.holds(trace, &of))
            }
            Expr::Edge(from, to) => trace.calls().iter().any(|(a, b)| a == from && b == to),
            Expr::Compare(field, op, want) => match field {
                Field::ResponseTime => trace
                    .response_time()
                    .is_some_and(|t| number_holds(t, op, want)),
                Field::Duration => number_holds(trace.duration(), op, want),
                Field::Status => nodes.iter().any(|n| {
                    n.http("response", "status")
                        .is_some_and(|v| value_holds(v, op, want))
                }),
                Field::Url => request(nodes, "url", op, want),
                Field::Method => request(nodes, "method", op, want),
                Field::UserAgent => request(nodes, "user_agent", op, want),
                Field::ClientIp => request(nodes, "client_ip", op, want),
                Field::User => nodes.iter().any(|n| value_holds(&n.doc["user"], op, want)),
                Field::Annotation(k) => nodes
                    .iter()
                    .any(|n| value_holds(&n.doc["annotations"][k.as_str()], op, want)),
            },
            Expr::Present(field) => match field {
                Field::Annotation(k) => nodes
                    .iter()
                    .any(|n| !n.doc["annotations"][k.as_str()].is_null()),
                _ => false,
            },
        }
    }
}

fn request(nodes: &[&Node], member: &str, op: &str, want: &Value) -> bool {
    nodes.iter().any(|n| {
        n.http("request", member)
            .is_some_and(|v| value_holds(v, op, want))
    })
}
