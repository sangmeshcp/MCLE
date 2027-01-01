//! The accepted subset of the Resource Graph query language: lexing, parsing, type checking
//! and evaluation. Anything else is an error, so that no query is answered approximately.

use serde_json::{Map, Value};
use std::cmp::Ordering;

/// The static type of a column or expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    String,
    Long,
    Real,
    Bool,
    Dynamic,
}

impl Type {
    pub fn column_type(self) -> &'static str {
        match self {
            Type::String => "string",
            Type::Long => "integer",
            Type::Real => "number",
            Type::Bool => "boolean",
            Type::Dynamic => "object",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    pub ty: Type,
}

pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    /// The query limited the rows itself, which rules out a continuation token.
    pub limited: bool,
}

type Result<T> = std::result::Result<T, String>;

const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Num(String),
    Sym(&'static str),
}

const SYMBOLS: [&str; 16] = [
    "==", "!=", "=~", "!~", "<=", ">=", "|", ",", "(", ")", "[", "]", ".", "<", ">", "=",
];

fn lex(src: &str) -> Result<Vec<Tok>> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let word = |c: &[char], mut i: usize| {
        let start = i;
        while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
            i += 1;
        }
        (c[start..i].iter().collect::<String>(), i)
    };
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '\'' || ch == '"' || (ch == '@' && matches!(c.get(i + 1), Some('\'' | '"')))
        {
            let verbatim = ch == '@';
            i += usize::from(verbatim);
            let quote = c[i];
            i += 1;
            let mut s = String::new();
            loop {
                let Some(&x) = c.get(i) else {
                    return Err("a string literal is not closed".into());
                };
                i += 1;
                if x == quote {
                    // A doubled quote stands for itself in a verbatim string.
                    if verbatim && c.get(i) == Some(&quote) {
                        s.push(quote);
                        i += 1;
                        continue;
                    }
                    break;
                }
                if x == '\\' && !verbatim {
                    let e = c.get(i).copied();
                    i += 1;
                    s.push(match e {
                        Some('n') => '\n',
                        Some('r') => '\r',
                        Some('t') => '\t',
                        Some(q @ ('\\' | '\'' | '"')) => q,
                        _ => return Err("unsupported escape sequence in a string".into()),
                    });
                } else {
                    s.push(x);
                }
            }
            out.push(Tok::Str(s));
        } else if ch.is_ascii_digit()
            || (ch == '-' && c.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            i += 1;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            if c.get(i) == Some(&'.') && c.get(i + 1).is_some_and(char::is_ascii_digit) {
                i += 1;
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if c.get(i)
                .is_some_and(|x| x.is_ascii_alphanumeric() || *x == '_')
            {
                return Err("unsupported literal: only integer and decimal numbers".into());
            }
            out.push(Tok::Num(c[start..i].iter().collect()));
        } else if ch.is_ascii_alphabetic() || ch == '_' {
            let (mut w, mut j) = word(&c, i);
            if w == "in" && c.get(j) == Some(&'~') {
                w.push('~');
                j += 1;
            }
            out.push(Tok::Ident(w));
            i = j;
        } else if ch == '!' && c.get(i + 1).is_some_and(char::is_ascii_alphabetic) {
            let (mut w, mut j) = word(&c, i + 1);
            if w == "in" && c.get(j) == Some(&'~') {
                w.push('~');
                j += 1;
            }
            out.push(Tok::Ident(format!("!{w}")));
            i = j;
        } else {
            let rest: String = c[i..c.len().min(i + 2)].iter().collect();
            let Some(sym) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) else {
                return Err(format!("unsupported character '{ch}'"));
            };
            out.push(Tok::Sym(sym));
            i += sym.len();
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
enum Seg {
    Key(String),
    Index(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CmpOp {
    Eq,
    Ne,
    EqCi,
    NeCi,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug)]
enum StrOp {
    Contains,
    Has,
    StartsWith,
    EndsWith,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Func {
    ToLower,
    ToUpper,
    ToString,
    ToInt,
    IsNull,
    IsNotNull,
    IsEmpty,
    IsNotEmpty,
    StrCat,
    ArrayLength,
    Not,
}

#[derive(Clone, Debug)]
enum Expr {
    Lit(Value, Type),
    Column(String, Vec<Seg>),
    Call(Func, Vec<Expr>),
    Cmp(CmpOp, Box<Expr>, Box<Expr>),
    Text {
        op: StrOp,
        negate: bool,
        cs: bool,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    In {
        negate: bool,
        ci: bool,
        lhs: Box<Expr>,
        list: Vec<Expr>,
    },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

#[derive(Debug)]
struct Named {
    name: String,
    expr: Expr,
}

#[derive(Debug)]
struct SortKey {
    expr: Expr,
    desc: bool,
    nulls_first: bool,
}

#[derive(Debug)]
enum Stage {
    Where(Expr),
    Project(Vec<Named>),
    Extend(Vec<Named>),
    Summarize { count: String, by: Vec<Named> },
    Order(Vec<SortKey>),
    Take(usize),
    Distinct(Vec<String>),
    Count,
}

#[derive(Debug)]
pub struct Query {
    pub table: &'static str,
    stages: Vec<Stage>,
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.at).cloned();
        self.at += 1;
        t
    }

    fn sym(&mut self, s: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Sym(x)) if *x == s);
        self.at += usize::from(hit);
        hit
    }

    fn word(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Ident(x)) if x == w);
        self.at += usize::from(hit);
        hit
    }

    fn expect(&mut self, s: &str) -> Result<()> {
        if self.sym(s) {
            Ok(())
        } else {
            Err(format!("expected '{s}' {}", self.here()))
        }
    }

    fn here(&self) -> String {
        match self.peek() {
            None => "at the end of the query".into(),
            Some(Tok::Ident(w)) => format!("before '{w}'"),
            Some(Tok::Str(s)) => format!("before '{s}'"),
            Some(Tok::Num(n)) => format!("before {n}"),
            Some(Tok::Sym(s)) => format!("before '{s}'"),
        }
    }

    fn name(&mut self) -> Result<String> {
        match self.next() {
            Some(Tok::Ident(w)) if !w.starts_with('!') && !w.ends_with('~') => Ok(w),
            _ => {
                self.at -= 1;
                Err(format!("expected a name {}", self.here()))
            }
        }
    }

    fn expr(&mut self) -> Result<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("the expression is nested too deeply".into());
        }
        let mut left = self.and()?;
        let mut terms = 0;
        while self.word("or") {
            terms += 1;
            if terms > 4 * MAX_DEPTH {
                return Err("the expression has too many terms".into());
            }
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        self.depth -= 1;
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr> {
        let mut left = self.comparison()?;
        let mut terms = 0;
        while self.word("and") {
            terms += 1;
            if terms > 4 * MAX_DEPTH {
                return Err("the expression has too many terms".into());
            }
            left = Expr::And(Box::new(left), Box::new(self.comparison()?));
        }
        Ok(left)
    }

    fn comparison(&mut self) -> Result<Expr> {
        let left = self.primary()?;
        let cmp = match self.peek() {
            Some(Tok::Sym("==")) => Some(CmpOp::Eq),
            Some(Tok::Sym("!=")) => Some(CmpOp::Ne),
            Some(Tok::Sym("=~")) => Some(CmpOp::EqCi),
            Some(Tok::Sym("!~")) => Some(CmpOp::NeCi),
            Some(Tok::Sym("<")) => Some(CmpOp::Lt),
            Some(Tok::Sym("<=")) => Some(CmpOp::Le),
            Some(Tok::Sym(">")) => Some(CmpOp::Gt),
            Some(Tok::Sym(">=")) => Some(CmpOp::Ge),
            _ => None,
        };
        if let Some(op) = cmp {
            self.at += 1;
            return Ok(Expr::Cmp(op, Box::new(left), Box::new(self.primary()?)));
        }
        let Some(Tok::Ident(w)) = self.peek() else {
            return Ok(left);
        };
        let (negate, word) = match w.strip_prefix('!') {
            Some(w) => (true, w.to_string()),
            None => (false, w.clone()),
        };
        if word == "in" || word == "in~" {
            self.at += 1;
            self.expect("(")?;
            let mut list = vec![self.primary()?];
            while self.sym(",") {
                list.push(self.primary()?);
            }
            self.expect(")")?;
            return Ok(Expr::In {
                negate,
                ci: word == "in~",
                lhs: Box::new(left),
                list,
            });
        }
        let (base, cs) = match word.strip_suffix("_cs") {
            Some(b) => (b, true),
            None => (word.as_str(), false),
        };
        let op = match base {
            "contains" => StrOp::Contains,
            "has" => StrOp::Has,
            "startswith" => StrOp::StartsWith,
            "endswith" => StrOp::EndsWith,
            _ if negate || matches!(word.as_str(), "between" | "matches" | "like" | "has_any") => {
                return Err(format!("the operator '{w}' is not supported"))
            }
            _ => return Ok(left),
        };
        self.at += 1;
        Ok(Expr::Text {
            op,
            negate,
            cs,
            lhs: Box::new(left),
            rhs: Box::new(self.primary()?),
        })
    }

    fn primary(&mut self) -> Result<Expr> {
        match self.next() {
            Some(Tok::Str(s)) => Ok(Expr::Lit(Value::String(s), Type::String)),
            Some(Tok::Num(n)) => {
                if n.contains('.') {
                    let f: f64 = n.parse().map_err(|_| format!("bad number {n}"))?;
                    Ok(Expr::Lit(Value::from(f), Type::Real))
                } else {
                    let i: i64 = n.parse().map_err(|_| format!("bad number {n}"))?;
                    Ok(Expr::Lit(Value::from(i), Type::Long))
                }
            }
            Some(Tok::Sym("(")) => {
                let e = self.expr()?;
                self.expect(")")?;
                Ok(e)
            }
            Some(Tok::Ident(w)) if w == "true" || w == "false" => {
                Ok(Expr::Lit(Value::Bool(w == "true"), Type::Bool))
            }
            Some(Tok::Ident(w)) if !w.starts_with('!') && !w.ends_with('~') => {
                if self.sym("(") {
                    let func = match w.as_str() {
                        "tolower" => Func::ToLower,
                        "toupper" => Func::ToUpper,
                        "tostring" => Func::ToString,
                        "toint" | "tolong" => Func::ToInt,
                        "isnull" => Func::IsNull,
                        "isnotnull" => Func::IsNotNull,
                        "isempty" => Func::IsEmpty,
                        "isnotempty" => Func::IsNotEmpty,
                        "strcat" => Func::StrCat,
                        "array_length" => Func::ArrayLength,
                        "not" => Func::Not,
                        _ => return Err(format!("the function '{w}' is not supported")),
                    };
                    let mut args = vec![self.expr()?];
                    while self.sym(",") {
                        args.push(self.expr()?);
                    }
                    self.expect(")")?;
                    if func != Func::StrCat && args.len() != 1 {
                        return Err(format!("{w}() takes one argument"));
                    }
                    if args.len() > 64 {
                        return Err("strcat() takes at most 64 arguments".into());
                    }
                    return Ok(Expr::Call(func, args));
                }
                let mut path = Vec::new();
                loop {
                    if self.sym(".") {
                        path.push(Seg::Key(self.name()?));
                    } else if self.sym("[") {
                        match self.next() {
                            Some(Tok::Str(s)) => path.push(Seg::Key(s)),
                            Some(Tok::Num(n)) => path.push(Seg::Index(
                                n.parse()
                                    .map_err(|_| "an index is a non-negative integer")?,
                            )),
                            _ => return Err("expected a string or an index inside [ ]".into()),
                        }
                        self.expect("]")?;
                    } else {
                        break;
                    }
                }
                Ok(Expr::Column(w, path))
            }
            _ => {
                self.at -= 1;
                Err(format!("expected a value {}", self.here()))
            }
        }
    }

    /// `name = expr`, or an expression whose column name the language defines.
    fn named(&mut self, unnamed: bool) -> Result<Named> {
        let alias = matches!(
            (self.toks.get(self.at), self.toks.get(self.at + 1)),
            (Some(Tok::Ident(_)), Some(Tok::Sym("=")))
        );
        if alias {
            let name = self.name()?;
            self.at += 1;
            return Ok(Named {
                name,
                expr: self.expr()?,
            });
        }
        let expr = self.expr()?;
        let name = match &expr {
            Expr::Column(c, path) if unnamed => {
                path.iter().try_fold(c.clone(), |n, s| match s {
                    Seg::Key(k) if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                        Ok(format!("{n}_{k}"))
                    }
                    _ => Err("give the expression a name: name = expression".to_string()),
                })?
            }
            _ => return Err("give the expression a name: name = expression".into()),
        };
        Ok(Named { name, expr })
    }

    fn named_list(&mut self, unnamed: bool) -> Result<Vec<Named>> {
        let mut out = vec![self.named(unnamed)?];
        while self.sym(",") {
            out.push(self.named(unnamed)?);
        }
        Ok(out)
    }

    fn sort_key(&mut self) -> Result<SortKey> {
        let expr = self.expr()?;
        let desc = if self.word("asc") {
            false
        } else {
            self.word("desc");
            true
        };
        let nulls_first = if self.word("nulls") {
            if self.word("first") {
                true
            } else if self.word("last") {
                false
            } else {
                return Err("expected 'first' or 'last' after 'nulls'".into());
            }
        } else {
            !desc
        };
        Ok(SortKey {
            expr,
            desc,
            nulls_first,
        })
    }

    fn sort_keys(&mut self) -> Result<Vec<SortKey>> {
        let mut out = vec![self.sort_key()?];
        while self.sym(",") {
            out.push(self.sort_key()?);
        }
        Ok(out)
    }

    fn rows(&mut self) -> Result<usize> {
        match self.next() {
            Some(Tok::Num(n)) => n
                .parse()
                .map_err(|_| "expected a non-negative row count".into()),
            _ => Err("expected a row count".into()),
        }
    }

    fn stage(&mut self, out: &mut Vec<Stage>) -> Result<()> {
        let op = match self.next() {
            Some(Tok::Ident(w)) => w,
            _ => return Err("expected an operator after '|'".into()),
        };
        match op.as_str() {
            "where" => out.push(Stage::Where(self.expr()?)),
            "project" => out.push(Stage::Project(self.named_list(true)?)),
            "extend" => out.push(Stage::Extend(self.named_list(false)?)),
            "summarize" => {
                let mut count = "count_".to_string();
                if !matches!(self.peek(), Some(Tok::Ident(w)) if w == "count") {
                    count = self.name()?;
                    self.expect("=")?;
                }
                if !self.word("count") {
                    return Err("summarize supports only count()".into());
                }
                self.expect("(")?;
                self.expect(")")?;
                let by = if self.word("by") {
                    self.named_list(true)?
                } else {
                    Vec::new()
                };
                out.push(Stage::Summarize { count, by });
            }
            "order" | "sort" => {
                if !self.word("by") {
                    return Err(format!("expected 'by' after '{op}'"));
                }
                out.push(Stage::Order(self.sort_keys()?));
            }
            "take" | "limit" => out.push(Stage::Take(self.rows()?)),
            "top" => {
                let n = self.rows()?;
                if !self.word("by") {
                    return Err("expected 'by' after the row count of 'top'".into());
                }
                out.push(Stage::Order(vec![self.sort_key()?]));
                out.push(Stage::Take(n));
            }
            "distinct" => {
                let mut cols = vec![self.name()?];
                while self.sym(",") {
                    cols.push(self.name()?);
                }
                out.push(Stage::Distinct(cols));
            }
            "count" => out.push(Stage::Count),
            _ => return Err(format!("the operator '{op}' is not supported")),
        }
        Ok(())
    }
}

impl Query {
    pub fn parse(src: &str) -> Result<Query> {
        let mut p = Parser {
            toks: lex(src)?,
            at: 0,
            depth: 0,
        };
        let table = match p.next() {
            Some(Tok::Ident(t)) if t.eq_ignore_ascii_case("resources") => "Resources",
            Some(Tok::Ident(t)) if t.eq_ignore_ascii_case("resourcecontainers") => {
                "ResourceContainers"
            }
            Some(Tok::Ident(t)) => {
                return Err(format!(
                    "the query must start with the Resources or ResourceContainers table, not '{t}'"
                ))
            }
            _ => return Err("the query must start with a table name".into()),
        };
        let mut stages = Vec::new();
        while p.peek().is_some() {
            if !p.sym("|") {
                return Err(format!("expected '|' {}", p.here()));
            }
            p.stage(&mut stages)?;
            if stages.len() > MAX_DEPTH {
                return Err("the query has too many operators".into());
            }
        }
        Ok(Query { table, stages })
    }

    pub fn run(&self, mut t: Table) -> Result<Table> {
        for stage in &self.stages {
            apply(stage, &mut t)?;
        }
        Ok(t)
    }
}

fn index(cols: &[Column], name: &str) -> Result<usize> {
    cols.iter()
        .position(|c| c.name == name)
        .ok_or_else(|| format!("there is no column named '{name}'"))
}

/// The static type of `e`, rejecting what could not be evaluated faithfully.
fn check(e: &Expr, cols: &[Column]) -> Result<Type> {
    let scalar = |t: Type, what: &str| match t {
        Type::String | Type::Dynamic => Ok(()),
        _ => Err(format!("{what} needs a string")),
    };
    Ok(match e {
        Expr::Lit(_, t) => *t,
        Expr::Column(name, path) => {
            let c = &cols[index(cols, name)?];
            if path.is_empty() {
                c.ty
            } else if c.ty == Type::Dynamic {
                Type::Dynamic
            } else {
                return Err(format!("'{name}' has no members"));
            }
        }
        Expr::Call(f, args) => {
            let types = args
                .iter()
                .map(|a| check(a, cols))
                .collect::<Result<Vec<_>>>()?;
            match f {
                Func::ToLower | Func::ToUpper => {
                    scalar(types[0], "tolower() and toupper()")?;
                    Type::String
                }
                Func::ToString | Func::StrCat => {
                    if types.iter().any(|t| matches!(t, Type::Bool | Type::Real)) {
                        return Err(
                            "converting a boolean or decimal expression to a string is not supported"
                                .into(),
                        );
                    }
                    Type::String
                }
                Func::ToInt => {
                    if !matches!(types[0], Type::String | Type::Dynamic | Type::Long) {
                        return Err("toint() needs a string or a number".into());
                    }
                    Type::Long
                }
                Func::IsNull | Func::IsNotNull | Func::IsEmpty | Func::IsNotEmpty => Type::Bool,
                Func::ArrayLength => {
                    if types[0] != Type::Dynamic {
                        return Err("array_length() needs a dynamic value".into());
                    }
                    Type::Long
                }
                Func::Not => {
                    if types[0] != Type::Bool {
                        return Err("not() needs a boolean expression".into());
                    }
                    Type::Bool
                }
            }
        }
        Expr::Cmp(op, a, b) => {
            let (x, y) = (check(a, cols)?, check(b, cols)?);
            let numeric = |t| matches!(t, Type::Long | Type::Real | Type::Dynamic);
            let ok = match op {
                CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge => numeric(x) && numeric(y),
                CmpOp::EqCi | CmpOp::NeCi => {
                    matches!(x, Type::String | Type::Dynamic)
                        && matches!(y, Type::String | Type::Dynamic)
                }
                CmpOp::Eq | CmpOp::Ne => {
                    x == y || x == Type::Dynamic || y == Type::Dynamic || (numeric(x) && numeric(y))
                }
            };
            if !ok {
                return Err(format!(
                    "cannot compare {} with {} with this operator",
                    x.column_type(),
                    y.column_type()
                ));
            }
            if x == Type::Dynamic && y == Type::Dynamic {
                return Err(
                    "cannot compare two dynamic values; cast one with tostring() or toint()".into(),
                );
            }
            Type::Bool
        }
        Expr::Text { lhs, rhs, .. } => {
            scalar(check(lhs, cols)?, "a string operator")?;
            if check(rhs, cols)? != Type::String {
                return Err("the right side of a string operator must be a string".into());
            }
            Type::Bool
        }
        Expr::In { ci, lhs, list, .. } => {
            let t = check(lhs, cols)?;
            let mut first = None;
            for item in list {
                let Expr::Lit(_, it) = item else {
                    return Err("'in' takes a list of literals".into());
                };
                if *first.get_or_insert(*it) != *it {
                    return Err("the values of an 'in' list must have one type".into());
                }
                let fits = *it == t
                    || t == Type::Dynamic
                    || matches!((t, *it), (Type::Long | Type::Real, Type::Long | Type::Real));
                if !fits || (*ci && *it != Type::String) {
                    return Err("the values of the 'in' list do not match the left side".into());
                }
            }
            Type::Bool
        }
        Expr::And(a, b) | Expr::Or(a, b) => {
            if check(a, cols)? != Type::Bool || check(b, cols)? != Type::Bool {
                return Err("'and' and 'or' need boolean expressions".into());
            }
            Type::Bool
        }
    })
}

/// A scalar as Kusto renders it in a string; a missing value is the empty string.
fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn string_of(v: &Value) -> Result<String> {
    match v {
        Value::Array(_) | Value::Object(_) => {
            Err("apply tostring() to search inside an object or an array".into())
        }
        other => Ok(text(other)),
    }
}

/// `==` between two values, at least one of them statically typed.
fn equal(a: &Value, at: Type, b: &Value, bt: Type, ci: bool) -> Result<bool> {
    let want = if at == Type::Dynamic { bt } else { at };
    match want {
        Type::String => {
            let s = |v: &Value| match v {
                Value::Null => Ok(String::new()),
                Value::String(s) => Ok(s.clone()),
                _ => Err("cast the value with tostring() to compare it with a string".to_string()),
            };
            let (x, y) = (s(a)?, s(b)?);
            Ok(if ci {
                x.to_lowercase() == y.to_lowercase()
            } else {
                x == y
            })
        }
        Type::Long | Type::Real => match (number(a)?, number(b)?) {
            (Some(x), Some(y)) => Ok(x.total_cmp(&y) == Ordering::Equal),
            _ => Ok(false),
        },
        Type::Bool => match (a, b) {
            (Value::Bool(x), Value::Bool(y)) => Ok(x == y),
            (Value::Null, _) | (_, Value::Null) => Ok(false),
            _ => Err("the value is not a boolean".into()),
        },
        Type::Dynamic => Err("cannot compare two dynamic values".into()),
    }
}

fn number(v: &Value) -> Result<Option<f64>> {
    match v {
        Value::Null => Ok(None),
        Value::Number(n) => Ok(n.as_f64()),
        _ => Err("cast the value with toint() to compare it with a number".into()),
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric()
}

/// `has`: `needle` occurs where it is not part of a longer term.
fn has_term(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let first = needle.chars().next().is_some_and(is_word);
    let last = needle.chars().next_back().is_some_and(is_word);
    hay.char_indices().any(|(i, _)| {
        hay[i..].starts_with(needle)
            && !(first && hay[..i].chars().next_back().is_some_and(is_word))
            && !(last && hay[i + needle.len()..].chars().next().is_some_and(is_word))
    })
}

fn eval(e: &Expr, cols: &[Column], row: &[Value]) -> Result<Value> {
    Ok(match e {
        Expr::Lit(v, _) => v.clone(),
        Expr::Column(name, path) => {
            let mut v = &row[index(cols, name)?];
            for seg in path {
                v = match seg {
                    Seg::Key(k) => &v[k.as_str()],
                    Seg::Index(i) => &v[*i],
                };
            }
            v.clone()
        }
        Expr::Call(f, args) => {
            let v = eval(&args[0], cols, row)?;
            let t = check(&args[0], cols)?;
            let empty = v.is_null() || v.as_str() == Some("");
            // A string column is never null, only empty.
            let null = v.is_null() && t != Type::String;
            match f {
                Func::ToLower => Value::String(string_of(&v)?.to_lowercase()),
                Func::ToUpper => Value::String(string_of(&v)?.to_uppercase()),
                Func::ToString => Value::String(text(&v)),
                Func::StrCat => {
                    let mut out = String::new();
                    for a in args {
                        out.push_str(&text(&eval(a, cols, row)?));
                    }
                    Value::String(out)
                }
                Func::ToInt => match &v {
                    Value::Number(n) => n
                        .as_i64()
                        .or_else(|| n.as_f64().map(|f| f as i64))
                        .map_or(Value::Null, Value::from),
                    Value::String(s) => s.parse::<i64>().map_or(Value::Null, Value::from),
                    Value::Null => Value::Null,
                    _ => {
                        return Err("toint() of a boolean, object or array is not supported".into())
                    }
                },
                Func::IsNull => Value::Bool(null),
                Func::IsNotNull => Value::Bool(!null),
                Func::IsEmpty => Value::Bool(empty),
                Func::IsNotEmpty => Value::Bool(!empty),
                Func::ArrayLength => v.as_array().map_or(Value::Null, |a| Value::from(a.len())),
                Func::Not => v.as_bool().map_or(Value::Null, |b| Value::Bool(!b)),
            }
        }
        Expr::Cmp(op, a, b) => {
            let (x, y) = (eval(a, cols, row)?, eval(b, cols, row)?);
            let (xt, yt) = (check(a, cols)?, check(b, cols)?);
            Value::Bool(match op {
                CmpOp::Eq => equal(&x, xt, &y, yt, false)?,
                CmpOp::Ne => !equal(&x, xt, &y, yt, false)?,
                CmpOp::EqCi => equal(&x, xt, &y, yt, true)?,
                CmpOp::NeCi => !equal(&x, xt, &y, yt, true)?,
                CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge => match (number(&x)?, number(&y)?) {
                    (Some(x), Some(y)) => match op {
                        CmpOp::Lt => x < y,
                        CmpOp::Le => x <= y,
                        CmpOp::Gt => x > y,
                        _ => x >= y,
                    },
                    _ => false,
                },
            })
        }
        Expr::Text {
            op,
            negate,
            cs,
            lhs,
            rhs,
        } => {
            let mut x = string_of(&eval(lhs, cols, row)?)?;
            let mut y = text(&eval(rhs, cols, row)?);
            if !cs {
                x = x.to_lowercase();
                y = y.to_lowercase();
            }
            let hit = match op {
                StrOp::Contains => x.contains(&y),
                StrOp::Has => has_term(&x, &y),
                StrOp::StartsWith => x.starts_with(&y),
                StrOp::EndsWith => x.ends_with(&y),
            };
            Value::Bool(hit != *negate)
        }
        Expr::In {
            negate,
            ci,
            lhs,
            list,
        } => {
            let x = eval(lhs, cols, row)?;
            let xt = check(lhs, cols)?;
            let mut hit = false;
            for item in list {
                let y = eval(item, cols, row)?;
                hit = hit || equal(&x, xt, &y, check(item, cols)?, *ci)?;
            }
            Value::Bool(hit != *negate)
        }
        Expr::And(a, b) => Value::Bool(
            eval(a, cols, row)? == Value::Bool(true) && eval(b, cols, row)? == Value::Bool(true),
        ),
        Expr::Or(a, b) => Value::Bool(
            eval(a, cols, row)? == Value::Bool(true) || eval(b, cols, row)? == Value::Bool(true),
        ),
    })
}

fn order_values(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .unwrap_or_default()
            .total_cmp(&y.as_f64().unwrap_or_default()),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => text(a).cmp(&text(b)),
    }
}

fn unique(cols: &[Column]) -> Result<()> {
    for (i, c) in cols.iter().enumerate() {
        if cols[..i].iter().any(|o| o.name == c.name) {
            return Err(format!("the column '{}' appears twice", c.name));
        }
    }
    Ok(())
}

fn columns(list: &[Named], cols: &[Column]) -> Result<Vec<Column>> {
    list.iter()
        .map(|n| {
            Ok(Column {
                name: n.name.clone(),
                ty: check(&n.expr, cols)?,
            })
        })
        .collect()
}

fn values(list: &[Named], cols: &[Column], row: &[Value]) -> Result<Vec<Value>> {
    list.iter().map(|n| eval(&n.expr, cols, row)).collect()
}

/// A key that tells rows apart; object members have one order in a parsed value.
fn key(values: &[Value]) -> String {
    Value::Array(values.to_vec()).to_string()
}

fn apply(stage: &Stage, t: &mut Table) -> Result<()> {
    match stage {
        Stage::Where(e) => {
            if check(e, &t.columns)? != Type::Bool {
                return Err("'where' needs a boolean expression".into());
            }
            let mut kept = Vec::new();
            for row in t.rows.drain(..) {
                if eval(e, &t.columns, &row)? == Value::Bool(true) {
                    kept.push(row);
                }
            }
            t.rows = kept;
        }
        Stage::Project(list) => {
            let cols = columns(list, &t.columns)?;
            unique(&cols)?;
            for row in &mut t.rows {
                *row = values(list, &t.columns, row)?;
            }
            t.columns = cols;
        }
        Stage::Extend(list) => {
            // Each expression sees the columns as they were before this operator.
            let cols = columns(list, &t.columns)?;
            unique(&cols)?;
            let before = t.columns.clone();
            let slots: Vec<usize> = cols
                .into_iter()
                .map(|c| match t.columns.iter().position(|o| o.name == c.name) {
                    Some(i) => {
                        t.columns[i] = c;
                        i
                    }
                    None => {
                        t.columns.push(c);
                        t.columns.len() - 1
                    }
                })
                .collect();
            for row in &mut t.rows {
                let new = values(list, &before, row)?;
                row.resize(t.columns.len(), Value::Null);
                for (slot, v) in slots.iter().zip(new) {
                    row[*slot] = v;
                }
            }
        }
        Stage::Summarize { count, by } => {
            let mut cols = columns(by, &t.columns)?;
            if cols.iter().any(|c| c.ty == Type::Dynamic) {
                return Err(
                    "a group key is dynamic; cast it, for example with tostring() or toint()"
                        .into(),
                );
            }
            cols.push(Column {
                name: count.clone(),
                ty: Type::Long,
            });
            unique(&cols)?;
            let mut groups: Vec<(Vec<Value>, u64)> = Vec::new();
            let mut seen = std::collections::HashMap::new();
            for row in &t.rows {
                let k = values(by, &t.columns, row)?;
                let at = *seen.entry(key(&k)).or_insert_with(|| {
                    groups.push((k, 0));
                    groups.len() - 1
                });
                groups[at].1 += 1;
            }
            if by.is_empty() && groups.is_empty() {
                groups.push((Vec::new(), 0));
            }
            t.rows = groups
                .into_iter()
                .map(|(mut k, n)| {
                    k.push(Value::from(n));
                    k
                })
                .collect();
            t.columns = cols;
        }
        Stage::Order(keys) => {
            for k in keys {
                if check(&k.expr, &t.columns)? == Type::Dynamic {
                    return Err(
                        "a sort key is dynamic; cast it, for example with tostring() or toint()"
                            .into(),
                    );
                }
            }
            let mut keyed = Vec::with_capacity(t.rows.len());
            for row in t.rows.drain(..) {
                let k = keys
                    .iter()
                    .map(|k| eval(&k.expr, &t.columns, &row))
                    .collect::<Result<Vec<_>>>()?;
                keyed.push((k, row));
            }
            keyed.sort_by(|(a, _), (b, _)| {
                keys.iter()
                    .zip(a.iter().zip(b))
                    .map(|(k, (a, b))| match (a.is_null(), b.is_null()) {
                        (true, true) => Ordering::Equal,
                        (true, false) if k.nulls_first => Ordering::Less,
                        (true, false) => Ordering::Greater,
                        (false, true) if k.nulls_first => Ordering::Greater,
                        (false, true) => Ordering::Less,
                        _ if k.desc => order_values(b, a),
                        _ => order_values(a, b),
                    })
                    .find(|o| o.is_ne())
                    .unwrap_or(Ordering::Equal)
            });
            t.rows = keyed.into_iter().map(|(_, r)| r).collect();
        }
        Stage::Take(n) => {
            t.rows.truncate(*n);
            t.limited = true;
        }
        Stage::Distinct(names) => {
            let slots = names
                .iter()
                .map(|n| index(&t.columns, n))
                .collect::<Result<Vec<_>>>()?;
            let cols: Vec<Column> = slots.iter().map(|i| t.columns[*i].clone()).collect();
            unique(&cols)?;
            if cols.iter().any(|c| c.ty == Type::Dynamic) {
                return Err("distinct of a dynamic column is not supported; cast it first".into());
            }
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for row in &t.rows {
                let v: Vec<Value> = slots.iter().map(|i| row[*i].clone()).collect();
                if seen.insert(key(&v)) {
                    out.push(v);
                }
            }
            t.rows = out;
            t.columns = cols;
        }
        Stage::Count => {
            t.rows = vec![vec![Value::from(t.rows.len())]];
            t.columns = vec![Column {
                name: "Count".into(),
                ty: Type::Long,
            }];
        }
    }
    Ok(())
}

impl Table {
    pub fn object(&self, row: &[Value]) -> Value {
        Value::Object(
            self.columns
                .iter()
                .zip(row)
                .map(|(c, v)| (c.name.clone(), v.clone()))
                .collect::<Map<_, _>>(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn table() -> Table {
        let col = |name: &str, ty| Column {
            name: name.into(),
            ty,
        };
        Table {
            columns: vec![
                col("name", Type::String),
                col("location", Type::String),
                col("properties", Type::Dynamic),
                col("tags", Type::Dynamic),
            ],
            rows: vec![
                vec![
                    json!("web-01"),
                    json!("eastus"),
                    json!({"size": 4, "sku": "Standard", "on": true}),
                    json!({"env": "prod"}),
                ],
                vec![
                    json!("Web-02"),
                    json!("westus"),
                    json!({"size": 16}),
                    Value::Null,
                ],
                vec![
                    json!("db"),
                    json!("eastus"),
                    json!({"sku": "basic"}),
                    json!({"env": "dev"}),
                ],
            ],
            limited: false,
        }
    }

    fn run(q: &str) -> Result<Vec<Value>> {
        let t = Query::parse(&format!("Resources | {q}"))?.run(table())?;
        Ok(t.rows.iter().map(|r| t.object(r)).collect())
    }

    fn names(q: &str) -> Vec<String> {
        run(&format!("{q} | project name"))
            .unwrap()
            .iter()
            .map(|v| v["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn filters() {
        assert_eq!(names("where name == 'web-02'"), Vec::<String>::new());
        assert_eq!(names("where name =~ 'web-02'"), ["Web-02"]);
        assert_eq!(names("where name startswith 'WEB'"), ["web-01", "Web-02"]);
        assert_eq!(names("where name startswith_cs 'web'"), ["web-01"]);
        assert_eq!(names("where name has 'web'"), ["web-01", "Web-02"]);
        assert_eq!(names("where name has 'we'"), Vec::<String>::new());
        assert_eq!(names("where name !contains 'web'"), ["db"]);
        assert_eq!(names("where name in ('db', 'web-02')"), ["db"]);
        assert_eq!(names("where name in~ ('db', 'web-02')"), ["Web-02", "db"]);
        assert_eq!(names("where tags.env != 'prod'"), ["Web-02", "db"]);
        assert_eq!(names("where tags['env'] == 'prod'"), ["web-01"]);
        assert_eq!(names("where properties.size > 4"), ["Web-02"]);
        assert_eq!(names("where properties.size != 4"), ["Web-02", "db"]);
        assert_eq!(names("where properties.on == true"), ["web-01"]);
        assert_eq!(names("where isnull(tags)"), ["Web-02"]);
        assert_eq!(names("where isempty(properties.sku)"), ["Web-02"]);
        assert_eq!(
            names("where (name == 'db' or name == 'web-01') and location == 'eastus'"),
            ["web-01", "db"]
        );
        assert_eq!(
            names("where not(location == 'eastus') // trailing comment"),
            ["Web-02"]
        );
        assert_eq!(names("where tostring(tags) contains 'dev'"), ["db"]);
    }

    #[test]
    fn shapes() {
        assert_eq!(
            run("summarize count() by location | order by count_ desc").unwrap(),
            [
                json!({"location": "eastus", "count_": 2}),
                json!({"location": "westus", "count_": 1})
            ]
        );
        assert_eq!(
            run("where name == 'x' | summarize count()").unwrap(),
            [json!({"count_": 0})]
        );
        assert_eq!(run("count").unwrap(), [json!({"Count": 3})]);
        assert_eq!(
            run("distinct location | sort by location asc").unwrap(),
            [json!({"location": "eastus"}), json!({"location": "westus"})]
        );
        assert_eq!(
            run("extend n = toint(properties.size) | top 2 by n asc | project name, n").unwrap(),
            [
                json!({"name": "db", "n": null}),
                json!({"name": "web-01", "n": 4})
            ]
        );
        assert_eq!(
            run("where name == 'db' | take 1 | project properties.size, up = toupper(name)")
                .unwrap(),
            [json!({"properties_size": null, "up": "DB"})]
        );
    }

    #[test]
    fn refusals() {
        for q in [
            "join kind=inner (Resources) on id",
            "mv-expand tags",
            "summarize dcount(name)",
            "summarize count() by properties.sku",
            "order by properties.size",
            "where properties.sku == 5",
            "where properties == 'x'",
            "where name > 'a'",
            "where name == 5",
            "where Name == 'db'",
            "where name.first == 'db'",
            "where name matches regex 'a'",
            "where name !between (1 .. 2)",
            "where strlen(name) > 1",
            "where name",
            "project tolower(name)",
            "project name, name",
            "where properties == tags",
        ] {
            assert!(run(q).is_err(), "{q}");
        }
        assert!(Query::parse("SecurityResources").is_err());
        assert!(Query::parse("where name == 'a'").is_err());
        assert!(Query::parse(&format!("Resources | where {}true", "(".repeat(500))).is_err());
    }
}
