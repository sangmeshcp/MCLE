//! Oracle NoSQL's SQL dialect: tokens, statements and expression evaluation over JSON rows.

use serde_json::{json, Map, Value};
use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Num(String),
    Str(String),
    Var(String),
    Sym(&'static str),
}

const SYMS: [&str; 22] = [
    "<=", ">=", "!=", "<>", "||", "(", ")", ",", ".", "*", "+", "-", "/", "=", "<", ">", ";", "[",
    "]", "{", "}", ":",
];

pub fn tokens(src: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '\'' || ch == '"' {
            let mut s = String::new();
            i += 1;
            loop {
                match c.get(i) {
                    None => return Err("Unterminated string literal".into()),
                    Some('\\') => {
                        let e = *c.get(i + 1).ok_or("Unterminated string literal")?;
                        s.push(match e {
                            'n' => '\n',
                            't' => '\t',
                            x => x,
                        });
                        i += 2;
                    }
                    Some(&q) if q == ch => {
                        if c.get(i + 1) == Some(&ch) {
                            s.push(ch);
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    }
                    Some(&x) => {
                        s.push(x);
                        i += 1;
                    }
                }
            }
            out.push(Tok::Str(s));
        } else if ch == '`' {
            let end = c[i + 1..]
                .iter()
                .position(|x| *x == '`')
                .ok_or("Unterminated identifier")?;
            out.push(Tok::Ident(c[i + 1..i + 1 + end].iter().collect()));
            i += end + 2;
        } else if ch.is_ascii_digit()
            || (ch == '.' && c.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            if i < c.len() && (c[i] == 'e' || c[i] == 'E') {
                i += 1;
                if i < c.len() && (c[i] == '+' || c[i] == '-') {
                    i += 1;
                }
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
            }
            out.push(Tok::Num(c[start..i].iter().collect()));
        } else if ch == '$' || ch.is_alphabetic() || ch == '_' {
            let start = i;
            i += 1;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let word: String = c[start..i].iter().collect();
            out.push(if ch == '$' {
                Tok::Var(word)
            } else {
                Tok::Ident(word)
            });
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            let sym = SYMS
                .iter()
                .find(|s| two.starts_with(**s))
                .ok_or_else(|| format!("Unexpected character '{ch}'"))?;
            i += sym.len();
            out.push(Tok::Sym(sym));
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub enum Expr {
    Lit(Value),
    Var(String),
    Path(Vec<String>),
    Neg(Box<Expr>),
    Bin(&'static str, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    IsNull(Box<Expr>, bool),
    Exists(Box<Expr>),
    In(Box<Expr>, Vec<Expr>, bool),
    Between(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    CountStar,
    Array(Vec<Expr>),
    Map(Vec<(String, Expr)>),
}

#[derive(Clone, Debug)]
pub struct Order {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Select {
        items: Option<Vec<(Expr, String)>>,
        distinct: bool,
        table: String,
        alias: Option<String>,
        filter: Option<Expr>,
        group: Vec<Expr>,
        order: Vec<Order>,
        limit: Option<Expr>,
        offset: Option<Expr>,
    },
    Insert {
        upsert: bool,
        table: String,
        columns: Option<Vec<String>>,
        values: Vec<Expr>,
        returning: bool,
    },
    Update {
        table: String,
        alias: Option<String>,
        sets: Vec<(Vec<String>, Expr)>,
        filter: Option<Expr>,
        returning: bool,
    },
    Delete {
        table: String,
        alias: Option<String>,
        filter: Option<Expr>,
        returning: bool,
    },
}

impl Stmt {
    pub fn table(&self) -> &str {
        match self {
            Stmt::Select { table, .. }
            | Stmt::Insert { table, .. }
            | Stmt::Update { table, .. }
            | Stmt::Delete { table, .. } => table,
        }
    }
}

pub struct P {
    pub t: Vec<Tok>,
    pub i: usize,
    nesting: usize,
    operators: usize,
}

/// Parentheses, calls, prefix operators and types inside one another; each costs stack frames.
const MAX_NESTING: usize = 64;
/// Arithmetic operators, which build a tree as tall as the chain is long.
const MAX_OPERATORS: usize = 200;
/// Steps of a path into a JSON column; a write builds one object per step.
const MAX_PATH: usize = 32;

impl P {
    pub fn new(src: &str) -> Result<P, String> {
        Ok(P {
            t: tokens(src)?,
            i: 0,
            nesting: 0,
            operators: 0,
        })
    }

    pub fn nested<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        if self.nesting == 0 {
            self.operators = 0;
        }
        if self.nesting == MAX_NESTING {
            return Err("The statement is nested too deeply".into());
        }
        self.nesting += 1;
        let out = f(self);
        self.nesting -= 1;
        out
    }

    /// The terms of an `AND` or `OR` chain. They join into a balanced tree, so only the tallest
    /// of them counts towards the operators above it.
    fn terms(
        &mut self,
        term: fn(&mut Self) -> Result<Expr, String>,
        keyword: &str,
    ) -> Result<Vec<Expr>, String> {
        let base = self.operators;
        let mut peak = base;
        let mut out = Vec::new();
        loop {
            self.operators = base;
            out.push(term(self)?);
            peak = peak.max(self.operators);
            if !self.eat_kw(keyword) {
                self.operators = peak;
                return Ok(out);
            }
        }
    }

    fn operator(&mut self) -> Result<(), String> {
        self.operators += 1;
        if self.operators > MAX_OPERATORS {
            return Err("The statement has too many operators".into());
        }
        Ok(())
    }

    pub fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }

    pub fn kw(&self, k: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(w)) if w.eq_ignore_ascii_case(k))
    }

    pub fn eat_kw(&mut self, k: &str) -> bool {
        let hit = self.kw(k);
        if hit {
            self.i += 1;
        }
        hit
    }

    pub fn expect_kw(&mut self, k: &str) -> Result<(), String> {
        if self.eat_kw(k) {
            Ok(())
        } else {
            Err(format!("Expected {k} at {}", self.here()))
        }
    }

    pub fn sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Sym(x)) if *x == s)
    }

    pub fn eat(&mut self, s: &str) -> bool {
        let hit = self.sym(s);
        if hit {
            self.i += 1;
        }
        hit
    }

    pub fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.eat(s) {
            Ok(())
        } else {
            Err(format!("Expected '{s}' at {}", self.here()))
        }
    }

    pub fn here(&self) -> String {
        match self.peek() {
            None => "end of statement".into(),
            Some(Tok::Ident(w)) | Some(Tok::Num(w)) => format!("'{w}'"),
            Some(Tok::Str(s)) => format!("'{s}'"),
            Some(Tok::Var(v)) => v.clone(),
            Some(Tok::Sym(s)) => format!("'{s}'"),
        }
    }

    pub fn ident(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(Tok::Ident(w)) => {
                let w = w.clone();
                self.i += 1;
                Ok(w)
            }
            _ => Err(format!("Expected an identifier at {}", self.here())),
        }
    }

    pub fn done(&mut self) -> Result<(), String> {
        self.eat(";");
        match self.peek() {
            None => Ok(()),
            _ => Err(format!("Unexpected {} after the statement", self.here())),
        }
    }

    fn path(&mut self) -> Result<Vec<String>, String> {
        let mut p = vec![self.ident()?];
        while self.eat(".") {
            if p.len() == MAX_PATH {
                return Err("The path is too deep".into());
            }
            p.push(self.ident()?);
        }
        Ok(p)
    }

    pub fn expr(&mut self) -> Result<Expr, String> {
        self.nested(|p| {
            let terms = p.terms(Self::and, "OR")?;
            let join = |a, b| Expr::Or(Box::new(a), Box::new(b));
            balanced(terms, &join).ok_or_else(|| "Empty expression".into())
        })
    }

    fn and(&mut self) -> Result<Expr, String> {
        let terms = self.terms(Self::not, "AND")?;
        let join = |a, b| Expr::And(Box::new(a), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "Empty expression".into())
    }

    fn not(&mut self) -> Result<Expr, String> {
        if self.eat_kw("NOT") {
            return Ok(Expr::Not(Box::new(self.nested(Self::not)?)));
        }
        if self.kw("EXISTS") {
            self.i += 1;
            return Ok(Expr::Exists(Box::new(self.add()?)));
        }
        self.cmp()
    }

    fn cmp(&mut self) -> Result<Expr, String> {
        let l = self.add()?;
        for op in ["=", "!=", "<>", "<=", ">=", "<", ">"] {
            if self.eat(op) {
                let op = if op == "<>" {
                    "!="
                } else {
                    SYMS.iter().find(|s| **s == op).copied().unwrap_or("=")
                };
                return Ok(Expr::Bin(op, Box::new(l), Box::new(self.add()?)));
            }
        }
        if self.eat_kw("IS") {
            let neg = self.eat_kw("NOT");
            self.expect_kw("NULL")?;
            return Ok(Expr::IsNull(Box::new(l), neg));
        }
        let neg = self.eat_kw("NOT");
        if self.eat_kw("IN") {
            self.expect("(")?;
            let mut list = vec![self.expr()?];
            while self.eat(",") {
                list.push(self.expr()?);
            }
            self.expect(")")?;
            return Ok(Expr::In(Box::new(l), list, neg));
        }
        if self.eat_kw("BETWEEN") {
            let lo = self.add()?;
            self.expect_kw("AND")?;
            let hi = self.add()?;
            let b = Expr::Between(Box::new(l), Box::new(lo), Box::new(hi));
            return Ok(if neg { Expr::Not(Box::new(b)) } else { b });
        }
        if neg {
            return Err(format!("Expected IN or BETWEEN at {}", self.here()));
        }
        Ok(l)
    }

    fn add(&mut self) -> Result<Expr, String> {
        let mut l = self.mul()?;
        loop {
            let op = if self.eat("+") {
                "+"
            } else if self.eat("-") {
                "-"
            } else if self.eat("||") {
                "||"
            } else {
                return Ok(l);
            };
            self.operator()?;
            l = Expr::Bin(op, Box::new(l), Box::new(self.mul()?));
        }
    }

    fn mul(&mut self) -> Result<Expr, String> {
        let mut l = self.unary()?;
        loop {
            let op = if self.eat("*") {
                "*"
            } else if self.eat("/") {
                "/"
            } else {
                return Ok(l);
            };
            self.operator()?;
            l = Expr::Bin(op, Box::new(l), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat("-") {
            return Ok(Expr::Neg(Box::new(self.nested(Self::unary)?)));
        }
        self.eat("+");
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let Some(t) = self.peek().cloned() else {
            return Err("Unexpected end of statement".into());
        };
        self.i += 1;
        Ok(match t {
            Tok::Num(n) => Expr::Lit(number_literal(&n)?),
            Tok::Str(s) => Expr::Lit(Value::String(s)),
            Tok::Var(v) => Expr::Var(v),
            Tok::Sym("(") => {
                let e = self.expr()?;
                self.expect(")")?;
                e
            }
            Tok::Sym("[") => {
                let mut items = Vec::new();
                if !self.eat("]") {
                    loop {
                        items.push(self.expr()?);
                        if self.eat("]") {
                            break;
                        }
                        self.expect(",")?;
                    }
                }
                Expr::Array(items)
            }
            Tok::Sym("{") => {
                let mut items = Vec::new();
                if !self.eat("}") {
                    loop {
                        let k = match self.peek().cloned() {
                            Some(Tok::Str(s)) | Some(Tok::Ident(s)) => s,
                            _ => return Err(format!("Expected a field name at {}", self.here())),
                        };
                        self.i += 1;
                        self.expect(":")?;
                        items.push((k, self.expr()?));
                        if self.eat("}") {
                            break;
                        }
                        self.expect(",")?;
                    }
                }
                Expr::Map(items)
            }
            Tok::Ident(w) => {
                let u = w.to_ascii_uppercase();
                match u.as_str() {
                    "TRUE" => return Ok(Expr::Lit(json!(true))),
                    "FALSE" => return Ok(Expr::Lit(json!(false))),
                    "NULL" => return Ok(Expr::Lit(Value::Null)),
                    _ => {}
                }
                if self.eat("(") {
                    if u == "COUNT" && self.eat("*") {
                        self.expect(")")?;
                        return Ok(Expr::CountStar);
                    }
                    let mut args = Vec::new();
                    if !self.eat(")") {
                        loop {
                            args.push(self.expr()?);
                            if self.eat(")") {
                                break;
                            }
                            self.expect(",")?;
                        }
                    }
                    return Ok(Expr::Call(w.to_ascii_lowercase(), args));
                }
                self.i -= 1;
                Expr::Path(self.path()?)
            }
            t => return Err(format!("Unexpected {t:?}")),
        })
    }
}

fn number_literal(n: &str) -> Result<Value, String> {
    if !n.contains(['.', 'e', 'E']) {
        if let Ok(i) = n.parse::<i64>() {
            return Ok(json!(i));
        }
    }
    n.parse::<f64>()
        .map(|f| json!(f))
        .map_err(|_| format!("Invalid number {n}"))
}

fn skip_declare(p: &mut P) -> Result<(), String> {
    if p.eat_kw("DECLARE") {
        while matches!(p.peek(), Some(Tok::Var(_))) {
            p.i += 1;
            while !p.eat(";") {
                if p.peek().is_none() {
                    return Err("Unterminated DECLARE".into());
                }
                p.i += 1;
            }
        }
    }
    Ok(())
}

fn table_alias(p: &mut P) -> Result<(String, Option<String>), String> {
    let table = p.path()?.join(".");
    let alias = if p.eat_kw("AS") {
        Some(p.ident()?)
    } else {
        match p.peek() {
            Some(Tok::Ident(w))
                if ![
                    "WHERE",
                    "ORDER",
                    "GROUP",
                    "LIMIT",
                    "OFFSET",
                    "SET",
                    "RETURNING",
                    "VALUES",
                ]
                .iter()
                .any(|k| w.eq_ignore_ascii_case(k)) =>
            {
                Some(p.ident()?)
            }
            _ => None,
        }
    };
    Ok((table, alias))
}

fn returning(p: &mut P) -> Result<bool, String> {
    if p.eat_kw("RETURNING") {
        p.expect("*")?;
        return Ok(true);
    }
    Ok(false)
}

pub fn parse(src: &str) -> Result<Stmt, String> {
    let mut p = P::new(src)?;
    skip_declare(&mut p)?;
    let stmt = if p.eat_kw("SELECT") {
        let distinct = p.eat_kw("DISTINCT");
        let items = if p.eat("*") {
            None
        } else {
            let mut items = Vec::new();
            loop {
                let e = p.expr()?;
                let name = if p.eat_kw("AS") {
                    Some(p.ident()?)
                } else {
                    None
                };
                let name = name.unwrap_or_else(|| match &e {
                    Expr::Path(path) => path.last().cloned().unwrap_or_default(),
                    _ => format!("Column_{}", items.len() + 1),
                });
                items.push((e, name));
                if !p.eat(",") {
                    break;
                }
            }
            Some(items)
        };
        p.expect_kw("FROM")?;
        let (table, alias) = table_alias(&mut p)?;
        let filter = if p.eat_kw("WHERE") {
            Some(p.expr()?)
        } else {
            None
        };
        let mut group = Vec::new();
        if p.eat_kw("GROUP") {
            p.expect_kw("BY")?;
            loop {
                group.push(p.expr()?);
                if !p.eat(",") {
                    break;
                }
            }
        }
        let mut order = Vec::new();
        if p.eat_kw("ORDER") {
            p.expect_kw("BY")?;
            loop {
                let expr = p.expr()?;
                let desc = if p.eat_kw("DESC") {
                    true
                } else {
                    p.eat_kw("ASC");
                    false
                };
                let nulls_first = if p.eat_kw("NULLS") {
                    if p.eat_kw("FIRST") {
                        true
                    } else {
                        p.expect_kw("LAST")?;
                        false
                    }
                } else {
                    desc
                };
                order.push(Order {
                    expr,
                    desc,
                    nulls_first,
                });
                if !p.eat(",") {
                    break;
                }
            }
        }
        let limit = if p.eat_kw("LIMIT") {
            Some(p.add()?)
        } else {
            None
        };
        let offset = if p.eat_kw("OFFSET") {
            Some(p.add()?)
        } else {
            None
        };
        Stmt::Select {
            items,
            distinct,
            table,
            alias,
            filter,
            group,
            order,
            limit,
            offset,
        }
    } else if p.kw("INSERT") || p.kw("UPSERT") {
        let upsert = p.eat_kw("UPSERT");
        if !upsert {
            p.expect_kw("INSERT")?;
            if p.eat_kw("OR") {
                p.expect_kw("UPDATE")?;
            }
        }
        p.expect_kw("INTO")?;
        let table = p.path()?.join(".");
        if p.kw("AS") {
            p.i += 1;
            p.ident()?;
        }
        let columns = if p.eat("(") {
            let mut c = vec![p.ident()?];
            while p.eat(",") {
                c.push(p.ident()?);
            }
            p.expect(")")?;
            Some(c)
        } else {
            None
        };
        p.expect_kw("VALUES")?;
        p.expect("(")?;
        let mut values = vec![p.expr()?];
        while p.eat(",") {
            values.push(p.expr()?);
        }
        p.expect(")")?;
        let returning = returning(&mut p)?;
        Stmt::Insert {
            upsert,
            table,
            columns,
            values,
            returning,
        }
    } else if p.eat_kw("UPDATE") {
        let (table, alias) = table_alias(&mut p)?;
        p.expect_kw("SET")?;
        let mut sets = Vec::new();
        loop {
            let mut path = p.path()?;
            if alias.as_deref() == path.first().map(String::as_str) && path.len() > 1 {
                path.remove(0);
            }
            p.expect("=")?;
            sets.push((path, p.expr()?));
            if !p.eat(",") {
                break;
            }
            p.eat_kw("SET");
        }
        let filter = if p.eat_kw("WHERE") {
            Some(p.expr()?)
        } else {
            None
        };
        let returning = returning(&mut p)?;
        Stmt::Update {
            table,
            alias,
            sets,
            filter,
            returning,
        }
    } else if p.eat_kw("DELETE") {
        p.expect_kw("FROM")?;
        let (table, alias) = table_alias(&mut p)?;
        let filter = if p.eat_kw("WHERE") {
            Some(p.expr()?)
        } else {
            None
        };
        let returning = returning(&mut p)?;
        Stmt::Delete {
            table,
            alias,
            filter,
            returning,
        }
    } else {
        return Err(format!(
            "Expected SELECT, INSERT, UPSERT, UPDATE or DELETE at {}",
            p.here()
        ));
    };
    p.done()?;
    Ok(stmt)
}

/// Evaluation of expressions against one row (`None` when a path is missing).
pub struct Env<'a> {
    pub row: &'a Value,
    pub alias: Option<&'a str>,
    pub table: &'a str,
    pub vars: &'a Map<String, Value>,
    pub group: Option<&'a [Value]>,
}

fn type_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Number(_) => 2,
        Value::String(_) => 3,
        Value::Array(_) => 4,
        Value::Object(_) => 5,
    }
}

/// Order for `ORDER BY`, `min` and `max`; values of different types order by type.
pub fn order(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(i), Some(j)) => i.cmp(&j),
            _ => x
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&y.as_f64().unwrap_or(0.0)),
        },
        (Value::String(x), Value::String(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Array(x), Value::Array(y)) => {
            for (p, q) in x.iter().zip(y) {
                let o = order(p, q);
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        _ => type_rank(a).cmp(&type_rank(b)),
    }
}

fn comparable(a: &Value, b: &Value) -> bool {
    type_rank(a) == type_rank(b) && !a.is_null()
}

fn truthy(v: &Option<Value>) -> bool {
    v.as_ref().and_then(Value::as_bool).unwrap_or(false)
}

fn num(v: &Option<Value>) -> Option<f64> {
    v.as_ref().and_then(Value::as_f64)
}

fn arith(op: &str, x: &Option<Value>, y: &Option<Value>) -> Option<Value> {
    if op == "||" {
        let s = |v: &Option<Value>| match v {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Null) | None => None,
            Some(v) => Some(v.to_string()),
        };
        let (a, b) = (s(x)?, s(y)?);
        return (a.len() + b.len() <= MAX_TEXT).then(|| json!(a + &b));
    }
    let (a, b) = (x.as_ref()?, y.as_ref()?);
    if let (Some(i), Some(j)) = (a.as_i64(), b.as_i64()) {
        return match op {
            "+" => i.checked_add(j).map(|r| json!(r)),
            "-" => i.checked_sub(j).map(|r| json!(r)),
            "*" => i.checked_mul(j).map(|r| json!(r)),
            _ if j == 0 => None,
            _ => Some(json!(i / j)),
        };
    }
    let (i, j) = (a.as_f64()?, b.as_f64()?);
    Some(json!(match op {
        "+" => i + j,
        "-" => i - j,
        "*" => i * j,
        _ => i / j,
    }))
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

/// Results past this would let nested `concat`s exhaust memory.
const MAX_TEXT: usize = 1 << 20;

pub fn is_aggregate(name: &str) -> bool {
    matches!(name, "count" | "sum" | "avg" | "min" | "max")
}

pub fn has_aggregate(e: &Expr) -> bool {
    match e {
        Expr::CountStar => true,
        Expr::Call(n, a) => is_aggregate(n) || a.iter().any(has_aggregate),
        Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) | Expr::Exists(x) => has_aggregate(x),
        Expr::Bin(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) => {
            has_aggregate(a) || has_aggregate(b)
        }
        _ => false,
    }
}

impl Env<'_> {
    pub fn eval(&self, e: &Expr) -> Result<Option<Value>, String> {
        Ok(match e {
            Expr::Lit(v) => Some(v.clone()),
            Expr::Var(v) => Some(
                self.vars
                    .get(v)
                    .or_else(|| self.vars.get(v.trim_start_matches('$')))
                    .cloned()
                    .ok_or_else(|| format!("Variable {v} has not been bound"))?,
            ),
            Expr::Path(p) => {
                let mut segs = p.as_slice();
                if segs.len() > 1
                    && (Some(segs[0].as_str()) == self.alias
                        || segs[0].eq_ignore_ascii_case(self.table))
                {
                    segs = &segs[1..];
                }
                let mut v = Some(self.row);
                for s in segs {
                    v = v.and_then(|x| {
                        x.as_object().and_then(|o| {
                            o.get(s).or_else(|| {
                                o.iter()
                                    .find(|(k, _)| k.eq_ignore_ascii_case(s))
                                    .map(|(_, v)| v)
                            })
                        })
                    });
                }
                v.cloned()
            }
            Expr::Neg(x) => match self.eval(x)? {
                Some(Value::Number(n)) => match n.as_i64() {
                    Some(i) => Some(json!(-i)),
                    None => Some(json!(-n.as_f64().unwrap_or(0.0))),
                },
                Some(Value::Null) => Some(Value::Null),
                _ => None,
            },
            Expr::Bin(op, a, b) => {
                let (x, y) = (self.eval(a)?, self.eval(b)?);
                match *op {
                    "+" | "-" | "*" | "/" | "||" => {
                        if x.as_ref().is_some_and(Value::is_null)
                            || y.as_ref().is_some_and(Value::is_null)
                        {
                            Some(Value::Null)
                        } else {
                            arith(op, &x, &y)
                        }
                    }
                    _ => {
                        let (Some(x), Some(y)) = (x, y) else {
                            return Ok(Some(json!(false)));
                        };
                        if x.is_null() || y.is_null() {
                            return Ok(Some(Value::Null));
                        }
                        if !comparable(&x, &y) {
                            return Ok(Some(json!(*op == "!=")));
                        }
                        let o = order(&x, &y);
                        Some(json!(match *op {
                            "=" => o == Ordering::Equal,
                            "!=" => o != Ordering::Equal,
                            "<" => o == Ordering::Less,
                            "<=" => o != Ordering::Greater,
                            ">" => o == Ordering::Greater,
                            _ => o != Ordering::Less,
                        }))
                    }
                }
            }
            Expr::And(a, b) => Some(json!(truthy(&self.eval(a)?) && truthy(&self.eval(b)?))),
            Expr::Or(a, b) => Some(json!(truthy(&self.eval(a)?) || truthy(&self.eval(b)?))),
            Expr::Not(a) => match self.eval(a)? {
                Some(Value::Bool(b)) => Some(json!(!b)),
                _ => Some(Value::Null),
            },
            Expr::IsNull(a, neg) => {
                let v = self.eval(a)?;
                let null = v.as_ref().is_none_or(Value::is_null);
                Some(json!(null != *neg))
            }
            Expr::Exists(a) => Some(json!(self.eval(a)?.is_some())),
            Expr::In(a, list, neg) => {
                let Some(v) = self.eval(a)? else {
                    return Ok(Some(json!(false)));
                };
                let mut hit = false;
                for e in list {
                    if let Some(x) = self.eval(e)? {
                        hit |= comparable(&v, &x) && order(&v, &x) == Ordering::Equal;
                    }
                }
                Some(json!(hit != *neg))
            }
            Expr::Between(a, lo, hi) => {
                let (v, l, h) = (self.eval(a)?, self.eval(lo)?, self.eval(hi)?);
                match (v, l, h) {
                    (Some(v), Some(l), Some(h)) if comparable(&v, &l) && comparable(&v, &h) => {
                        Some(json!(
                            order(&v, &l) != Ordering::Less && order(&v, &h) != Ordering::Greater
                        ))
                    }
                    _ => Some(json!(false)),
                }
            }
            Expr::CountStar => Some(json!(self.group.map_or(0, <[Value]>::len))),
            Expr::Call(name, args) if is_aggregate(name) => {
                let rows = self.group.unwrap_or_default();
                let arg = args
                    .first()
                    .ok_or_else(|| format!("{name} needs an argument"))?;
                let mut vals = Vec::new();
                for r in rows {
                    let env = Env {
                        row: r,
                        group: None,
                        ..*self
                    };
                    if let Some(v) = env.eval(arg)?.filter(|v| !v.is_null()) {
                        vals.push(v);
                    }
                }
                aggregate(name, &vals)
            }
            Expr::Call(name, args) => {
                let a: Vec<Option<Value>> = args
                    .iter()
                    .map(|x| self.eval(x))
                    .collect::<Result<_, _>>()?;
                call(name, &a)?
            }
            Expr::Array(items) => Some(Value::Array(
                items
                    .iter()
                    .map(|x| self.eval(x).map(|v| v.unwrap_or(Value::Null)))
                    .collect::<Result<_, _>>()?,
            )),
            Expr::Map(items) => {
                let mut m = Map::new();
                for (k, x) in items {
                    if let Some(v) = self.eval(x)? {
                        m.insert(k.clone(), v);
                    }
                }
                Some(Value::Object(m))
            }
        })
    }

    pub fn test(&self, e: &Expr) -> Result<bool, String> {
        Ok(truthy(&self.eval(e)?))
    }
}

fn aggregate(name: &str, vals: &[Value]) -> Option<Value> {
    match name {
        "count" => Some(json!(vals.len())),
        "sum" | "avg" => {
            let nums: Vec<&Value> = vals.iter().filter(|v| v.is_number()).collect();
            if nums.is_empty() {
                return Some(Value::Null);
            }
            let ints: Option<Vec<i64>> = nums.iter().map(|v| v.as_i64()).collect();
            let total: f64 = nums.iter().filter_map(|v| v.as_f64()).sum();
            match (name, ints) {
                ("sum", Some(i)) => Some(json!(i.iter().sum::<i64>())),
                ("sum", None) => Some(json!(total)),
                _ => Some(json!(total / nums.len() as f64)),
            }
        }
        "min" => vals
            .iter()
            .min_by(|a, b| order(a, b))
            .cloned()
            .or(Some(Value::Null)),
        _ => vals
            .iter()
            .max_by(|a, b| order(a, b))
            .cloned()
            .or(Some(Value::Null)),
    }
}

fn call(name: &str, a: &[Option<Value>]) -> Result<Option<Value>, String> {
    let s = |i: usize| a.get(i).and_then(|v| v.as_ref()).and_then(Value::as_str);
    Ok(match name {
        "size" => match a.first().cloned().flatten() {
            Some(Value::Array(x)) => Some(json!(x.len())),
            Some(Value::Object(x)) => Some(json!(x.len())),
            Some(Value::Null) => Some(Value::Null),
            _ => None,
        },
        "lower" => s(0).map(|x| json!(x.to_lowercase())),
        "upper" => s(0).map(|x| json!(x.to_uppercase())),
        "length" => s(0).map(|x| json!(x.chars().count())),
        "trim" => s(0).map(|x| json!(x.trim())),
        "concat" => {
            let mut out = String::new();
            for v in a {
                match v {
                    Some(Value::String(s)) => out.push_str(s),
                    Some(Value::Null) | None => {}
                    Some(v) => out.push_str(&v.to_string()),
                }
                if out.len() > MAX_TEXT {
                    return Err("concat: the result is too long".into());
                }
            }
            Some(json!(out))
        }
        "substring" => {
            let Some(x) = s(0) else { return Ok(None) };
            let start = num(a.get(1).unwrap_or(&None)).unwrap_or(0.0).max(0.0) as usize;
            let len = num(a.get(2).unwrap_or(&None)).map_or(usize::MAX, |n| n.max(0.0) as usize);
            Some(json!(x.chars().skip(start).take(len).collect::<String>()))
        }
        "starts_with" => Some(json!(s(0).zip(s(1)).is_some_and(|(x, p)| x.starts_with(p)))),
        "ends_with" => Some(json!(s(0).zip(s(1)).is_some_and(|(x, p)| x.ends_with(p)))),
        "contains" => Some(json!(s(0).zip(s(1)).is_some_and(|(x, p)| x.contains(p)))),
        "abs" => num(a.first().unwrap_or(&None)).map(|n| {
            a[0].as_ref()
                .and_then(Value::as_i64)
                .map_or(json!(n.abs()), |i| json!(i.abs()))
        }),
        "round" => num(a.first().unwrap_or(&None)).map(|n| json!(n.round())),
        "floor" => num(a.first().unwrap_or(&None)).map(|n| json!(n.floor())),
        "ceil" => num(a.first().unwrap_or(&None)).map(|n| json!(n.ceil())),
        _ => return Err(format!("Unknown function {name}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_evaluates() {
        let s = parse("DECLARE $m INTEGER; SELECT t.id, t.info.city AS c, n * 2 FROM users t WHERE t.n >= $m AND city IN ('Oslo', 'Rome') ORDER BY n DESC LIMIT 3").unwrap();
        let Stmt::Select {
            items: Some(items),
            filter: Some(f),
            alias,
            ..
        } = s
        else {
            panic!()
        };
        assert_eq!(
            items.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
            ["id", "c", "Column_3"]
        );
        let vars: Map<String, Value> = [("$m".to_string(), json!(2))].into_iter().collect();
        let row = json!({"id": 1, "n": 3, "city": "Oslo", "info": {"city": "Oslo"}});
        let env = Env {
            row: &row,
            alias: alias.as_deref(),
            table: "users",
            vars: &vars,
            group: None,
        };
        assert!(env.test(&f).unwrap());
        assert_eq!(env.eval(&items[1].0).unwrap(), Some(json!("Oslo")));
        assert!(parse("UPDATE users u SET u.n = u.n + 1 WHERE id = 1 RETURNING *").is_ok());
        assert!(parse("SELEC * FROM t").is_err());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    use super::parse;

    #[test]
    fn deep_and_long_statements_are_refused() {
        let select = "SELECT * FROM t WHERE ";
        for open in ["(", "NOT ", "-", "[", "{'a':", "concat("] {
            assert!(
                parse(&format!("{select}{}1", open.repeat(100_000))).is_err(),
                "{open}"
            );
        }
        for tail in [" + 1", " || 'a'", " * 2", ".b"] {
            assert!(
                parse(&format!("{select}a{}", tail.repeat(100_000))).is_err(),
                "{tail}"
            );
        }
        let ddl = format!("CREATE TABLE t(a {}STRING", "ARRAY(".repeat(100_000));
        assert!(crate::ddl::parse(&ddl).is_err());
        assert!(crate::ddl::parse("CREATE TABLE t(a BINARY(").is_err());
    }

    #[test]
    fn the_largest_accepted_statements_evaluate() {
        let row = serde_json::json!({"a": 1});
        let vars = serde_json::Map::new();
        let env = super::Env {
            row: &row,
            alias: None,
            table: "t",
            vars: &vars,
            group: None,
        };
        for filter in [
            format!("{}a{} = 1", "(".repeat(60), ")".repeat(60)),
            format!("a{} > 0", " + a".repeat(200)),
            vec!["a = 1"; 20_000].join(" OR "),
        ] {
            let stmt = parse(&format!("SELECT * FROM t WHERE {filter}")).unwrap();
            let super::Stmt::Select {
                filter: Some(f), ..
            } = stmt
            else {
                panic!("not a select")
            };
            assert!(env.test(&f).unwrap());
        }
    }
}
