//! OData `$filter` expressions over table entities.

use base64::Engine as _;
use serde_json::{Map, Value};
use std::cmp::Ordering;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

#[derive(Clone, Debug, PartialEq)]
pub enum Typed {
    Str(String),
    Int(i64),
    Double(f64),
    Bool(bool),
    Date(OffsetDateTime),
    Guid(String),
    Binary(Vec<u8>),
}

impl Typed {
    fn cmp(&self, other: &Typed) -> Option<Ordering> {
        use Typed::*;
        match (self, other) {
            (Str(a), Str(b)) => Some(a.cmp(b)),
            (Int(a), Int(b)) => Some(a.cmp(b)),
            (Int(a), Double(b)) => (*a as f64).partial_cmp(b),
            (Double(a), Int(b)) => a.partial_cmp(&(*b as f64)),
            (Double(a), Double(b)) => a.partial_cmp(b),
            (Bool(a), Bool(b)) => Some(a.cmp(b)),
            (Date(a), Date(b)) => Some(a.cmp(b)),
            (Guid(a), Guid(b)) => Some(a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())),
            (Binary(a), Binary(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}

pub fn parse_date(s: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(s, &Rfc3339).ok()
}

/// A property's value with its `@odata.type` annotation applied.
pub fn typed(entity: &Map<String, Value>, name: &str) -> Option<Typed> {
    let v = entity.get(name)?;
    let ty = entity
        .get(&format!("{name}@odata.type"))
        .and_then(Value::as_str);
    Some(match (ty, v) {
        (Some("Edm.Int64"), Value::String(s)) => Typed::Int(s.parse().ok()?),
        (Some("Edm.DateTime"), Value::String(s)) => Typed::Date(parse_date(s)?),
        (Some("Edm.Guid"), Value::String(s)) => Typed::Guid(s.clone()),
        (Some("Edm.Binary"), Value::String(s)) => Typed::Binary(B64.decode(s).ok()?),
        (Some("Edm.Double"), Value::String(s)) => Typed::Double(match s.as_str() {
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            _ => f64::NAN,
        }),
        (Some("Edm.Double"), Value::Number(n)) => Typed::Double(n.as_f64()?),
        (_, Value::String(s)) if name == "Timestamp" => Typed::Date(parse_date(s)?),
        (_, Value::String(s)) => Typed::Str(s.clone()),
        (_, Value::Bool(b)) => Typed::Bool(*b),
        (_, Value::Number(n)) => match n.as_i64() {
            Some(i) => Typed::Int(i),
            None => Typed::Double(n.as_f64()?),
        },
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Lit(Typed),
    Open,
    Close,
}

#[derive(Debug)]
pub enum Operand {
    Prop(String),
    Lit(Typed),
}

#[derive(Debug)]
pub enum Expr {
    Cmp(Operand, String, Operand),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    /// A bare boolean property.
    Prop(String),
}

fn quoted(chars: &[char], i: &mut usize) -> Result<String, String> {
    *i += 1;
    let mut s = String::new();
    while *i < chars.len() {
        if chars[*i] == '\'' {
            if chars.get(*i + 1) == Some(&'\'') {
                s.push('\'');
                *i += 2;
                continue;
            }
            *i += 1;
            return Ok(s);
        }
        s.push(chars[*i]);
        *i += 1;
    }
    Err("unterminated string literal".into())
}

fn tokens(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '(' {
            out.push(Tok::Open);
            i += 1;
        } else if c == ')' {
            out.push(Tok::Close);
            i += 1;
        } else if c == '\'' {
            out.push(Tok::Lit(Typed::Str(quoted(&chars, &mut i)?)));
        } else if c.is_ascii_digit() || c == '-' || c == '.' {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '.' | '+' | '-'))
            {
                i += 1;
            }
            let raw: String = chars[start..i].iter().collect();
            let lit = if let Some(n) = raw.strip_suffix(['L', 'l']) {
                Typed::Int(n.parse().map_err(|_| format!("bad number {raw}"))?)
            } else if raw.contains(['.', 'e', 'E']) {
                Typed::Double(raw.parse().map_err(|_| format!("bad number {raw}"))?)
            } else {
                Typed::Int(raw.parse().map_err(|_| format!("bad number {raw}"))?)
            };
            out.push(Tok::Lit(lit));
        } else if c.is_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if chars.get(i) == Some(&'\'') {
                let s = quoted(&chars, &mut i)?;
                let lit = match word.to_ascii_lowercase().as_str() {
                    "datetime" => Typed::Date(parse_date(&s).ok_or("bad datetime literal")?),
                    "guid" => Typed::Guid(s),
                    "x" | "binary" => Typed::Binary(
                        (0..s.len() / 2)
                            .map(|j| u8::from_str_radix(&s[j * 2..j * 2 + 2], 16))
                            .collect::<Result<_, _>>()
                            .map_err(|_| "bad binary literal")?,
                    ),
                    _ => return Err(format!("unknown literal prefix {word}")),
                };
                out.push(Tok::Lit(lit));
            } else {
                match word.as_str() {
                    "true" => out.push(Tok::Lit(Typed::Bool(true))),
                    "false" => out.push(Tok::Lit(Typed::Bool(false))),
                    _ => out.push(Tok::Ident(word)),
                }
            }
        } else {
            return Err(format!("unexpected character {c}"));
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    nesting: usize,
}

/// `not` and parentheses inside one another; each costs a stack frame.
const MAX_NESTING: usize = 64;

impl Parser {
    fn peek_word(&self, w: &str) -> bool {
        matches!(self.toks.get(self.pos), Some(Tok::Ident(x)) if x.eq_ignore_ascii_case(w))
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut terms = vec![self.and()?];
        while self.peek_word("or") {
            self.pos += 1;
            terms.push(self.and()?);
        }
        balanced(terms, &|a, b| Expr::Or(Box::new(a), Box::new(b))).ok_or_else(|| "empty".into())
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut terms = vec![self.unary()?];
        while self.peek_word("and") {
            self.pos += 1;
            terms.push(self.unary()?);
        }
        balanced(terms, &|a, b| Expr::And(Box::new(a), Box::new(b))).ok_or_else(|| "empty".into())
    }

    /// Every recursion in this grammar passes through here.
    fn unary(&mut self) -> Result<Expr, String> {
        if self.nesting == MAX_NESTING {
            return Err("the filter is nested too deeply".into());
        }
        self.nesting += 1;
        let out = self.primary();
        self.nesting -= 1;
        out
    }

    fn primary(&mut self) -> Result<Expr, String> {
        if self.peek_word("not") {
            self.pos += 1;
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        if self.toks.get(self.pos) == Some(&Tok::Open) {
            self.pos += 1;
            let e = self.or()?;
            if self.toks.get(self.pos) != Some(&Tok::Close) {
                return Err("expected )".into());
            }
            self.pos += 1;
            return Ok(e);
        }
        let left = self.operand()?;
        let op = match self.toks.get(self.pos) {
            Some(Tok::Ident(w))
                if ["eq", "ne", "gt", "ge", "lt", "le"]
                    .contains(&w.to_ascii_lowercase().as_str()) =>
            {
                w.to_ascii_lowercase()
            }
            _ => {
                return match left {
                    Operand::Prop(p) => Ok(Expr::Prop(p)),
                    Operand::Lit(_) => Err("expected a comparison".into()),
                }
            }
        };
        self.pos += 1;
        let right = self.operand()?;
        Ok(Expr::Cmp(left, op, right))
    }

    fn operand(&mut self) -> Result<Operand, String> {
        let t = self.toks.get(self.pos).cloned().ok_or("unexpected end")?;
        self.pos += 1;
        match t {
            Tok::Ident(p) => Ok(Operand::Prop(p)),
            Tok::Lit(l) => Ok(Operand::Lit(l)),
            _ => Err("expected a property or a literal".into()),
        }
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

pub fn parse(src: &str) -> Result<Expr, String> {
    let mut p = Parser {
        toks: tokens(src)?,
        pos: 0,
        nesting: 0,
    };
    let e = p.or()?;
    if p.pos != p.toks.len() {
        return Err("unexpected token".into());
    }
    Ok(e)
}

fn value(o: &Operand, entity: &Map<String, Value>) -> Option<Typed> {
    match o {
        Operand::Prop(p) => typed(entity, p),
        Operand::Lit(l) => Some(l.clone()),
    }
}

pub fn eval(e: &Expr, entity: &Map<String, Value>) -> bool {
    match e {
        Expr::And(a, b) => eval(a, entity) && eval(b, entity),
        Expr::Or(a, b) => eval(a, entity) || eval(b, entity),
        Expr::Not(a) => !eval(a, entity),
        Expr::Prop(p) => typed(entity, p) == Some(Typed::Bool(true)),
        Expr::Cmp(l, op, r) => {
            let (Some(a), Some(b)) = (value(l, entity), value(r, entity)) else {
                return false;
            };
            let Some(ord) = a.cmp(&b) else {
                return false;
            };
            match op.as_str() {
                "eq" => ord == Ordering::Equal,
                "ne" => ord != Ordering::Equal,
                "gt" => ord == Ordering::Greater,
                "ge" => ord != Ordering::Less,
                "lt" => ord == Ordering::Less,
                _ => ord != Ordering::Greater,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters() {
        let e = json!({"PartitionKey": "p1", "Age": 30, "Big": "9000000000", "Big@odata.type": "Edm.Int64",
            "Name": "O'Neil", "On": true});
        let e = e.as_object().unwrap();
        let t = |f: &str| eval(&parse(f).unwrap(), e);
        assert!(t("PartitionKey eq 'p1' and Age ge 30"));
        assert!(t("Big gt 8000000000L"));
        assert!(t("Name eq 'O''Neil'"));
        assert!(t("not (Age lt 18) or Missing eq 1"));
        assert!(t("On"));
        assert!(!t("Age eq '30'"));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn deep_and_long_filters() {
        for open in ["not ", "("] {
            assert!(super::parse(&format!("{}a eq 1", open.repeat(100_000))).is_err());
        }
        let ok = format!("{}a eq 1{}", "(".repeat(63), ")".repeat(63));
        assert!(super::parse(&ok).is_ok());
        let chain = super::parse(&vec!["a eq 1"; 20_000].join(" and ")).unwrap();
        let entity = serde_json::json!({"a": 1});
        assert!(super::eval(&chain, entity.as_object().unwrap()));
    }
}
