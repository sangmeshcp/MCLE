//! The Logs Insights query language: the commands `fields`, `display`, `filter`, `stats`,
//! `sort`, `limit`, `parse` and `dedup` and the expressions they take.

use super::regex::Regex;

const MAX_NESTING: usize = 64;

#[derive(Debug)]
pub enum Expr {
    Field(String),
    Str(String),
    Num(f64),
    Regex(Regex),
    List(Vec<Expr>),
    Call(String, Vec<Expr>),
    /// An aggregate function and its arguments; `count(*)` has none.
    Aggregate(String, Vec<Expr>),
    Not(Box<Expr>),
    Negate(Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
}

/// An expression and the column it is shown as.
#[derive(Debug)]
pub struct Column {
    pub name: String,
    pub expr: Expr,
}

#[derive(Debug)]
pub enum Source {
    /// Literal parts around each `*`, and the names the `*`s are given.
    Glob(Vec<String>, Vec<String>),
    Pattern(Regex),
}

#[derive(Debug)]
pub enum Command {
    Fields(Vec<Column>),
    Display(Vec<Column>),
    Filter(Expr),
    Stats(Vec<Column>, Vec<Column>),
    Sort(Vec<(Expr, bool)>),
    Limit(usize),
    Parse(String, Source),
    Dedup(Vec<Expr>),
}

const AGGREGATES: &[&str] = &[
    "count",
    "count_distinct",
    "sum",
    "avg",
    "min",
    "max",
    "pct",
    "median",
    "stddev",
    "earliest",
    "latest",
    "sortsFirst",
    "sortsLast",
];

/// The scalar functions and how many arguments each takes, at least and at most.
const FUNCTIONS: &[(&str, usize, usize)] = &[
    ("abs", 1, 1),
    ("ceil", 1, 1),
    ("floor", 1, 1),
    ("sqrt", 1, 1),
    ("log", 1, 1),
    ("greatest", 1, 64),
    ("least", 1, 64),
    ("coalesce", 1, 64),
    ("ispresent", 1, 1),
    ("isempty", 1, 1),
    ("isblank", 1, 1),
    ("concat", 1, 64),
    ("strlen", 1, 1),
    ("toupper", 1, 1),
    ("tolower", 1, 1),
    ("trim", 1, 2),
    ("ltrim", 1, 2),
    ("rtrim", 1, 2),
    ("strcontains", 2, 2),
    ("replace", 3, 3),
    ("substr", 2, 3),
    ("bin", 1, 1),
    ("datefloor", 2, 2),
    ("toMillis", 1, 1),
    ("fromMillis", 1, 1),
];

struct Parser<'a> {
    src: &'a str,
    at: usize,
    nesting: usize,
    aggregates: bool,
}

fn name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '@'
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '@' | '.')
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.at..]
    }

    fn space(&mut self) {
        loop {
            let trimmed = self.rest().trim_start();
            self.at = self.src.len() - trimmed.len();
            if !trimmed.starts_with('#') {
                return;
            }
            self.at += trimmed.find('\n').unwrap_or(trimmed.len());
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.space();
        self.rest().chars().next()
    }

    fn eat(&mut self, token: &str) -> bool {
        self.space();
        let ok = self.rest().starts_with(token);
        if ok {
            self.at += token.len();
        }
        ok
    }

    /// Eats a keyword that is not the start of a longer name.
    fn word(&mut self, w: &str) -> bool {
        self.space();
        let ok = self
            .rest()
            .strip_prefix(w)
            .is_some_and(|r| !r.starts_with(name_char));
        if ok {
            self.at += w.len();
        }
        ok
    }

    fn need(&mut self, token: &str) -> Result<(), String> {
        if self.eat(token) {
            Ok(())
        } else {
            Err(self.unexpected(&format!("expected {token}")))
        }
    }

    fn unexpected(&self, what: &str) -> String {
        let near: String = self.rest().chars().take(30).collect();
        if near.is_empty() {
            format!("{what} at the end of the query")
        } else {
            format!("{what} near \"{near}\"")
        }
    }

    fn name(&mut self) -> Result<String, String> {
        if self.eat("`") {
            let end = self.rest().find('`').ok_or("unterminated field name")?;
            let name = self.rest()[..end].to_string();
            self.at += end + 1;
            return Ok(name);
        }
        if !self.peek().is_some_and(name_start) {
            return Err(self.unexpected("expected a field name"));
        }
        let end = self
            .rest()
            .find(|c| !name_char(c))
            .unwrap_or(self.rest().len());
        let name = self.rest()[..end].to_string();
        self.at += end;
        Ok(name)
    }

    /// Text up to the closing `quote`; a backslash keeps the next character from closing it.
    fn quoted(&mut self, quote: char) -> Result<String, String> {
        let mut out = String::new();
        let mut chars = self.rest().char_indices();
        while let Some((i, c)) = chars.next() {
            if c == quote {
                self.at += i + 1;
                return Ok(out);
            }
            if c == '\\' {
                let (_, next) = chars.next().ok_or("unterminated string")?;
                if next != quote && (quote == '/' || next != '\\') {
                    out.push('\\');
                }
                out.push(next);
            } else {
                out.push(c);
            }
        }
        Err("unterminated string or regular expression".into())
    }

    fn regex(&mut self) -> Result<Regex, String> {
        let source = self.quoted('/')?;
        Regex::new(&source)
    }

    fn expr(&mut self) -> Result<Expr, String> {
        self.nesting += 1;
        if self.nesting > MAX_NESTING {
            return Err("the expression is nested too deeply".into());
        }
        let mut left = self.and()?;
        while self.word("or") {
            left = Expr::Binary("or", Box::new(left), Box::new(self.and()?));
        }
        self.nesting -= 1;
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut left = self.not()?;
        let mut terms = 0;
        while self.word("and") {
            terms += 1;
            if terms > MAX_NESTING {
                return Err("too many conditions".into());
            }
            left = Expr::Binary("and", Box::new(left), Box::new(self.not()?));
        }
        Ok(left)
    }

    fn not(&mut self) -> Result<Expr, String> {
        if self.word("not") {
            self.nesting += 1;
            if self.nesting > MAX_NESTING {
                return Err("the expression is nested too deeply".into());
            }
            let inner = self.not()?;
            self.nesting -= 1;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Result<Expr, String> {
        let left = self.sum()?;
        let negated = self.word("not");
        let op = if self.word("like") {
            "like"
        } else if self.word("in") {
            "in"
        } else if negated {
            return Err(self.unexpected("expected like or in"));
        } else if let Some(op) = ["=~", "!=", "<=", ">=", "=", "<", ">"]
            .into_iter()
            .find(|op| self.eat(op))
        {
            if op == "=~" {
                "like"
            } else {
                op
            }
        } else {
            return Ok(left);
        };
        let right = match op {
            "in" => self.list()?,
            _ => self.sum()?,
        };
        let test = Expr::Binary(op, Box::new(left), Box::new(right));
        Ok(if negated {
            Expr::Not(Box::new(test))
        } else {
            test
        })
    }

    fn list(&mut self) -> Result<Expr, String> {
        self.need("[")?;
        let mut all = vec![self.sum()?];
        while self.eat(",") {
            all.push(self.sum()?);
        }
        self.need("]")?;
        Ok(Expr::List(all))
    }

    fn sum(&mut self) -> Result<Expr, String> {
        let mut left = self.product()?;
        let mut terms = 0;
        while let Some(op) = ["+", "-"].into_iter().find(|op| self.eat(op)) {
            terms += 1;
            if terms > MAX_NESTING {
                return Err("too many terms".into());
            }
            left = Expr::Binary(op, Box::new(left), Box::new(self.product()?));
        }
        Ok(left)
    }

    fn product(&mut self) -> Result<Expr, String> {
        let mut left = self.unary()?;
        let mut terms = 0;
        while let Some(op) = ["*", "/", "%", "^"].into_iter().find(|op| self.eat(op)) {
            terms += 1;
            if terms > MAX_NESTING {
                return Err("too many factors".into());
            }
            left = Expr::Binary(op, Box::new(left), Box::new(self.unary()?));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat("-") {
            self.nesting += 1;
            if self.nesting > MAX_NESTING {
                return Err("the expression is nested too deeply".into());
            }
            let inner = self.unary()?;
            self.nesting -= 1;
            return Ok(Expr::Negate(Box::new(inner)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some('(') => {
                self.at += 1;
                let e = self.expr()?;
                self.need(")")?;
                Ok(e)
            }
            Some('[') => self.list(),
            Some(q @ ('"' | '\'')) => {
                self.at += 1;
                Ok(Expr::Str(self.quoted(q)?))
            }
            Some('/') => {
                self.at += 1;
                Ok(Expr::Regex(self.regex()?))
            }
            Some(c) if c.is_ascii_digit() => {
                let end = self
                    .rest()
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
                    .unwrap_or(self.rest().len());
                let token = &self.rest()[..end];
                self.at += end;
                // A period such as 5m, or a field name starting with a digit.
                Ok(token
                    .parse()
                    .map_or_else(|_| Expr::Field(token.to_string()), Expr::Num))
            }
            _ => {
                let quoted = self.peek() == Some('`');
                let name = self.name()?;
                if quoted || !self.eat("(") {
                    return Ok(Expr::Field(name));
                }
                self.call(name)
            }
        }
    }

    fn call(&mut self, name: String) -> Result<Expr, String> {
        let aggregate = AGGREGATES.contains(&name.as_str());
        let mut args = Vec::new();
        if name == "count" && self.eat("*") {
            self.need(")")?;
        } else if !self.eat(")") {
            if aggregate && !self.aggregates {
                return Err(format!("{name} is only allowed in stats"));
            }
            let nested = self.aggregates;
            self.aggregates = nested && !aggregate;
            loop {
                args.push(self.expr()?);
                if !self.eat(",") {
                    break;
                }
            }
            self.aggregates = nested;
            self.need(")")?;
        }
        if aggregate {
            if !self.aggregates {
                return Err(format!("{name} is only allowed in stats"));
            }
            let wanted = match name.as_str() {
                "count" => args.len() <= 1,
                "pct" => args.len() == 2 && matches!(args[1], Expr::Num(_)),
                _ => args.len() == 1,
            };
            if !wanted {
                return Err(format!("wrong arguments for {name}"));
            }
            return Ok(Expr::Aggregate(name, args));
        }
        let Some(&(_, least, most)) = FUNCTIONS.iter().find(|f| f.0 == name) else {
            return Err(format!("unknown function {name}"));
        };
        if !(least..=most).contains(&args.len()) {
            return Err(format!("wrong number of arguments for {name}"));
        }
        Ok(Expr::Call(name, args))
    }

    /// `expr [as name], ...`; without `as` the expression's own text names the column.
    fn columns(&mut self) -> Result<Vec<Column>, String> {
        let mut out = Vec::new();
        loop {
            self.space();
            let start = self.at;
            let expr = self.expr()?;
            let mut name = match &expr {
                Expr::Field(f) => f.clone(),
                _ => self.src[start..self.at].trim().to_string(),
            };
            if self.word("as") {
                name = self.name()?;
            }
            out.push(Column { name, expr });
            if !self.eat(",") {
                return Ok(out);
            }
        }
    }

    fn parse_command(&mut self) -> Result<Command, String> {
        let from = match self.peek() {
            Some('/' | '"' | '\'') => "@message".to_string(),
            _ => self.name()?,
        };
        let source = match self.peek() {
            Some('/') => {
                self.at += 1;
                let regex = self.regex()?;
                if regex.names.is_empty() {
                    return Err("parse needs named groups such as (?<name>...)".into());
                }
                Source::Pattern(regex)
            }
            Some(q @ ('"' | '\'')) => {
                self.at += 1;
                let glob = self.quoted(q)?;
                let parts: Vec<String> = glob.split('*').map(str::to_string).collect();
                if !self.word("as") {
                    return Err(self.unexpected("expected as"));
                }
                let mut names = vec![self.name()?];
                while self.eat(",") {
                    names.push(self.name()?);
                }
                if names.len() != parts.len() - 1 {
                    return Err("parse needs one name for each * in the pattern".into());
                }
                Source::Glob(parts, names)
            }
            _ => return Err(self.unexpected("expected a pattern")),
        };
        Ok(Command::Parse(from, source))
    }

    fn command(&mut self) -> Result<Command, String> {
        self.space();
        if self.word("fields") {
            Ok(Command::Fields(self.columns()?))
        } else if self.word("display") {
            Ok(Command::Display(self.columns()?))
        } else if self.word("filter") {
            Ok(Command::Filter(self.expr()?))
        } else if self.word("stats") {
            self.aggregates = true;
            let values = self.columns()?;
            self.aggregates = false;
            let by = if self.word("by") {
                self.columns()?
            } else {
                Vec::new()
            };
            Ok(Command::Stats(values, by))
        } else if self.word("sort") {
            let mut keys = Vec::new();
            loop {
                let key = self.expr()?;
                let descending = self.word("desc") || !self.word("asc");
                keys.push((key, descending));
                if !self.eat(",") {
                    return Ok(Command::Sort(keys));
                }
            }
        } else if self.word("limit") {
            match self.primary()? {
                Expr::Num(n) if n >= 0.0 && n.fract() == 0.0 => Ok(Command::Limit(n as usize)),
                _ => Err("limit needs a number".into()),
            }
        } else if self.word("parse") {
            self.parse_command()
        } else if self.word("dedup") {
            let mut fields = vec![self.expr()?];
            while self.eat(",") {
                fields.push(self.expr()?);
            }
            Ok(Command::Dedup(fields))
        } else {
            Err(self.unexpected("unknown or unsupported command"))
        }
    }
}

pub fn parse(src: &str) -> Result<Vec<Command>, String> {
    if src.len() > 10_000 {
        return Err("query strings are limited to 10000 characters".into());
    }
    let mut p = Parser {
        src,
        at: 0,
        nesting: 0,
        aggregates: false,
    };
    let mut out = vec![p.command()?];
    while p.eat("|") {
        out.push(p.command()?);
    }
    if p.peek().is_some() {
        return Err(p.unexpected("unexpected input"));
    }
    if out.len() > 100 {
        return Err("too many commands".into());
    }
    Ok(out)
}
