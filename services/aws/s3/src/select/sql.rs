//! The SQL subset of S3 Select: its parser and how an expression is evaluated over one record.

use super::json::J;

/// An S3 Select error code and its message.
pub type Fail = (&'static str, String);

/// Parsing and evaluation recurse once for each nested expression.
const MAX_DEPTH: usize = 32;

#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// An unquoted word: a keyword or a name matched without case.
    Word(String),
    /// A double-quoted name, matched with case.
    Name(String),
    Str(String),
    Num(String),
    Sym(&'static str),
}

#[derive(Debug)]
pub enum Step {
    Name {
        name: String,
        exact: bool,
    },
    Index(usize),
    /// `[*]`: every item of a list, allowed in FROM only.
    Each,
}

#[derive(Debug, Clone, Copy)]
pub enum Agg {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

#[derive(Debug)]
pub enum Expr {
    Lit(J),
    Column(Vec<Step>),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    Like(Box<Expr>, Box<Expr>, Option<Box<Expr>>),
    In(Box<Expr>, Vec<Expr>),
    Between(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `IS NULL`, or `IS MISSING` when the flag is set.
    Is(Box<Expr>, bool),
    Cast(Box<Expr>, &'static str),
    Call(&'static str, Vec<Expr>),
    Agg(Agg, Option<Box<Expr>>),
}

#[derive(Debug)]
pub struct Query {
    /// `None` is `SELECT *`.
    pub columns: Option<Vec<(Expr, Option<String>)>>,
    pub from: Vec<Step>,
    pub alias: Option<String>,
    pub filter: Option<Expr>,
    pub limit: Option<usize>,
}

impl Query {
    pub fn aggregates(&self) -> bool {
        self.columns
            .as_ref()
            .is_some_and(|c| matches!(c.first(), Some((Expr::Agg(..), _))))
    }
}

fn unexpected(what: impl std::fmt::Display) -> Fail {
    ("ParseUnexpectedToken", format!("Unexpected {what}"))
}

fn tokens(text: &str) -> Result<Vec<Token>, Fail> {
    const SYMBOLS: [&str; 18] = [
        "<=", ">=", "<>", "!=", "=", "<", ">", "+", "-", "*", "/", "%", "(", ")", ",", ".", "[",
        "]",
    ];
    let mut out = Vec::new();
    let mut rest = text.trim_start();
    while let Some(c) = rest.chars().next() {
        let used = if c == '\'' || c == '"' {
            let mut value = String::new();
            let mut chars = rest.char_indices().skip(1).peekable();
            let end = loop {
                match chars.next() {
                    // A doubled quote stands for itself.
                    Some((_, q)) if q == c && chars.peek().is_some_and(|(_, n)| *n == c) => {
                        chars.next();
                        value.push(c);
                    }
                    Some((i, q)) if q == c => break i + 1,
                    Some((_, other)) => value.push(other),
                    None => return Err(unexpected("end of a quoted value")),
                }
            };
            out.push(if c == '"' {
                Token::Name(value)
            } else {
                Token::Str(value)
            });
            end
        } else if c.is_ascii_digit() {
            let end = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            out.push(Token::Num(rest[..end].into()));
            end
        } else if c.is_alphabetic() || c == '_' {
            let end = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            out.push(Token::Word(rest[..end].into()));
            end
        } else if let Some(s) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            out.push(Token::Sym(s));
            s.len()
        } else {
            return Err(unexpected(format!("character {c}")));
        };
        rest = rest[used..].trim_start();
    }
    Ok(out)
}

const RESERVED: [&str; 14] = [
    "select", "from", "where", "limit", "as", "and", "or", "not", "is", "in", "like", "between",
    "escape", "cast",
];

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
}

pub fn parse(text: &str) -> Result<Query, Fail> {
    let mut p = Parser {
        tokens: tokens(text)?,
        at: 0,
        depth: 0,
    };
    p.expect_word("select")?;
    let columns = if p.sym("*") {
        None
    } else {
        let mut columns = vec![p.projection()?];
        while p.sym(",") {
            columns.push(p.projection()?);
        }
        let aggregates = columns
            .iter()
            .filter(|(e, _)| matches!(e, Expr::Agg(..)))
            .count();
        if aggregates > 0 && aggregates < columns.len() {
            return Err((
                "ParseUnsupportedSyntax",
                "Aggregates cannot be selected beside other expressions".into(),
            ));
        }
        Some(columns)
    };
    p.expect_word("from")?;
    match p.next() {
        Some(Token::Word(w)) if w.eq_ignore_ascii_case("s3object") => {}
        _ => return Err(unexpected("source; only S3Object can be selected from")),
    }
    let from = p.path()?;
    let alias = if p.word("as") {
        Some(p.name()?)
    } else {
        match p.peek() {
            Some(Token::Word(w)) if !RESERVED.contains(&w.to_ascii_lowercase().as_str()) => {
                Some(p.name()?)
            }
            _ => None,
        }
    };
    let filter = if p.word("where") {
        Some(p.expr()?)
    } else {
        None
    };
    let limit = if p.word("limit") {
        match p.next() {
            Some(Token::Num(n)) => Some(n.parse().map_err(|_| unexpected("LIMIT value"))?),
            _ => return Err(unexpected("LIMIT value")),
        }
    } else {
        None
    };
    if p.peek().is_some() {
        return Err(unexpected("text after the statement"));
    }
    Ok(Query {
        columns,
        from,
        alias,
        filter,
        limit,
    })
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

    fn sym(&mut self, s: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Sym(x)) if *x == s);
        self.at += usize::from(found);
        found
    }

    fn word(&mut self, w: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Word(x)) if x.eq_ignore_ascii_case(w));
        self.at += usize::from(found);
        found
    }

    fn expect_sym(&mut self, s: &str) -> Result<(), Fail> {
        self.sym(s)
            .then_some(())
            .ok_or_else(|| unexpected(format!("token where {s} belongs")))
    }

    fn expect_word(&mut self, w: &str) -> Result<(), Fail> {
        self.word(w)
            .then_some(())
            .ok_or_else(|| unexpected(format!("token where {w} belongs")))
    }

    fn name(&mut self) -> Result<String, Fail> {
        match self.next() {
            Some(Token::Word(w) | Token::Name(w)) => Ok(w),
            _ => Err(unexpected("token where a name belongs")),
        }
    }

    fn path(&mut self) -> Result<Vec<Step>, Fail> {
        let mut out = Vec::new();
        loop {
            if self.sym(".") {
                out.push(match self.next() {
                    Some(Token::Word(name)) => Step::Name { name, exact: false },
                    Some(Token::Name(name)) => Step::Name { name, exact: true },
                    _ => return Err(unexpected("token after a dot")),
                });
            } else if self.sym("[") {
                out.push(match self.next() {
                    Some(Token::Sym("*")) => Step::Each,
                    Some(Token::Num(n)) => Step::Index(n.parse().map_err(|_| unexpected("index"))?),
                    Some(Token::Str(name)) => Step::Name { name, exact: true },
                    _ => return Err(unexpected("token in brackets")),
                });
                self.expect_sym("]")?;
            } else {
                return Ok(out);
            }
        }
    }

    fn projection(&mut self) -> Result<(Expr, Option<String>), Fail> {
        let e = self.expr()?;
        let alias = if self.word("as") {
            Some(self.name()?)
        } else {
            None
        };
        Ok((e, alias))
    }

    fn expr(&mut self) -> Result<Expr, Fail> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err((
                "ParseUnsupportedSyntax",
                "The expression is nested too deeply".into(),
            ));
        }
        let mut left = self.and()?;
        let mut chain = 0;
        while self.word("or") {
            chain = self.chain(chain)?;
            left = Expr::Binary("or", Box::new(left), Box::new(self.and()?));
        }
        self.depth -= 1;
        Ok(left)
    }

    /// A long chain of operators nests as deeply as parentheses do.
    fn chain(&self, n: usize) -> Result<usize, Fail> {
        (n < 256).then_some(n + 1).ok_or((
            "ParseUnsupportedSyntax",
            "The expression has too many operators".into(),
        ))
    }

    fn and(&mut self) -> Result<Expr, Fail> {
        let mut left = self.not()?;
        let mut chain = 0;
        while self.word("and") {
            chain = self.chain(chain)?;
            left = Expr::Binary("and", Box::new(left), Box::new(self.not()?));
        }
        Ok(left)
    }

    fn not(&mut self) -> Result<Expr, Fail> {
        let mut count = 0;
        while self.word("not") {
            count = self.chain(count)?;
        }
        let mut e = self.comparison()?;
        for _ in 0..count {
            e = Expr::Not(Box::new(e));
        }
        Ok(e)
    }

    fn comparison(&mut self) -> Result<Expr, Fail> {
        let left = self.sum()?;
        for op in ["=", "!=", "<>", "<=", ">=", "<", ">"] {
            if self.sym(op) {
                let op = if op == "<>" { "!=" } else { op };
                return Ok(Expr::Binary(op, Box::new(left), Box::new(self.sum()?)));
            }
        }
        if self.word("is") {
            let negated = self.word("not");
            let missing = self.word("missing");
            if !missing {
                self.expect_word("null")?;
            }
            let e = Expr::Is(Box::new(left), missing);
            return Ok(if negated { Expr::Not(Box::new(e)) } else { e });
        }
        let negated = self.word("not");
        let e = if self.word("like") {
            let pattern = self.sum()?;
            let escape = if self.word("escape") {
                Some(Box::new(self.sum()?))
            } else {
                None
            };
            Expr::Like(Box::new(left), Box::new(pattern), escape)
        } else if self.word("in") {
            self.expect_sym("(")?;
            let mut items = vec![self.expr()?];
            while self.sym(",") {
                items.push(self.expr()?);
            }
            self.expect_sym(")")?;
            Expr::In(Box::new(left), items)
        } else if self.word("between") {
            let low = self.sum()?;
            self.expect_word("and")?;
            Expr::Between(Box::new(left), Box::new(low), Box::new(self.sum()?))
        } else if negated {
            return Err(unexpected("token after NOT"));
        } else {
            return Ok(left);
        };
        Ok(if negated { Expr::Not(Box::new(e)) } else { e })
    }

    fn sum(&mut self) -> Result<Expr, Fail> {
        let mut left = self.product()?;
        let mut chain = 0;
        loop {
            let Some(op) = ["+", "-"].into_iter().find(|op| self.sym(op)) else {
                return Ok(left);
            };
            chain = self.chain(chain)?;
            left = Expr::Binary(op, Box::new(left), Box::new(self.product()?));
        }
    }

    fn product(&mut self) -> Result<Expr, Fail> {
        let mut left = self.unary()?;
        let mut chain = 0;
        loop {
            let Some(op) = ["*", "/", "%"].into_iter().find(|op| self.sym(op)) else {
                return Ok(left);
            };
            chain = self.chain(chain)?;
            left = Expr::Binary(op, Box::new(left), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Expr, Fail> {
        let mut count = 0;
        while self.sym("-") {
            count = self.chain(count)?;
        }
        let mut e = self.primary()?;
        for _ in 0..count {
            e = Expr::Neg(Box::new(e));
        }
        Ok(e)
    }

    fn primary(&mut self) -> Result<Expr, Fail> {
        match self.next() {
            Some(Token::Str(s)) => Ok(Expr::Lit(J::Str(s))),
            Some(Token::Num(n)) => match n.parse::<f64>() {
                Ok(_) => Ok(Expr::Lit(J::Num(n))),
                Err(_) => Err(unexpected("number")),
            },
            Some(Token::Sym("(")) => {
                let e = self.expr()?;
                self.expect_sym(")")?;
                Ok(e)
            }
            Some(Token::Name(name)) => {
                let mut path = vec![Step::Name { name, exact: true }];
                path.extend(self.path()?);
                Ok(Expr::Column(path))
            }
            Some(Token::Word(w)) => {
                let lower = w.to_ascii_lowercase();
                match lower.as_str() {
                    "true" => Ok(Expr::Lit(J::Bool(true))),
                    "false" => Ok(Expr::Lit(J::Bool(false))),
                    "null" => Ok(Expr::Lit(J::Null)),
                    "cast" => self.cast(),
                    _ if self.sym("(") => self.call(&lower),
                    _ if RESERVED.contains(&lower.as_str()) => Err(unexpected(w)),
                    _ => {
                        let mut path = vec![Step::Name {
                            name: w,
                            exact: false,
                        }];
                        path.extend(self.path()?);
                        Ok(Expr::Column(path))
                    }
                }
            }
            _ => Err(unexpected("end or symbol where a value belongs")),
        }
    }

    fn cast(&mut self) -> Result<Expr, Fail> {
        self.expect_sym("(")?;
        let e = self.expr()?;
        self.expect_word("as")?;
        let kind = match self.name()?.to_ascii_lowercase().as_str() {
            "int" | "integer" => "int",
            "float" | "decimal" | "numeric" => "float",
            "string" => "string",
            "bool" | "boolean" => "bool",
            other => {
                return Err((
                    "UnsupportedSqlOperation",
                    format!("MCLE cannot CAST to {other}"),
                ))
            }
        };
        self.expect_sym(")")?;
        Ok(Expr::Cast(Box::new(e), kind))
    }

    fn call(&mut self, name: &str) -> Result<Expr, Fail> {
        let agg = match name {
            "count" => Some(Agg::Count),
            "sum" => Some(Agg::Sum),
            "min" => Some(Agg::Min),
            "max" => Some(Agg::Max),
            "avg" => Some(Agg::Avg),
            _ => None,
        };
        if let Some(agg) = agg {
            let argument = if matches!(agg, Agg::Count) && self.sym("*") {
                None
            } else {
                Some(Box::new(self.expr()?))
            };
            self.expect_sym(")")?;
            return Ok(Expr::Agg(agg, argument));
        }
        let (function, arguments) = match name {
            "lower" => ("lower", 1..=1),
            "upper" => ("upper", 1..=1),
            "trim" => ("trim", 1..=1),
            "char_length" | "character_length" => ("length", 1..=1),
            "coalesce" => ("coalesce", 1..=64),
            "nullif" => ("nullif", 2..=2),
            other => {
                return Err((
                    "UnsupportedFunction",
                    format!("MCLE does not support the function {other}"),
                ))
            }
        };
        let mut items = vec![self.expr()?];
        while self.sym(",") {
            items.push(self.expr()?);
        }
        self.expect_sym(")")?;
        if !arguments.contains(&items.len()) {
            return Err((
                "EvaluatorInvalidArguments",
                format!("Wrong number of arguments for {name}"),
            ));
        }
        Ok(Expr::Call(function, items))
    }
}

/// One record being evaluated. `header` is set for CSV, whose columns are also `_1`, `_2`, …
pub struct Row<'a> {
    pub value: &'a J,
    /// The column names, empty when the object gives none.
    pub header: Option<&'a [String]>,
    pub alias: Option<&'a str>,
}

impl Row<'_> {
    /// The value at `path` and the name it was found under; `None` is MISSING.
    pub fn column(&self, path: &[Step]) -> Result<Option<(J, Option<String>)>, Fail> {
        let mut path = path;
        // A leading alias or S3Object names the record itself.
        if let [Step::Name { name, exact }, rest @ ..] = path {
            let is = |n: &str| name.eq_ignore_ascii_case(n);
            if !rest.is_empty() && !exact && (is("s3object") || self.alias.is_some_and(is)) {
                path = rest;
            }
        }
        let mut value = self.value;
        let mut found = None;
        for (depth, step) in path.iter().enumerate() {
            let next = match (step, value) {
                (Step::Name { name, exact }, J::Obj(members)) => {
                    let named = members.iter().find(|(k, _)| k == name).or_else(|| {
                        members
                            .iter()
                            .find(|(k, _)| !exact && k.eq_ignore_ascii_case(name))
                    });
                    let positional = || {
                        let n: usize = name.strip_prefix('_')?.parse().ok()?;
                        members.get(n.checked_sub(1)?)
                    };
                    let csv = self.header.filter(|_| depth == 0);
                    match named.or_else(|| csv.is_some().then(positional).flatten()) {
                        Some((k, v)) => {
                            found = Some(k.clone());
                            Some(v)
                        }
                        // A short row lacks a named column; any other name is a mistake.
                        None if csv.is_some_and(|h| {
                            !name.starts_with('_')
                                && !h.iter().any(|c| c.eq_ignore_ascii_case(name))
                        }) =>
                        {
                            return Err((
                                "EvaluatorBindingDoesNotExist",
                                format!("There is no column {name}"),
                            ))
                        }
                        None => None,
                    }
                }
                (Step::Index(i), J::Arr(items)) => items.get(*i),
                (Step::Each, _) => {
                    return Err((
                        "ParseUnsupportedSyntax",
                        "[*] is only supported in FROM".into(),
                    ))
                }
                _ => None,
            };
            match next {
                Some(v) => value = v,
                None => return Ok(None),
            }
        }
        Ok(Some((value.clone(), found)))
    }

    pub fn eval(&self, e: &Expr) -> Result<Option<J>, Fail> {
        Ok(match e {
            Expr::Lit(v) => Some(v.clone()),
            Expr::Column(path) => self.column(path)?.map(|(v, _)| v),
            Expr::Not(e) => self.truth(e)?.map(|b| J::Bool(!b)).or(Some(J::Null)),
            Expr::Neg(e) => match self.eval(e)? {
                Some(J::Num(n)) => Some(J::Num(match n.strip_prefix('-') {
                    Some(positive) => positive.into(),
                    None => format!("-{n}"),
                })),
                None | Some(J::Null) => Some(J::Null),
                Some(_) => return Err(not_a_number()),
            },
            Expr::Binary(op @ ("and" | "or"), a, b) => {
                let (a, b) = (self.truth(a)?, self.truth(b)?);
                let deciding = *op == "or";
                Some(if a == Some(deciding) || b == Some(deciding) {
                    J::Bool(deciding)
                } else if a.is_none() || b.is_none() {
                    J::Null
                } else {
                    J::Bool(!deciding)
                })
            }
            Expr::Binary(op, a, b) => {
                let (a, b) = (self.eval(a)?, self.eval(b)?);
                let (Some(a), Some(b)) = (a, b) else {
                    return Ok(Some(J::Null));
                };
                if a == J::Null || b == J::Null {
                    return Ok(Some(J::Null));
                }
                Some(match *op {
                    "+" | "-" | "*" | "/" | "%" => arithmetic(op, &a, &b)?,
                    _ => {
                        let order = compare(&a, &b)?;
                        if matches!(a, J::Bool(_)) && !matches!(*op, "=" | "!=") {
                            return Err(("InvalidDataType", "Booleans have no order".into()));
                        }
                        J::Bool(match *op {
                            "=" => order.is_eq(),
                            "!=" => !order.is_eq(),
                            "<" => order.is_lt(),
                            "<=" => order.is_le(),
                            ">" => order.is_gt(),
                            _ => order.is_ge(),
                        })
                    }
                })
            }
            Expr::Like(value, pattern, escape) => {
                let (value, pattern) = (self.eval(value)?, self.eval(pattern)?);
                let escape = match escape {
                    None => None,
                    Some(e) => match self.eval(e)? {
                        Some(J::Str(s)) if s.chars().count() == 1 => s.chars().next(),
                        _ => {
                            return Err((
                                "LikeInvalidInputs",
                                "ESCAPE takes a single character".into(),
                            ))
                        }
                    },
                };
                match (value, pattern) {
                    (Some(J::Str(v)), Some(J::Str(p))) => Some(J::Bool(like(&v, &p, escape))),
                    (None | Some(J::Null), _) | (_, None | Some(J::Null)) => Some(J::Null),
                    _ => return Err(("LikeInvalidInputs", "LIKE compares strings".into())),
                }
            }
            Expr::In(value, items) => {
                let Some(value) = self.eval(value)?.filter(|v| *v != J::Null) else {
                    return Ok(Some(J::Null));
                };
                let mut unknown = false;
                for item in items {
                    match self.eval(item)? {
                        None | Some(J::Null) => unknown = true,
                        Some(other) => {
                            if compare(&value, &other)?.is_eq() {
                                return Ok(Some(J::Bool(true)));
                            }
                        }
                    }
                }
                Some(if unknown { J::Null } else { J::Bool(false) })
            }
            Expr::Between(value, low, high) => {
                let (v, low, high) = (self.eval(value)?, self.eval(low)?, self.eval(high)?);
                match (v, low, high) {
                    (Some(v), Some(low), Some(high))
                        if v != J::Null && low != J::Null && high != J::Null =>
                    {
                        Some(J::Bool(
                            compare(&v, &low)?.is_ge() && compare(&v, &high)?.is_le(),
                        ))
                    }
                    _ => Some(J::Null),
                }
            }
            Expr::Is(e, missing) => {
                let v = self.eval(e)?;
                Some(J::Bool(if *missing {
                    v.is_none()
                } else {
                    matches!(v, None | Some(J::Null))
                }))
            }
            Expr::Cast(e, kind) => match self.eval(e)? {
                None => None,
                Some(J::Null) => Some(J::Null),
                Some(v) => Some(cast(v, kind)?),
            },
            Expr::Call(name, arguments) => return self.call(name, arguments),
            Expr::Agg(..) => {
                return Err((
                    "ParseUnsupportedSyntax",
                    "An aggregate is only allowed as a whole selected column".into(),
                ))
            }
        })
    }

    /// `None` is unknown, which selects nothing.
    pub fn truth(&self, e: &Expr) -> Result<Option<bool>, Fail> {
        match self.eval(e)? {
            Some(J::Bool(b)) => Ok(Some(b)),
            None | Some(J::Null) => Ok(None),
            Some(_) => Err((
                "InvalidDataType",
                "A condition must be true or false".into(),
            )),
        }
    }

    fn call(&self, name: &str, arguments: &[Expr]) -> Result<Option<J>, Fail> {
        let mut values = Vec::with_capacity(arguments.len());
        for a in arguments {
            values.push(self.eval(a)?);
        }
        Ok(match (name, values.as_slice()) {
            ("coalesce", all) => all
                .iter()
                .flatten()
                .find(|v| **v != J::Null)
                .cloned()
                .or(Some(J::Null)),
            ("nullif", [a, b]) => match (a, b) {
                (Some(a), Some(b)) if *a != J::Null && *b != J::Null && compare(a, b)?.is_eq() => {
                    Some(J::Null)
                }
                _ => a.clone(),
            },
            (_, [None | Some(J::Null)]) => Some(J::Null),
            ("lower", [Some(J::Str(s))]) => Some(J::Str(s.to_lowercase())),
            ("upper", [Some(J::Str(s))]) => Some(J::Str(s.to_uppercase())),
            ("trim", [Some(J::Str(s))]) => Some(J::Str(s.trim_matches(' ').into())),
            ("length", [Some(J::Str(s))]) => Some(J::Num(s.chars().count().to_string())),
            _ => {
                return Err((
                    "EvaluatorInvalidArguments",
                    format!("{name} takes a string"),
                ))
            }
        })
    }
}

fn not_a_number() -> Fail {
    (
        "InvalidDataType",
        "Arithmetic needs numbers; CAST a string to INT or FLOAT first".into(),
    )
}

pub fn compare(a: &J, b: &J) -> Result<std::cmp::Ordering, Fail> {
    let mixed = || {
        (
            "InvalidDataType",
            "Values of different types cannot be compared; CAST one of them".to_string(),
        )
    };
    match (a, b) {
        (J::Num(a), J::Num(b)) => match (a.parse::<i128>(), b.parse::<i128>()) {
            (Ok(a), Ok(b)) => Ok(a.cmp(&b)),
            _ => a
                .parse::<f64>()
                .ok()
                .zip(b.parse::<f64>().ok())
                .and_then(|(a, b)| a.partial_cmp(&b))
                .ok_or_else(mixed),
        },
        (J::Str(a), J::Str(b)) => Ok(a.cmp(b)),
        (J::Bool(a), J::Bool(b)) => Ok(a.cmp(b)),
        _ => Err(mixed()),
    }
}

pub fn arithmetic(op: &str, a: &J, b: &J) -> Result<J, Fail> {
    let (J::Num(a), J::Num(b)) = (a, b) else {
        return Err(not_a_number());
    };
    let overflow = || ("IntegerOverflow", "The result does not fit a number".into());
    let zero = || ("EvaluatorInvalidArguments", "Division by zero".into());
    if let (Ok(a), Ok(b)) = (a.parse::<i128>(), b.parse::<i128>()) {
        if b == 0 && matches!(op, "/" | "%") {
            return Err(zero());
        }
        let out = match op {
            "+" => a.checked_add(b),
            "-" => a.checked_sub(b),
            "*" => a.checked_mul(b),
            "/" => a.checked_div(b),
            _ => a.checked_rem(b),
        };
        return out.map(|n| J::Num(n.to_string())).ok_or_else(overflow);
    }
    let (a, b): (f64, f64) = (
        a.parse().map_err(|_| not_a_number())?,
        b.parse().map_err(|_| not_a_number())?,
    );
    if b == 0.0 && matches!(op, "/" | "%") {
        return Err(zero());
    }
    let out = match op {
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        "/" => a / b,
        _ => a % b,
    };
    out.is_finite()
        .then(|| J::Num(format!("{out:?}")))
        .ok_or_else(overflow)
}

fn cast(v: J, kind: &str) -> Result<J, Fail> {
    let text = match &v {
        J::Str(s) => s.trim().to_string(),
        J::Num(n) => n.clone(),
        J::Bool(b) => b.to_string(),
        _ => return Err(("CastFailed", "A list or object cannot be cast".into())),
    };
    let failed = || {
        (
            "CastFailed",
            format!("Attempt to convert '{text}' to {kind} failed"),
        )
    };
    Ok(match kind {
        "string" => J::Str(match v {
            J::Str(s) => s,
            _ => text,
        }),
        "bool" => match text.to_ascii_lowercase().as_str() {
            "true" => J::Bool(true),
            "false" => J::Bool(false),
            _ => return Err(failed()),
        },
        "int" => match text.parse::<i64>() {
            Ok(n) => J::Num(n.to_string()),
            // A number is truncated toward zero; a string must already be an integer.
            Err(_) => match text.parse::<f64>() {
                Ok(f) if matches!(v, J::Num(_)) && f.abs() < i64::MAX as f64 => {
                    J::Num((f.trunc() as i64).to_string())
                }
                _ => return Err(failed()),
            },
        },
        _ => match text.parse::<f64>() {
            Ok(f) if f.is_finite() => J::Num(format!("{f:?}")),
            _ => return Err(failed()),
        },
    })
}

/// `%` matches any run of characters and `_` any one.
fn like(value: &str, pattern: &str, escape: Option<char>) -> bool {
    enum Part {
        Any,
        One,
        Exact(char),
    }
    let mut parts = Vec::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        parts.push(match c {
            c if Some(c) == escape => Part::Exact(chars.next().unwrap_or(c)),
            '%' => Part::Any,
            '_' => Part::One,
            c => Part::Exact(c),
        });
    }
    let value: Vec<char> = value.chars().collect();
    // Greedy match, returning to the last `%` when what follows it does not fit.
    let (mut v, mut p, mut back) = (0, 0, None);
    while v < value.len() {
        match parts.get(p) {
            Some(Part::Any) => {
                back = Some((p, v));
                p += 1;
            }
            Some(Part::One) => (v, p) = (v + 1, p + 1),
            Some(Part::Exact(c)) if *c == value[v] => (v, p) = (v + 1, p + 1),
            _ => match back {
                Some((star, from)) => {
                    back = Some((star, from + 1));
                    (v, p) = (from + 1, star + 1);
                }
                None => return false,
            },
        }
    }
    parts[p..].iter().all(|x| matches!(x, Part::Any))
}
