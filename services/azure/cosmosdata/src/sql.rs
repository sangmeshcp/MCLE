//! The Cosmos DB for NoSQL query language: parsing and evaluation over JSON documents.
//! `None` stands for `undefined`.

use serde_json::{json, Map, Number, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Param(String),
    Str(String),
    Num(f64),
    Sym(&'static str),
}

const SYMS: &[&str] = &[
    "!=", "<>", "<=", ">=", "||", "??", "=", "<", ">", "+", "-", "*", "/", "%", "(", ")", "[", "]",
    "{", "}", ",", ".", ":", "?", "&", "|", "^", "~",
];

fn tokens(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    'outer: while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '\'' || c == '"' {
            let q = c;
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != q {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    s.push(match chars[i] {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        'u' => {
                            let hex: String = chars
                                .get(i + 1..i + 5)
                                .map(|h| h.iter().collect())
                                .unwrap_or_default();
                            i += 4;
                            u32::from_str_radix(&hex, 16)
                                .ok()
                                .and_then(char::from_u32)
                                .ok_or("bad \\u escape")?
                        }
                        o => o,
                    });
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            if i >= chars.len() {
                return Err("unterminated string literal".into());
            }
            i += 1;
            out.push(Tok::Str(s));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) {
            let start = i;
            if c == '0' && matches!(chars.get(i + 1), Some('x' | 'X')) {
                i += 2;
                while i < chars.len() && chars[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let hex: String = chars[start + 2..i].iter().collect();
                out.push(Tok::Num(
                    i64::from_str_radix(&hex, 16).map_err(|e| e.to_string())? as f64,
                ));
                continue;
            }
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || chars[i] == '.'
                    || matches!(chars[i], 'e' | 'E')
                    || (matches!(chars[i], '+' | '-') && matches!(chars[i - 1], 'e' | 'E')))
            {
                i += 1;
            }
            let raw: String = chars[start..i].iter().collect();
            out.push(Tok::Num(
                raw.parse().map_err(|_| format!("bad number {raw}"))?,
            ));
            continue;
        }
        if c == '@' || c.is_alphabetic() || c == '_' || c == '$' {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let w: String = chars[start..i].iter().collect();
            out.push(if let Some(p) = w.strip_prefix('@') {
                Tok::Param(p.to_string())
            } else {
                Tok::Ident(w)
            });
            continue;
        }
        for s in SYMS {
            if chars[i..].starts_with(&s.chars().collect::<Vec<_>>()) {
                out.push(Tok::Sym(s));
                i += s.len();
                continue 'outer;
            }
        }
        return Err(format!("Syntax error, invalid token '{c}'."));
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub enum Expr {
    Lit(Option<Value>),
    Param(String),
    Ident(String),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Unary(&'static str, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Between(Box<Expr>, Box<Expr>, Box<Expr>, bool),
    In(Box<Expr>, Vec<Expr>, bool),
    Like(Box<Expr>, Box<Expr>, bool),
    Call(String, Vec<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
}

#[derive(Clone, Debug)]
pub enum Select {
    Star,
    Value(Expr),
    List(Vec<(Expr, Option<String>)>),
}

#[derive(Clone, Debug)]
pub struct Query {
    pub select: Select,
    pub distinct: bool,
    pub top: Option<Expr>,
    /// The root alias, then each `JOIN alias IN expr`.
    pub root: String,
    pub root_path: Vec<String>,
    pub joins: Vec<(String, Expr)>,
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub order_by: Vec<(Expr, bool)>,
    pub offset: Option<Expr>,
    pub limit: Option<Expr>,
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    nesting: usize,
    operators: usize,
}

/// Parentheses, calls and prefix operators inside one another; each costs several stack frames.
const MAX_NESTING: usize = 96;
/// Arithmetic and member operators, which build a tree as tall as the chain is long.
const MAX_OPERATORS: usize = 200;
/// Each `JOIN` multiplies the rows of a document.
const MAX_JOINS: usize = 10;

const RESERVED: &[&str] = &[
    "select", "from", "where", "order", "by", "group", "offset", "limit", "join", "in", "and",
    "or", "not", "between", "as", "asc", "desc", "top", "value", "distinct", "like", "escape",
];

impl Parser {
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        if self.nesting == 0 {
            self.operators = 0;
        }
        if self.nesting == MAX_NESTING {
            return Err("Syntax error, the query is nested too deeply.".into());
        }
        self.nesting += 1;
        let out = f(self);
        self.nesting -= 1;
        out
    }

    /// The terms of an `and` or `or` chain. They join into a balanced tree, so only the tallest
    /// of them counts towards the operators above it.
    fn terms<T>(
        &mut self,
        term: fn(&mut Self) -> Result<T, String>,
        more: impl Fn(&mut Self) -> bool,
    ) -> Result<Vec<T>, String> {
        let base = self.operators;
        let mut peak = base;
        let mut out = Vec::new();
        loop {
            self.operators = base;
            out.push(term(self)?);
            peak = peak.max(self.operators);
            if !more(self) {
                self.operators = peak;
                return Ok(out);
            }
        }
    }

    fn operator(&mut self) -> Result<(), String> {
        self.operators += 1;
        if self.operators > MAX_OPERATORS {
            return Err("Syntax error, the query has too many operators.".into());
        }
        Ok(())
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn kw(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(x)) if x.eq_ignore_ascii_case(w))
    }

    fn kw_at(&self, off: usize, w: &str) -> bool {
        matches!(self.toks.get(self.pos + off), Some(Tok::Ident(x)) if x.eq_ignore_ascii_case(w))
    }

    fn eat_kw(&mut self, w: &str) -> bool {
        let hit = self.kw(w);
        if hit {
            self.pos += 1;
        }
        hit
    }

    fn sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Sym(x)) if *x == s)
    }

    fn eat_sym(&mut self, s: &str) -> bool {
        let hit = self.sym(s);
        if hit {
            self.pos += 1;
        }
        hit
    }

    fn expect_sym(&mut self, s: &str) -> Result<(), String> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            Err(format!("Syntax error, expected '{s}'."))
        }
    }

    fn expect_kw(&mut self, w: &str) -> Result<(), String> {
        if self.eat_kw(w) {
            Ok(())
        } else {
            Err(format!("Syntax error, expected '{w}'."))
        }
    }

    fn ident(&mut self) -> Result<String, String> {
        match self.peek().cloned() {
            Some(Tok::Ident(w)) if !RESERVED.contains(&w.to_ascii_lowercase().as_str()) => {
                self.pos += 1;
                Ok(w)
            }
            _ => Err("Syntax error, expected an identifier.".into()),
        }
    }

    fn query(&mut self) -> Result<Query, String> {
        self.expect_kw("select")?;
        let distinct = self.eat_kw("distinct");
        let top = if self.eat_kw("top") {
            Some(self.primary()?)
        } else {
            None
        };
        let select = if self.eat_sym("*") {
            Select::Star
        } else if self.eat_kw("value") {
            Select::Value(self.expr()?)
        } else {
            let mut items = Vec::new();
            loop {
                let e = self.expr()?;
                let named = self.eat_kw("as")
                    || matches!(self.peek(), Some(Tok::Ident(w)) if !RESERVED.contains(&w.to_ascii_lowercase().as_str()));
                let alias = if named { Some(self.ident()?) } else { None };
                items.push((e, alias));
                if !self.eat_sym(",") {
                    break;
                }
            }
            Select::List(items)
        };
        let mut root = "root".to_string();
        let mut root_path = Vec::new();
        let mut joins = Vec::new();
        if self.eat_kw("from") {
            let first = self.ident()?;
            if self.eat_kw("in") {
                // `FROM t IN c.tags` iterates the array.
                let (_, path) = self.root_path()?;
                root = first;
                root_path = path;
                root_path.push("[]".into());
            } else {
                root = first.clone();
                while self.eat_sym(".") {
                    root_path.push(self.ident()?);
                }
                if self.eat_kw("as")
                    || matches!(self.peek(), Some(Tok::Ident(w)) if !RESERVED.contains(&w.to_ascii_lowercase().as_str()))
                {
                    root = self.ident()?;
                }
            }
            while self.eat_kw("join") {
                if joins.len() == MAX_JOINS {
                    return Err("The query has too many JOIN clauses.".into());
                }
                let alias = self.ident()?;
                self.expect_kw("in")?;
                joins.push((alias, self.expr()?));
            }
        }
        let filter = if self.eat_kw("where") {
            Some(self.expr()?)
        } else {
            None
        };
        let mut group_by = Vec::new();
        if self.kw("group") && self.kw_at(1, "by") {
            self.pos += 2;
            loop {
                group_by.push(self.expr()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let mut order_by = Vec::new();
        if self.kw("order") && self.kw_at(1, "by") {
            self.pos += 2;
            loop {
                let e = self.expr()?;
                let desc = if self.eat_kw("desc") {
                    true
                } else {
                    self.eat_kw("asc");
                    false
                };
                order_by.push((e, desc));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let (mut offset, mut limit) = (None, None);
        if self.eat_kw("offset") {
            offset = Some(self.primary()?);
            self.expect_kw("limit")?;
            limit = Some(self.primary()?);
        }
        if self.pos != self.toks.len() {
            return Err(format!(
                "Syntax error, incorrect syntax near '{}'.",
                tok_text(&self.toks[self.pos])
            ));
        }
        Ok(Query {
            select,
            distinct,
            top,
            root,
            root_path,
            joins,
            filter,
            group_by,
            order_by,
            offset,
            limit,
        })
    }

    fn root_path(&mut self) -> Result<(String, Vec<String>), String> {
        let r = self.ident()?;
        let mut path = Vec::new();
        loop {
            if self.eat_sym(".") {
                path.push(self.ident()?);
            } else if self.sym("[") {
                self.pos += 1;
                match self.peek().cloned() {
                    Some(Tok::Str(s)) => path.push(s),
                    _ => return Err("Syntax error, expected a property name.".into()),
                }
                self.pos += 1;
                self.expect_sym("]")?;
            } else {
                break;
            }
        }
        Ok((r, path))
    }

    fn expr(&mut self) -> Result<Expr, String> {
        self.nested(Self::ternary)
    }

    fn ternary(&mut self) -> Result<Expr, String> {
        let c = self.or()?;
        if self.eat_sym("?") {
            let a = self.expr()?;
            self.expect_sym(":")?;
            let b = self.expr()?;
            return Ok(Expr::Ternary(Box::new(c), Box::new(a), Box::new(b)));
        }
        Ok(c)
    }

    fn or(&mut self) -> Result<Expr, String> {
        let terms = self.terms(Self::and, |p| p.eat_kw("or"))?;
        let join = |a, b| Expr::Binary("or".into(), Box::new(a), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "Syntax error.".into())
    }

    fn and(&mut self) -> Result<Expr, String> {
        let terms = self.terms(Self::not, |p| p.eat_kw("and"))?;
        let join = |a, b| Expr::Binary("and".into(), Box::new(a), Box::new(b));
        balanced(terms, &join).ok_or_else(|| "Syntax error.".into())
    }

    fn not(&mut self) -> Result<Expr, String> {
        if self.eat_kw("not") {
            return Ok(Expr::Unary("not", Box::new(self.nested(Self::not)?)));
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Result<Expr, String> {
        let left = self.coalesce()?;
        let negated = self.kw("not")
            && (self.kw_at(1, "between") || self.kw_at(1, "in") || self.kw_at(1, "like"));
        if negated {
            self.pos += 1;
        }
        if self.eat_kw("between") {
            let lo = self.coalesce()?;
            self.expect_kw("and")?;
            let hi = self.coalesce()?;
            return Ok(Expr::Between(
                Box::new(left),
                Box::new(lo),
                Box::new(hi),
                negated,
            ));
        }
        if self.eat_kw("in") {
            self.expect_sym("(")?;
            let mut items = Vec::new();
            if !self.sym(")") {
                loop {
                    items.push(self.expr()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            self.expect_sym(")")?;
            return Ok(Expr::In(Box::new(left), items, negated));
        }
        if self.eat_kw("like") {
            let pat = self.coalesce()?;
            if self.eat_kw("escape") {
                self.coalesce()?;
            }
            return Ok(Expr::Like(Box::new(left), Box::new(pat), negated));
        }
        for op in ["=", "!=", "<>", "<=", ">=", "<", ">"] {
            if self.eat_sym(op) {
                let right = self.coalesce()?;
                let op = if op == "<>" { "!=" } else { op };
                return Ok(Expr::Binary(op.into(), Box::new(left), Box::new(right)));
            }
        }
        Ok(left)
    }

    fn coalesce(&mut self) -> Result<Expr, String> {
        let mut e = self.concat()?;
        while self.eat_sym("??") {
            self.operator()?;
            e = Expr::Binary("??".into(), Box::new(e), Box::new(self.concat()?));
        }
        Ok(e)
    }

    fn concat(&mut self) -> Result<Expr, String> {
        let mut e = self.additive()?;
        while self.eat_sym("||") {
            self.operator()?;
            e = Expr::Binary("||".into(), Box::new(e), Box::new(self.additive()?));
        }
        Ok(e)
    }

    fn additive(&mut self) -> Result<Expr, String> {
        let mut e = self.multiplicative()?;
        loop {
            let op = if self.eat_sym("+") {
                "+"
            } else if self.eat_sym("-") {
                "-"
            } else {
                return Ok(e);
            };
            self.operator()?;
            e = Expr::Binary(op.into(), Box::new(e), Box::new(self.multiplicative()?));
        }
    }

    fn multiplicative(&mut self) -> Result<Expr, String> {
        let mut e = self.unary()?;
        loop {
            let op = if self.eat_sym("*") {
                "*"
            } else if self.eat_sym("/") {
                "/"
            } else if self.eat_sym("%") {
                "%"
            } else {
                return Ok(e);
            };
            self.operator()?;
            e = Expr::Binary(op.into(), Box::new(e), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat_sym("-") {
            return Ok(Expr::Unary("-", Box::new(self.nested(Self::unary)?)));
        }
        if self.eat_sym("+") {
            return self.nested(Self::unary);
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.primary()?;
        loop {
            if self.eat_sym(".") {
                self.operator()?;
                let name = match self.peek().cloned() {
                    Some(Tok::Ident(w)) => w,
                    _ => return Err("Syntax error, expected a property name.".into()),
                };
                self.pos += 1;
                e = Expr::Member(Box::new(e), name);
            } else if self.eat_sym("[") {
                self.operator()?;
                let idx = self.expr()?;
                self.expect_sym("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else {
                return Ok(e);
            }
        }
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let t = self
            .peek()
            .cloned()
            .ok_or("Syntax error, unexpected end of query.")?;
        self.pos += 1;
        Ok(match t {
            Tok::Str(s) => Expr::Lit(Some(json!(s))),
            Tok::Num(n) => Expr::Lit(Some(number(n))),
            Tok::Param(p) => Expr::Param(p),
            Tok::Sym("(") => {
                let e = self.expr()?;
                self.expect_sym(")")?;
                e
            }
            Tok::Sym("[") => {
                let mut items = Vec::new();
                if !self.sym("]") {
                    loop {
                        items.push(self.expr()?);
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                }
                self.expect_sym("]")?;
                Expr::Array(items)
            }
            Tok::Sym("{") => {
                let mut fields = Vec::new();
                if !self.sym("}") {
                    loop {
                        let k = match self.peek().cloned() {
                            Some(Tok::Str(s) | Tok::Ident(s)) => s,
                            _ => return Err("Syntax error, expected a property name.".into()),
                        };
                        self.pos += 1;
                        self.expect_sym(":")?;
                        fields.push((k, self.expr()?));
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                }
                self.expect_sym("}")?;
                Expr::Object(fields)
            }
            Tok::Ident(w) => match w.to_ascii_lowercase().as_str() {
                "true" => Expr::Lit(Some(json!(true))),
                "false" => Expr::Lit(Some(json!(false))),
                "null" => Expr::Lit(Some(Value::Null)),
                "undefined" => Expr::Lit(None),
                _ if self.sym("(") => {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !self.sym(")") {
                        loop {
                            args.push(self.expr()?);
                            if !self.eat_sym(",") {
                                break;
                            }
                        }
                    }
                    self.expect_sym(")")?;
                    Expr::Call(w.to_ascii_lowercase(), args)
                }
                _ if self.sym(".") && w.eq_ignore_ascii_case("udf") => {
                    return Err("User-defined functions are not supported.".into())
                }
                _ => Expr::Ident(w),
            },
            t => {
                return Err(format!(
                    "Syntax error, incorrect syntax near '{}'.",
                    tok_text(&t)
                ))
            }
        })
    }
}

fn tok_text(t: &Tok) -> String {
    match t {
        Tok::Ident(w) => w.clone(),
        Tok::Param(p) => format!("@{p}"),
        Tok::Str(s) => format!("'{s}'"),
        Tok::Num(n) => n.to_string(),
        Tok::Sym(s) => s.to_string(),
    }
}

pub fn parse(src: &str) -> Result<Query, String> {
    Parser {
        toks: tokens(src)?,
        pos: 0,
        nesting: 0,
        operators: 0,
    }
    .query()
}

/// Parses a bare condition, as in a patch's `FROM c WHERE …` predicate.
pub fn parse_condition(src: &str) -> Result<Query, String> {
    parse(&format!("SELECT * {src}"))
}

pub fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
        json!(n as i64)
    } else {
        Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

type Row = BTreeMap<String, Value>;

pub struct Ctx<'a> {
    pub params: &'a Map<String, Value>,
}

fn type_rank(v: &Option<Value>) -> u8 {
    match v {
        None => 0,
        Some(Value::Null) => 1,
        Some(Value::Bool(_)) => 2,
        Some(Value::Number(_)) => 3,
        Some(Value::String(_)) => 4,
        Some(Value::Array(_)) => 5,
        Some(Value::Object(_)) => 6,
    }
}

/// The ordering `ORDER BY` uses: by type, then by value.
pub fn order(a: &Option<Value>, b: &Option<Value>) -> Ordering {
    type_rank(a).cmp(&type_rank(b)).then_with(|| match (a, b) {
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x.cmp(y),
        (Some(Value::Number(x)), Some(Value::Number(y))) => x
            .as_f64()
            .partial_cmp(&y.as_f64())
            .unwrap_or(Ordering::Equal),
        (Some(Value::String(x)), Some(Value::String(y))) => x.cmp(y),
        (Some(x), Some(y)) => x.to_string().cmp(&y.to_string()),
        _ => Ordering::Equal,
    })
}

/// Comparison of two values of the same primitive type; `None` otherwise.
fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64()?.partial_cmp(&y.as_f64()?),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Null, Value::Null) => Some(Ordering::Equal),
        (Value::Array(_), Value::Array(_)) | (Value::Object(_), Value::Object(_)) => {
            (a == b).then_some(Ordering::Equal)
        }
        _ => None,
    }
}

fn truthy(v: &Option<Value>) -> bool {
    matches!(v, Some(Value::Bool(true)))
}

fn num(v: &Option<Value>) -> Option<f64> {
    v.as_ref()?.as_f64()
}

fn string(v: &Option<Value>) -> Option<&str> {
    v.as_ref()?.as_str()
}

fn like(s: &str, pat: &str) -> bool {
    let s: Vec<char> = s.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    let (mut si, mut pi, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && p[pi] == '%' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '_' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if let Some(at) = star {
            pi = at + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '%')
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

/// Results past this would let nested `CONCAT`, `REPLACE` or `REPLICATE` exhaust memory.
const MAX_TEXT: usize = 2 << 20;
const MAX_ITEMS: usize = 100_000;

const AGGREGATES: &[&str] = &["count", "sum", "avg", "min", "max"];

pub fn has_aggregate(e: &Expr) -> bool {
    match e {
        Expr::Call(n, args) => AGGREGATES.contains(&n.as_str()) || args.iter().any(has_aggregate),
        Expr::Member(a, _) | Expr::Unary(_, a) => has_aggregate(a),
        Expr::Index(a, b) | Expr::Binary(_, a, b) | Expr::Like(a, b, _) => {
            has_aggregate(a) || has_aggregate(b)
        }
        Expr::Between(a, b, c, _) | Expr::Ternary(a, b, c) => {
            has_aggregate(a) || has_aggregate(b) || has_aggregate(c)
        }
        Expr::In(a, l, _) => has_aggregate(a) || l.iter().any(has_aggregate),
        Expr::Array(l) => l.iter().any(has_aggregate),
        Expr::Object(f) => f.iter().any(|(_, e)| has_aggregate(e)),
        _ => false,
    }
}

impl Ctx<'_> {
    /// Evaluates `e` for one row; `group` holds the rows of the group for aggregates.
    fn eval(&self, e: &Expr, row: &Row, group: Option<&[Row]>) -> Result<Option<Value>, String> {
        Ok(match e {
            Expr::Lit(v) => v.clone(),
            Expr::Param(p) => Some(
                self.params
                    .get(p)
                    .cloned()
                    .ok_or_else(|| format!("The parameter @{p} is not defined."))?,
            ),
            Expr::Ident(n) => match row.get(n) {
                Some(v) => Some(v.clone()),
                None => return Err(format!("Identifier '{n}' could not be resolved.")),
            },
            Expr::Member(base, name) => match self.eval(base, row, group)? {
                Some(Value::Object(o)) => o.get(name).cloned(),
                _ => None,
            },
            Expr::Index(base, idx) => {
                match (self.eval(base, row, group)?, self.eval(idx, row, group)?) {
                    (Some(Value::Object(o)), Some(Value::String(k))) => o.get(&k).cloned(),
                    (Some(Value::Array(a)), Some(Value::Number(n))) => {
                        n.as_u64().and_then(|i| a.get(i as usize).cloned())
                    }
                    _ => None,
                }
            }
            Expr::Unary(op, a) => {
                let v = self.eval(a, row, group)?;
                match *op {
                    "not" => match v {
                        Some(Value::Bool(b)) => Some(json!(!b)),
                        _ => None,
                    },
                    _ => num(&v).map(|n| number(-n)),
                }
            }
            Expr::Binary(op, a, b) => {
                let x = self.eval(a, row, group)?;
                match op.as_str() {
                    "and" => {
                        if x == Some(json!(false)) {
                            return Ok(Some(json!(false)));
                        }
                        let y = self.eval(b, row, group)?;
                        match (x, y) {
                            (_, Some(Value::Bool(false))) => Some(json!(false)),
                            (Some(Value::Bool(true)), Some(Value::Bool(true))) => Some(json!(true)),
                            _ => None,
                        }
                    }
                    "or" => {
                        if x == Some(json!(true)) {
                            return Ok(Some(json!(true)));
                        }
                        let y = self.eval(b, row, group)?;
                        match (x, y) {
                            (_, Some(Value::Bool(true))) => Some(json!(true)),
                            (Some(Value::Bool(false)), Some(Value::Bool(false))) => {
                                Some(json!(false))
                            }
                            _ => None,
                        }
                    }
                    "??" => match x {
                        Some(v) => Some(v),
                        None => self.eval(b, row, group)?,
                    },
                    _ => {
                        let y = self.eval(b, row, group)?;
                        binary(op, x, y)
                    }
                }
            }
            Expr::Between(v, lo, hi, neg) => {
                let (v, lo, hi) = (
                    self.eval(v, row, group)?,
                    self.eval(lo, row, group)?,
                    self.eval(hi, row, group)?,
                );
                match (v, lo, hi) {
                    (Some(v), Some(lo), Some(hi)) => match (compare(&v, &lo), compare(&v, &hi)) {
                        (Some(a), Some(b)) => Some(json!(
                            (a != Ordering::Less && b != Ordering::Greater) != *neg
                        )),
                        _ => None,
                    },
                    _ => None,
                }
            }
            Expr::In(v, items, neg) => {
                let v = self.eval(v, row, group)?;
                let Some(v) = v else { return Ok(None) };
                let mut hit = false;
                for i in items {
                    if self
                        .eval(i, row, group)?
                        .is_some_and(|x| compare(&v, &x) == Some(Ordering::Equal))
                    {
                        hit = true;
                        break;
                    }
                }
                Some(json!(hit != *neg))
            }
            Expr::Like(v, p, neg) => match (self.eval(v, row, group)?, self.eval(p, row, group)?) {
                (Some(Value::String(s)), Some(Value::String(p))) => {
                    Some(json!(like(&s, &p) != *neg))
                }
                _ => None,
            },
            Expr::Ternary(c, a, b) => {
                if truthy(&self.eval(c, row, group)?) {
                    self.eval(a, row, group)?
                } else {
                    self.eval(b, row, group)?
                }
            }
            Expr::Array(items) => {
                let mut out = Vec::new();
                for i in items {
                    if let Some(v) = self.eval(i, row, group)? {
                        out.push(v);
                    }
                }
                Some(Value::Array(out))
            }
            Expr::Object(fields) => {
                let mut o = Map::new();
                for (k, e) in fields {
                    if let Some(v) = self.eval(e, row, group)? {
                        o.insert(k.clone(), v);
                    }
                }
                Some(Value::Object(o))
            }
            Expr::Call(name, args) if AGGREGATES.contains(&name.as_str()) => {
                let rows = group.ok_or_else(|| format!("'{name}' is not allowed here."))?;
                let arg = args
                    .first()
                    .ok_or_else(|| format!("'{name}' needs an argument."))?;
                let mut vals = Vec::new();
                for r in rows {
                    if let Some(v) = self.eval(arg, r, None)? {
                        vals.push(v);
                    }
                }
                aggregate(name, &vals)
            }
            Expr::Call(name, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a, row, group)?);
                }
                call(name, &vals)?
            }
        })
    }
}

fn aggregate(name: &str, vals: &[Value]) -> Option<Value> {
    let nums: Vec<f64> = vals.iter().filter_map(Value::as_f64).collect();
    match name {
        "count" => Some(json!(vals.len())),
        "sum" => (nums.len() == vals.len()).then(|| number(nums.iter().sum())),
        "avg" => (nums.len() == vals.len() && !nums.is_empty())
            .then(|| number(nums.iter().sum::<f64>() / nums.len() as f64)),
        "min" | "max" => {
            let mut it = vals.iter().cloned().map(Some);
            let first = it.next()?;
            Some(it.fold(first, |acc, v| {
                let o = order(&v, &acc);
                if (name == "min" && o == Ordering::Less)
                    || (name == "max" && o == Ordering::Greater)
                {
                    v
                } else {
                    acc
                }
            })?)
        }
        _ => None,
    }
}

fn binary(op: &str, x: Option<Value>, y: Option<Value>) -> Option<Value> {
    let (x, y) = (x?, y?);
    match op {
        "=" | "!=" | "<" | "<=" | ">" | ">=" => {
            let o = compare(&x, &y)?;
            Some(json!(match op {
                "=" => o == Ordering::Equal,
                "!=" => o != Ordering::Equal,
                "<" => o == Ordering::Less,
                "<=" => o != Ordering::Greater,
                ">" => o == Ordering::Greater,
                _ => o != Ordering::Less,
            }))
        }
        "||" => Some(json!(format!("{}{}", x.as_str()?, y.as_str()?))),
        _ => {
            let (a, b) = (x.as_f64()?, y.as_f64()?);
            let r = match op {
                "+" => a + b,
                "-" => a - b,
                "*" => a * b,
                "/" if b != 0.0 => a / b,
                "%" if b != 0.0 => a % b,
                _ => return None,
            };
            Some(number(r))
        }
    }
}

fn call(name: &str, a: &[Option<Value>]) -> Result<Option<Value>, String> {
    let arg = |i: usize| a.get(i).cloned().flatten();
    let s = |i: usize| a.get(i).and_then(string).map(str::to_string);
    let ci = truthy(&arg(2));
    let fold = |x: String| if ci { x.to_lowercase() } else { x };
    let b = |v: bool| Some(json!(v));
    Ok(match name {
        "is_defined" => b(arg(0).is_some()),
        "is_null" => b(arg(0) == Some(Value::Null)),
        "is_string" => b(matches!(arg(0), Some(Value::String(_)))),
        "is_number" => b(matches!(arg(0), Some(Value::Number(_)))),
        "is_bool" => b(matches!(arg(0), Some(Value::Bool(_)))),
        "is_array" => b(matches!(arg(0), Some(Value::Array(_)))),
        "is_object" => b(matches!(arg(0), Some(Value::Object(_)))),
        "is_primitive" => b(matches!(
            arg(0),
            Some(Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null)
        )),
        "startswith" => match (s(0), s(1)) {
            (Some(x), Some(p)) => b(fold(x).starts_with(&fold(p))),
            _ => None,
        },
        "endswith" => match (s(0), s(1)) {
            (Some(x), Some(p)) => b(fold(x).ends_with(&fold(p))),
            _ => None,
        },
        "contains" => match (s(0), s(1)) {
            (Some(x), Some(p)) => b(fold(x).contains(&fold(p))),
            _ => None,
        },
        "lower" => s(0).map(|x| json!(x.to_lowercase())),
        "upper" => s(0).map(|x| json!(x.to_uppercase())),
        "length" => s(0).map(|x| json!(x.chars().count())),
        "trim" => s(0).map(|x| json!(x.trim())),
        "ltrim" => s(0).map(|x| json!(x.trim_start())),
        "rtrim" => s(0).map(|x| json!(x.trim_end())),
        "reverse" => s(0).map(|x| json!(x.chars().rev().collect::<String>())),
        "concat" => {
            let mut out = String::new();
            for v in a {
                match v {
                    Some(Value::String(x)) if out.len() + x.len() <= MAX_TEXT => out.push_str(x),
                    _ => return Ok(None),
                }
            }
            Some(json!(out))
        }
        "substring" => match (s(0), num(&arg(1)), num(&arg(2))) {
            (Some(x), Some(start), Some(len)) => Some(json!(x
                .chars()
                .skip(start.max(0.0) as usize)
                .take(len.max(0.0) as usize)
                .collect::<String>())),
            _ => None,
        },
        "left" => match (s(0), num(&arg(1))) {
            (Some(x), Some(n)) => Some(json!(x
                .chars()
                .take(n.max(0.0) as usize)
                .collect::<String>())),
            _ => None,
        },
        "right" => match (s(0), num(&arg(1))) {
            (Some(x), Some(n)) => {
                let c: Vec<char> = x.chars().collect();
                let k = (n.max(0.0) as usize).min(c.len());
                Some(json!(c[c.len() - k..].iter().collect::<String>()))
            }
            _ => None,
        },
        "index_of" => match (s(0), s(1)) {
            (Some(x), Some(p)) => Some(json!(x
                .find(&p)
                .map_or(-1, |i| x[..i].chars().count() as i64))),
            _ => None,
        },
        "replace" => match (s(0), s(1), s(2)) {
            (Some(x), Some(f), Some(t))
                if x.len()
                    .saturating_add(x.matches(&*f).count().saturating_mul(t.len()))
                    <= MAX_TEXT =>
            {
                Some(json!(x.replace(&f, &t)))
            }
            _ => None,
        },
        "replicate" => match (s(0), num(&arg(1))) {
            (Some(x), Some(n)) if n >= 0.0 && n * x.len() as f64 <= MAX_TEXT as f64 => {
                Some(json!(x.repeat(n as usize)))
            }
            _ => None,
        },
        "tostring" => arg(0).map(|v| match v {
            Value::String(x) => json!(x),
            o => json!(o.to_string()),
        }),
        "stringtonumber" => s(0).and_then(|x| x.trim().parse::<f64>().ok()).map(number),
        "array_contains" => match (arg(0), arg(1)) {
            (Some(Value::Array(items)), Some(v)) => {
                let partial = truthy(&arg(2));
                b(items.iter().any(|i| match (i, &v, partial) {
                    (Value::Object(io), Value::Object(vo), true) => {
                        vo.iter().all(|(k, x)| io.get(k) == Some(x))
                    }
                    _ => compare(i, &v) == Some(Ordering::Equal),
                }))
            }
            _ => None,
        },
        "array_length" => match arg(0) {
            Some(Value::Array(x)) => Some(json!(x.len())),
            _ => None,
        },
        "array_slice" => match (arg(0), num(&arg(1))) {
            (Some(Value::Array(x)), Some(start)) => {
                let n = x.len() as i64;
                let st = if start < 0.0 {
                    (n + start as i64).max(0)
                } else {
                    (start as i64).min(n)
                } as usize;
                let len = num(&arg(2)).map_or(x.len(), |l| l.max(0.0) as usize);
                Some(json!(x
                    .iter()
                    .skip(st)
                    .take(len)
                    .cloned()
                    .collect::<Vec<_>>()))
            }
            _ => None,
        },
        "array_concat" => {
            let mut out = Vec::new();
            for v in a {
                match v {
                    Some(Value::Array(x)) if out.len() + x.len() <= MAX_ITEMS => {
                        out.extend(x.iter().cloned())
                    }
                    _ => return Ok(None),
                }
            }
            Some(Value::Array(out))
        }
        "abs" => num(&arg(0)).map(|n| number(n.abs())),
        "ceiling" => num(&arg(0)).map(|n| number(n.ceil())),
        "floor" => num(&arg(0)).map(|n| number(n.floor())),
        "round" => num(&arg(0)).map(|n| number(n.round())),
        "trunc" => num(&arg(0)).map(|n| number(n.trunc())),
        "sqrt" => num(&arg(0)).map(|n| number(n.sqrt())),
        "power" => match (num(&arg(0)), num(&arg(1))) {
            (Some(x), Some(y)) => Some(number(x.powf(y))),
            _ => None,
        },
        "iif" => {
            if truthy(&arg(0)) {
                arg(1)
            } else {
                arg(2)
            }
        }
        "getcurrentdatetime" | "getcurrenttimestamp" => {
            return Err(format!("{name} is not supported in this emulator"))
        }
        _ => {
            return Err(format!(
                "'{name}' is not a recognized built-in function name."
            ))
        }
    })
}

/// The rows a document yields: the root alias bound to the document (or each element of the
/// `FROM … IN` array), crossed with every `JOIN`.
fn rows(ctx: &Ctx, q: &Query, doc: &Value) -> Result<Vec<Row>, String> {
    let mut base = doc.clone();
    let mut iterate = false;
    for seg in &q.root_path {
        if seg == "[]" {
            iterate = true;
        } else {
            base = base.get(seg).cloned().unwrap_or(Value::Null);
        }
    }
    let roots: Vec<Value> = if iterate {
        base.as_array().cloned().unwrap_or_default()
    } else if base.is_null() && !q.root_path.is_empty() {
        Vec::new()
    } else {
        vec![base]
    };
    let mut out: Vec<Row> = roots
        .into_iter()
        .map(|r| BTreeMap::from([(q.root.clone(), r)]))
        .collect();
    for (alias, e) in &q.joins {
        let mut next = Vec::new();
        for row in &out {
            if let Some(Value::Array(items)) = ctx.eval(e, row, None)? {
                for it in items {
                    let mut r = row.clone();
                    r.insert(alias.clone(), it);
                    next.push(r);
                }
            }
        }
        out = next;
    }
    Ok(out)
}

fn project(
    ctx: &Ctx,
    q: &Query,
    row: &Row,
    group: Option<&[Row]>,
) -> Result<Option<Value>, String> {
    match &q.select {
        Select::Star => {
            if q.joins.is_empty() {
                Ok(row.get(&q.root).cloned())
            } else {
                Ok(Some(Value::Object(
                    row.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                )))
            }
        }
        Select::Value(e) => ctx.eval(e, row, group),
        Select::List(items) => {
            let mut o = Map::new();
            for (i, (e, alias)) in items.iter().enumerate() {
                let name = match (alias, e) {
                    (Some(a), _) => a.clone(),
                    (None, Expr::Member(_, n)) => n.clone(),
                    (None, Expr::Ident(n)) => n.clone(),
                    _ => format!("${}", i + 1),
                };
                if let Some(v) = ctx.eval(e, row, group)? {
                    o.insert(name, v);
                }
            }
            Ok(Some(Value::Object(o)))
        }
    }
}

fn int_param(ctx: &Ctx, e: &Option<Expr>) -> Result<Option<usize>, String> {
    match e {
        None => Ok(None),
        Some(e) => match ctx.eval(e, &Row::new(), None)? {
            Some(Value::Number(n)) if n.as_u64().is_some() => Ok(n.as_u64().map(|n| n as usize)),
            _ => Err("TOP, OFFSET and LIMIT take a non-negative integer.".into()),
        },
    }
}

/// Runs `q` over `docs` and returns the result values in order.
pub fn run(q: &Query, docs: &[Value], params: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let ctx = Ctx { params };
    let mut all = Vec::new();
    for d in docs {
        for row in rows(&ctx, q, d)? {
            let keep = match &q.filter {
                Some(f) => truthy(&ctx.eval(f, &row, None)?),
                None => true,
            };
            if keep {
                all.push(row);
            }
        }
    }
    if !q.order_by.is_empty() {
        let mut keyed = Vec::with_capacity(all.len());
        for r in all {
            let mut k = Vec::new();
            for (e, _) in &q.order_by {
                k.push(ctx.eval(e, &r, None)?);
            }
            keyed.push((k, r));
        }
        keyed.sort_by(|(a, _), (b, _)| {
            for (i, (_, desc)) in q.order_by.iter().enumerate() {
                let o = order(&a[i], &b[i]);
                if o != Ordering::Equal {
                    return if *desc { o.reverse() } else { o };
                }
            }
            Ordering::Equal
        });
        all = keyed.into_iter().map(|(_, r)| r).collect();
    }
    let aggregated = match &q.select {
        Select::Value(e) => has_aggregate(e),
        Select::List(items) => items.iter().any(|(e, _)| has_aggregate(e)),
        Select::Star => false,
    };
    let mut out = Vec::new();
    if !q.group_by.is_empty() {
        let mut groups: Vec<(Vec<Option<Value>>, Vec<Row>)> = Vec::new();
        for r in all {
            let mut k = Vec::new();
            for e in &q.group_by {
                k.push(ctx.eval(e, &r, None)?);
            }
            match groups.iter_mut().find(|(gk, _)| *gk == k) {
                Some((_, rows)) => rows.push(r),
                None => groups.push((k, vec![r])),
            }
        }
        for (_, rows) in &groups {
            if let Some(v) = project(&ctx, q, &rows[0], Some(rows))? {
                out.push(v);
            }
        }
    } else if aggregated {
        let first = all.first().cloned().unwrap_or_default();
        if let Some(v) = project(&ctx, q, &first, Some(&all))? {
            match &v {
                Value::Object(o) if o.is_empty() => {}
                _ => out.push(v),
            }
        }
    } else {
        for r in &all {
            if let Some(v) = project(&ctx, q, r, None)? {
                out.push(v);
            }
        }
    }
    if q.distinct {
        let mut seen: Vec<Value> = Vec::new();
        out.retain(|v| {
            if seen.contains(v) {
                false
            } else {
                seen.push(v.clone());
                true
            }
        });
    }
    let offset = int_param(&ctx, &q.offset)?.unwrap_or(0);
    let limit = int_param(&ctx, &q.limit)?;
    let top = int_param(&ctx, &q.top)?;
    let mut out: Vec<Value> = out.into_iter().skip(offset).collect();
    if let Some(l) = limit {
        out.truncate(l);
    }
    if let Some(t) = top {
        out.truncate(t);
    }
    Ok(out)
}

/// Whether `doc` satisfies the `WHERE` of `q`.
pub fn matches(q: &Query, doc: &Value, params: &Map<String, Value>) -> Result<bool, String> {
    Ok(!run(q, std::slice::from_ref(doc), params)?.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(sql: &str, docs: &[Value]) -> Vec<Value> {
        let p = json!({"@min": 2}).as_object().cloned().unwrap();
        let p: Map<String, Value> = p
            .into_iter()
            .map(|(k, v)| (k[1..].to_string(), v))
            .collect();
        run(&parse(sql).unwrap(), docs, &p).unwrap()
    }

    #[test]
    fn queries() {
        let docs = vec![
            json!({"id": "a", "n": 1, "tags": ["x", "y"], "city": "Oslo"}),
            json!({"id": "b", "n": 3, "tags": ["y"], "city": "Rome"}),
            json!({"id": "c", "n": 2, "city": "Oslo"}),
        ];
        assert_eq!(
            q(
                "SELECT VALUE c.id FROM c WHERE c.n >= @min ORDER BY c.n DESC",
                &docs
            ),
            vec![json!("b"), json!("c")]
        );
        assert_eq!(q("SELECT VALUE COUNT(1) FROM c", &docs), vec![json!(3)]);
        assert_eq!(
            q(
                "SELECT c.id, c.n * 2 AS twice FROM c WHERE c.id = 'a'",
                &docs
            ),
            vec![json!({"id": "a", "twice": 2})]
        );
        assert_eq!(
            q(
                "SELECT VALUE t FROM c JOIN t IN c.tags WHERE t = 'y'",
                &docs
            )
            .len(),
            2
        );
        assert_eq!(
            q("SELECT c.city, COUNT(1) AS n FROM c GROUP BY c.city", &docs),
            vec![
                json!({"city": "Oslo", "n": 2}),
                json!({"city": "Rome", "n": 1})
            ]
        );
        assert_eq!(q("SELECT DISTINCT VALUE c.city FROM c", &docs).len(), 2);
        assert_eq!(
            q(
                "SELECT * FROM c WHERE IS_DEFINED(c.tags) AND ARRAY_CONTAINS(c.tags, 'x')",
                &docs
            )
            .len(),
            1
        );
        assert_eq!(
            q(
                "SELECT VALUE c.id FROM c ORDER BY c.id OFFSET 1 LIMIT 1",
                &docs
            ),
            vec![json!("b")]
        );
        assert_eq!(
            q(
                "SELECT TOP 1 VALUE c.id FROM c WHERE c.city IN ('Rome', 'Paris')",
                &docs
            ),
            vec![json!("b")]
        );
        assert_eq!(q("SELECT VALUE c.id FROM c WHERE c.n BETWEEN 2 AND 3 AND STARTSWITH(c.city, 'o', true)", &docs), vec![json!("c")]);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    use super::{parse, run};
    use serde_json::{json, Map};

    #[test]
    fn deep_and_long_queries_are_refused() {
        let select = "SELECT * FROM c WHERE ";
        for open in ["(", "NOT ", "-", "+", "[", "c[", "f(", "true ? ", "{a:"] {
            assert!(
                parse(&format!("{select}{}1", open.repeat(100_000))).is_err(),
                "{open}"
            );
        }
        for tail in [" + 1", " || 'a'", " ?? 1", " * 2", ".a", "[0]"] {
            assert!(
                parse(&format!("{select}c.a{}", tail.repeat(100_000))).is_err(),
                "{tail}"
            );
        }
    }

    #[test]
    fn the_largest_accepted_queries_run() {
        let docs = [json!({"a": 1, "s": "a".repeat(100_000)})];
        for filter in [
            format!("{}c.a{} = 1", "(".repeat(90), ")".repeat(90)),
            format!("c.a{} > 0", " + c.a".repeat(95)),
            vec!["c.a = 1"; 20_000].join(" OR "),
            format!("c.s LIKE '{}%'", "a".repeat(50_000)),
        ] {
            let q = parse(&format!("SELECT * FROM c WHERE {filter}")).unwrap();
            assert_eq!(run(&q, &docs, &Map::new()).unwrap().len(), 1);
        }
        let q = parse("SELECT VALUE REPLICATE(c.s, 1000000) FROM c").unwrap();
        assert!(run(&q, &docs, &Map::new()).unwrap().is_empty());
    }
}
