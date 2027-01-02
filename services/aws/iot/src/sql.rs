//! The part of AWS IoT SQL that topic rules are evaluated with. Anything outside it is refused
//! when the rule is created, never skipped.

use serde_json::{json, Map, Value};

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64),
    Text(String),
    Word(String),
    Symbol(&'static str),
}

#[derive(Clone, Debug)]
pub enum Expr {
    Literal(Value),
    /// A member path into the payload.
    Path(Vec<Step>),
    Call(String, Vec<Expr>),
    Not(Box<Expr>),
    Negate(Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug)]
pub enum Step {
    Member(String),
    Index(usize),
}

#[derive(Debug)]
pub struct Query {
    /// `None` for `*`, else each column and its alias.
    columns: Vec<(Option<Expr>, Vec<String>)>,
    pub topic_filter: Option<String>,
    condition: Option<Expr>,
}

/// What a query is evaluated against.
pub struct Message<'a> {
    pub topic: &'a str,
    pub payload: &'a [u8],
    pub client_id: &'a str,
    pub account: &'a str,
    pub now_ms: i64,
    pub uuid: String,
}

const SYMBOLS: [&str; 17] = [
    "<>", "!=", "<=", ">=", "=", "<", ">", "+", "-", "*", "/", "%", "(", ")", "[", "]", ",",
];

/// The functions and how many arguments each takes.
const FUNCTIONS: [(&str, usize, usize); 20] = [
    ("abs", 1, 1),
    ("accountid", 0, 0),
    ("ceil", 1, 1),
    ("clientid", 0, 0),
    ("concat", 1, 16),
    ("endswith", 2, 2),
    ("floor", 1, 1),
    ("indexof", 2, 2),
    ("isnull", 1, 1),
    ("isundefined", 1, 1),
    ("length", 1, 1),
    ("lower", 1, 1),
    ("newuuid", 0, 0),
    ("regexp_matches", 99, 99),
    ("round", 1, 1),
    ("startswith", 2, 2),
    ("substring", 2, 3),
    ("timestamp", 0, 0),
    ("topic", 0, 1),
    ("upper", 1, 1),
];

fn tokens(sql: &str) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let mut rest = sql;
    'next: loop {
        rest = rest.trim_start();
        let Some(c) = rest.chars().next() else {
            return Ok(out);
        };
        if c == '\'' {
            let mut text = String::new();
            let mut chars = rest[1..].char_indices().peekable();
            while let Some((i, ch)) = chars.next() {
                if ch != '\'' {
                    text.push(ch);
                } else if chars.peek().is_some_and(|(_, n)| *n == '\'') {
                    chars.next();
                    text.push('\'');
                } else {
                    rest = &rest[i + 2..];
                    out.push(Token::Text(text));
                    continue 'next;
                }
            }
            return Err("unterminated string".into());
        }
        if c.is_ascii_digit() {
            let end = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            out.push(Token::Number(
                rest[..end].parse().map_err(|_| "invalid number")?,
            ));
            rest = &rest[end..];
            continue;
        }
        if c.is_alphabetic() || c == '_' || c == '$' {
            let end = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.' || c == '$'))
                .unwrap_or(rest.len());
            out.push(Token::Word(rest[..end].to_string()));
            rest = &rest[end..];
            continue;
        }
        for s in SYMBOLS {
            if let Some(after) = rest.strip_prefix(s) {
                out.push(Token::Symbol(s));
                rest = after;
                continue 'next;
            }
        }
        return Err(format!("unsupported character {c:?}"));
    }
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    depth: u32,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn keyword(&mut self, word: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Word(w)) if w.eq_ignore_ascii_case(word));
        self.at += usize::from(found);
        found
    }

    fn symbol(&mut self, symbol: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Symbol(s)) if *s == symbol);
        self.at += usize::from(found);
        found
    }

    fn operator(&mut self, level: u8) -> Option<&'static str> {
        let op = match (level, self.peek()?) {
            (0, Token::Word(w)) if w.eq_ignore_ascii_case("or") => "or",
            (1, Token::Word(w)) if w.eq_ignore_ascii_case("and") => "and",
            (2, Token::Symbol(s @ ("=" | "<>" | "!=" | "<" | "<=" | ">" | ">="))) => s,
            (3, Token::Symbol(s @ ("+" | "-"))) => s,
            (4, Token::Symbol(s @ ("*" | "/" | "%"))) => s,
            _ => return None,
        };
        self.at += 1;
        Some(op)
    }

    fn expr(&mut self, level: u8) -> Result<Expr, String> {
        if level > 4 {
            return self.unary();
        }
        let mut left = self.expr(level + 1)?;
        let mut count = 0;
        while let Some(op) = self.operator(level) {
            count += 1;
            if count > 64 {
                return Err("the expression is too long".into());
            }
            let right = self.expr(level + 1)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > 64 {
            return Err("the expression is nested too deeply".into());
        }
        let out = if self.keyword("not") {
            Expr::Not(Box::new(self.unary()?))
        } else if self.symbol("-") {
            Expr::Negate(Box::new(self.unary()?))
        } else {
            self.primary()?
        };
        self.depth -= 1;
        Ok(out)
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let token = self.tokens.get(self.at).cloned().ok_or("unexpected end")?;
        self.at += 1;
        Ok(match token {
            Token::Number(n) => Expr::Literal(number(n)),
            Token::Text(t) => Expr::Literal(Value::String(t)),
            Token::Symbol("(") => {
                let inner = self.expr(0)?;
                if !self.symbol(")") {
                    return Err("expected )".into());
                }
                inner
            }
            Token::Word(w) => match w.to_ascii_lowercase().as_str() {
                "true" => Expr::Literal(json!(true)),
                "false" => Expr::Literal(json!(false)),
                "null" => Expr::Literal(Value::Null),
                "select" | "from" | "where" | "as" | "case" => {
                    return Err(format!("unexpected {w}"))
                }
                name if self.symbol("(") => self.call(name)?,
                _ => self.path(&w)?,
            },
            Token::Symbol(s) => return Err(format!("unexpected {s}")),
        })
    }

    fn call(&mut self, name: &str) -> Result<Expr, String> {
        let (_, least, most) = FUNCTIONS
            .iter()
            .find(|(n, ..)| *n == name)
            .filter(|(_, least, _)| *least < 99)
            .ok_or_else(|| format!("unsupported function {name}"))?;
        let mut args = Vec::new();
        if !self.symbol(")") {
            loop {
                args.push(self.expr(0)?);
                if self.symbol(")") {
                    break;
                }
                if !self.symbol(",") {
                    return Err("expected , or )".into());
                }
            }
        }
        if args.len() < *least || args.len() > *most {
            return Err(format!("wrong number of arguments for {name}"));
        }
        Ok(Expr::Call(name.to_string(), args))
    }

    fn path(&mut self, first: &str) -> Result<Expr, String> {
        let mut steps = Vec::new();
        let mut word = first.to_string();
        loop {
            for part in word.split('.').filter(|p| !p.is_empty()) {
                steps.push(Step::Member(part.to_string()));
            }
            if !self.symbol("[") {
                return Ok(Expr::Path(steps));
            }
            let Some(Token::Number(n)) = self.peek() else {
                return Err("only a number can index an array".into());
            };
            steps.push(Step::Index(*n as usize));
            self.at += 1;
            if !self.symbol("]") {
                return Err("expected ]".into());
            }
            word = match self.peek() {
                Some(Token::Word(w)) if w.starts_with('.') => w.clone(),
                _ => return Ok(Expr::Path(steps)),
            };
            self.at += 1;
        }
    }
}

/// An expression alone, as a `${…}` substitution holds.
pub fn expression(text: &str) -> Result<Expr, String> {
    let mut p = Parser {
        tokens: tokens(text)?,
        at: 0,
        depth: 0,
    };
    let e = p.expr(0)?;
    match p.peek() {
        None => Ok(e),
        Some(_) => Err("unexpected text after the expression".into()),
    }
}

pub fn parse(sql: &str) -> Result<Query, String> {
    let mut p = Parser {
        tokens: tokens(sql)?,
        at: 0,
        depth: 0,
    };
    if !p.keyword("select") {
        return Err("expected SELECT".into());
    }
    let mut columns = Vec::new();
    loop {
        let value = if p.symbol("*") {
            None
        } else {
            Some(p.expr(0)?)
        };
        let alias = if p.keyword("as") {
            match p.tokens.get(p.at) {
                Some(Token::Word(w)) => {
                    let alias = w.split('.').map(str::to_string).collect();
                    p.at += 1;
                    alias
                }
                _ => return Err("expected a name after AS".into()),
            }
        } else {
            match &value {
                None => Vec::new(),
                Some(Expr::Path(steps)) => match steps.last() {
                    Some(Step::Member(m)) => vec![m.clone()],
                    _ => return Err("an array element needs AS".into()),
                },
                Some(Expr::Call(name, _)) => vec![name.clone()],
                Some(_) => return Err("the expression needs AS".into()),
            }
        };
        columns.push((value, alias));
        if !p.symbol(",") {
            break;
        }
    }
    let mut topic_filter = None;
    if p.keyword("from") {
        match p.tokens.get(p.at) {
            Some(Token::Text(t)) => topic_filter = Some(t.clone()),
            _ => return Err("expected a quoted topic filter after FROM".into()),
        }
        p.at += 1;
    }
    let condition = if p.keyword("where") {
        Some(p.expr(0)?)
    } else {
        None
    };
    if p.peek().is_some() {
        return Err("unsupported syntax".into());
    }
    Ok(Query {
        columns,
        topic_filter,
        condition,
    })
}

/// Whether `topic` is selected by `filter`, with `+` and `#` wildcards.
pub fn matches(filter: &str, topic: &str) -> bool {
    // Wildcards never select the reserved topics.
    if topic.starts_with('$') && (filter.starts_with('+') || filter.starts_with('#')) {
        return false;
    }
    let mut parts = topic.split('/');
    for f in filter.split('/') {
        if f == "#" {
            return true;
        }
        match parts.next() {
            Some(t) if f == "+" || f == t => {}
            _ => return false,
        }
    }
    parts.next().is_none()
}

fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// A value as it is written into a string.
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The value of `expr`; `None` is AWS's `Undefined`.
pub fn evaluate(expr: &Expr, m: &Message, payload: &Value) -> Option<Value> {
    let eval = |e: &Expr| evaluate(e, m, payload);
    Some(match expr {
        Expr::Literal(v) => v.clone(),
        Expr::Path(steps) => {
            let mut at = payload;
            for step in steps {
                at = match step {
                    Step::Member(name) => at.as_object()?.get(name)?,
                    Step::Index(i) => at.as_array()?.get(*i)?,
                };
            }
            at.clone()
        }
        Expr::Not(e) => json!(!eval(e)?.as_bool()?),
        Expr::Negate(e) => number(-eval(e)?.as_f64()?),
        Expr::Binary(op, a, b) => {
            let (a, b) = (eval(a), eval(b));
            match *op {
                "and" => json!(a?.as_bool()? && b?.as_bool()?),
                "or" => json!(a.and_then(|v| v.as_bool()) == Some(true) || b?.as_bool()?),
                "=" | "<>" | "!=" => {
                    let (a, b) = (a?, b?);
                    let equal = match (a.as_f64(), b.as_f64()) {
                        (Some(x), Some(y)) => x == y,
                        _ => a == b,
                    };
                    json!(equal == (*op == "="))
                }
                "<" | "<=" | ">" | ">=" => {
                    let (x, y) = (a?.as_f64()?, b?.as_f64()?);
                    json!(match *op {
                        "<" => x < y,
                        "<=" => x <= y,
                        ">" => x > y,
                        _ => x >= y,
                    })
                }
                _ => {
                    let (a, b) = (a?, b?);
                    if *op == "+" && (a.is_string() || b.is_string()) {
                        return Some(Value::String(text(&a) + &text(&b)));
                    }
                    let (x, y) = (a.as_f64()?, b.as_f64()?);
                    let out = match *op {
                        "+" => x + y,
                        "-" => x - y,
                        "*" => x * y,
                        "/" if y != 0.0 => x / y,
                        "%" if y != 0.0 => x % y,
                        _ => return None,
                    };
                    number(out)
                }
            }
        }
        Expr::Call(name, args) => {
            let values: Vec<Option<Value>> = args.iter().map(eval).collect();
            let arg = |i: usize| values.get(i).and_then(Clone::clone);
            let string = |i: usize| arg(i).map(|v| text(&v));
            let float = |i: usize| arg(i).and_then(|v| v.as_f64());
            match name.as_str() {
                "abs" => number(float(0)?.abs()),
                "accountid" => json!(m.account),
                "ceil" => number(float(0)?.ceil()),
                "clientid" => json!(m.client_id),
                "concat" => json!((0..values.len()).filter_map(string).collect::<String>()),
                "endswith" => json!(string(0)?.ends_with(&string(1)?)),
                "floor" => number(float(0)?.floor()),
                "indexof" => {
                    let (hay, needle) = (string(0)?, string(1)?);
                    let at = hay
                        .find(&needle)
                        .map_or(-1, |i| hay[..i].chars().count() as i64);
                    json!(at)
                }
                "isnull" => json!(arg(0) == Some(Value::Null)),
                "isundefined" => json!(arg(0).is_none()),
                "length" => json!(string(0)?.chars().count()),
                "lower" => json!(string(0)?.to_lowercase()),
                "newuuid" => json!(m.uuid),
                "round" => number(float(0)?.round()),
                "startswith" => json!(string(0)?.starts_with(&string(1)?)),
                "substring" => {
                    let s = string(0)?;
                    let from = float(1)?.max(0.0) as usize;
                    let to = match values.get(2) {
                        Some(_) => float(2)?.max(0.0) as usize,
                        None => usize::MAX,
                    };
                    json!(s
                        .chars()
                        .skip(from)
                        .take(to.saturating_sub(from))
                        .collect::<String>())
                }
                "timestamp" => json!(m.now_ms),
                "topic" => match values.len() {
                    0 => json!(m.topic),
                    _ => {
                        let i = float(0)? as usize;
                        json!(m.topic.split('/').nth(i.checked_sub(1)?)?)
                    }
                },
                "upper" => json!(string(0)?.to_uppercase()),
                _ => return None,
            }
        }
    })
}

fn put(out: &mut Map<String, Value>, path: &[String], value: Value) {
    match path {
        [] => {}
        [last] => {
            out.insert(last.clone(), value);
        }
        [first, rest @ ..] => {
            let inner = out.entry(first.clone()).or_insert_with(|| json!({}));
            if let Some(inner) = inner.as_object_mut() {
                put(inner, rest, value);
            }
        }
    }
}

impl Query {
    /// What the rule's actions receive for `m`, or `None` if the condition does not hold.
    pub fn apply(&self, m: &Message) -> Option<Vec<u8>> {
        let payload: Value = serde_json::from_slice(m.payload).unwrap_or(Value::Null);
        if let Some(c) = &self.condition {
            if evaluate(c, m, &payload) != Some(Value::Bool(true)) {
                return None;
            }
        }
        // `SELECT *` alone passes the message through as it is.
        if let [(None, _)] = self.columns.as_slice() {
            return Some(m.payload.to_vec());
        }
        let mut out = Map::new();
        for (value, alias) in &self.columns {
            match value {
                None => {
                    for (k, v) in payload.as_object().into_iter().flatten() {
                        out.insert(k.clone(), v.clone());
                    }
                }
                Some(e) => {
                    if let Some(v) = evaluate(e, m, &payload) {
                        put(&mut out, alias, v);
                    }
                }
            }
        }
        Some(Value::Object(out).to_string().into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(sql: &str, topic: &str, payload: &str) -> Option<String> {
        let m = Message {
            topic,
            payload: payload.as_bytes(),
            client_id: "c",
            account: "1",
            now_ms: 5,
            uuid: "u".into(),
        };
        parse(sql)
            .ok()?
            .apply(&m)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    #[test]
    fn selects_and_filters() {
        let payload = r#"{"t": 21, "a": {"b": [1, 2]}}"#;
        assert_eq!(
            run("SELECT * FROM 'x' WHERE t > 20", "x", payload).as_deref(),
            Some(payload)
        );
        assert_eq!(run("SELECT * FROM 'x' WHERE t > 30", "x", payload), None);
        assert_eq!(run("SELECT * FROM 'x' WHERE no = 1", "x", payload), None);
        assert_eq!(
            run(
                "SELECT t * 2 AS d.e, topic(2) AS n, a.b[1] AS f FROM 'x/+'",
                "x/y",
                payload
            )
            .as_deref(),
            Some(r#"{"d":{"e":42},"f":2,"n":"y"}"#)
        );
        assert!(parse("SELECT CASE t WHEN 1 THEN 2 END FROM 'x'").is_err());
        assert!(parse("SELECT nosuch() FROM 'x'").is_err());
        assert!(parse("SELECT * FROM x").is_err());
    }

    #[test]
    fn topic_filters() {
        assert!(matches("a/+/c", "a/b/c"));
        assert!(matches("a/#", "a/b/c"));
        assert!(!matches("a/+", "a/b/c"));
        assert!(!matches("#", "$aws/things/t"));
        assert!(matches("$aws/things/+/x", "$aws/things/t/x"));
    }
}
