//! DynamoDB expressions over attribute values in their JSON form (`{"S": "x"}`).

use crate::attr::{self, add_numbers, compare, equal, size_of};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;

pub type Item = Map<String, Value>;

/// DynamoDB's documented limits on an expression and on the paths in it.
const MAX_BYTES: usize = 4096;
const MAX_OPERATORS: usize = 300;
const MAX_PATH: usize = 32;
/// Parentheses, `NOT` and functions inside one another; each costs a parser stack frame.
const MAX_NESTING: usize = 100;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Name(String),
    Val(String),
    Sym(&'static str),
}

fn tokens(s: &str) -> Result<Vec<Tok>, String> {
    let cs: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let word = |i: &mut usize| {
        let start = *i;
        while *i < cs.len() && (cs[*i].is_alphanumeric() || cs[*i] == '_' || cs[*i] == '-') {
            *i += 1;
        }
        cs[start..*i].iter().collect::<String>()
    };
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let two: String = cs[i..(i + 2).min(cs.len())].iter().collect();
        if let Some(sym) = ["<>", "<=", ">="].into_iter().find(|s| *s == two) {
            out.push(Tok::Sym(sym));
            i += 2;
            continue;
        }
        if let Some(sym) = ["(", ")", ",", ".", "[", "]", "=", "<", ">", "+", "-"]
            .into_iter()
            .find(|s| s.starts_with(c))
        {
            out.push(Tok::Sym(sym));
            i += 1;
            continue;
        }
        match c {
            ':' => {
                i += 1;
                out.push(Tok::Val(format!(":{}", word(&mut i))));
            }
            '#' => {
                i += 1;
                out.push(Tok::Name(format!("#{}", word(&mut i))));
            }
            c if c.is_alphanumeric() || c == '_' => {
                let start = i;
                while i < cs.len() && (cs[i].is_alphanumeric() || cs[i] == '_') {
                    i += 1;
                }
                out.push(Tok::Ident(cs[start..i].iter().collect()));
            }
            c => return Err(format!("Invalid character '{c}' in expression")),
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Seg {
    Name(String),
    Index(usize),
}

pub type Path = Vec<Seg>;

#[derive(Clone, Debug)]
pub enum Operand {
    Path(Path),
    Value(Value),
    Size(Path),
    IfNotExists(Path, Box<Operand>),
    ListAppend(Box<Operand>, Box<Operand>),
    Plus(Box<Operand>, Box<Operand>),
    Minus(Box<Operand>, Box<Operand>),
}

#[derive(Clone, Debug)]
pub enum Cond {
    Cmp(Operand, &'static str, Operand),
    Between(Operand, Operand, Operand),
    In(Operand, Vec<Operand>),
    Func(String, Vec<Operand>),
    And(Box<Cond>, Box<Cond>),
    Or(Box<Cond>, Box<Cond>),
    Not(Box<Cond>),
}

#[derive(Clone, Debug)]
pub enum Action {
    Set(Path, Operand),
    Remove(Path),
    Add(Path, Operand),
    Delete(Path, Operand),
}

/// Expression attribute names and values, and which of them an expression used.
pub struct Ctx<'a> {
    pub names: Option<&'a Map<String, Value>>,
    pub values: Option<&'a Map<String, Value>>,
}

struct Parser<'a> {
    toks: Vec<Tok>,
    pos: usize,
    nesting: usize,
    operators: usize,
    ctx: &'a Ctx<'a>,
}

const RESERVED: &[&str] = &[
    "and",
    "or",
    "not",
    "between",
    "in",
    "set",
    "remove",
    "add",
    "delete",
    "size",
    "values",
    "value",
    "name",
    "status",
    "data",
    "date",
    "time",
    "timestamp",
    "type",
    "user",
    "count",
    "key",
    "keys",
    "order",
    "comment",
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "level",
    "language",
    "location",
    "region",
    "source",
    "state",
    "table",
    "text",
    "token",
    "group",
    "range",
    "role",
    "path",
    "percent",
    "position",
    "connection",
    "domain",
    "object",
    "owner",
    "partition",
    "password",
    "session",
    "sort",
    "start",
    "end",
    "index",
    "item",
    "items",
    "limit",
    "list",
    "map",
    "number",
    "string",
    "binary",
    "boolean",
    "null",
    "date",
];

impl<'a> Parser<'a> {
    fn new(s: &str, ctx: &'a Ctx<'a>) -> Result<Self, String> {
        if s.len() > MAX_BYTES {
            return Err(format!(
                "Expression size has exceeded the maximum allowed size; expression size: {}",
                s.len()
            ));
        }
        Ok(Parser {
            toks: tokens(s)?,
            pos: 0,
            nesting: 0,
            operators: 0,
            ctx,
        })
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        self.pos += 1;
        t
    }

    fn sym(&mut self, s: &str) -> bool {
        if self.peek()
            == Some(&Tok::Sym(match s {
                "(" => "(",
                ")" => ")",
                "," => ",",
                "." => ".",
                "[" => "[",
                "]" => "]",
                "=" => "=",
                "+" => "+",
                "-" => "-",
                _ => return false,
            }))
        {
            self.pos += 1;
            return true;
        }
        false
    }

    fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.sym(s) {
            Ok(())
        } else {
            Err(format!(
                "Syntax error; expected '{s}' near {:?}",
                self.peek()
            ))
        }
    }

    fn keyword(&mut self, k: &str) -> bool {
        if matches!(self.peek(), Some(Tok::Ident(w)) if w.eq_ignore_ascii_case(k)) {
            self.pos += 1;
            return true;
        }
        false
    }

    fn operator(&mut self) -> Result<(), String> {
        self.operators += 1;
        if self.operators > MAX_OPERATORS {
            return Err(format!(
                "The expression contains too many operators; operator count: {}",
                self.operators
            ));
        }
        Ok(())
    }

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        if self.nesting == MAX_NESTING {
            return Err("The expression is nested too deeply".into());
        }
        self.nesting += 1;
        let out = f(self);
        self.nesting -= 1;
        out
    }

    fn done(&self) -> Result<(), String> {
        match self.peek() {
            None => Ok(()),
            Some(t) => Err(format!("Syntax error; unexpected token {t:?}")),
        }
    }

    fn name(&mut self, t: Tok) -> Result<String, String> {
        match t {
            Tok::Ident(w) => {
                if RESERVED.contains(&w.to_ascii_lowercase().as_str()) {
                    return Err(format!(
                        "Attribute name is a reserved keyword; reserved keyword: {w}"
                    ));
                }
                Ok(w)
            }
            Tok::Name(n) => self
                .ctx
                .names
                .and_then(|m| m.get(&n))
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    format!(
                        "An expression attribute name used in the document path is not defined; attribute name: {n}"
                    )
                }),
            t => Err(format!("Syntax error; expected an attribute name near {t:?}")),
        }
    }

    fn path_from(&mut self, first: Tok) -> Result<Path, String> {
        let mut p = vec![Seg::Name(self.name(first)?)];
        loop {
            if p.len() > MAX_PATH {
                return Err("Nesting Levels have exceeded supported limits".into());
            }
            if self.sym(".") {
                let t = self.next().ok_or("Syntax error; path ends with '.'")?;
                p.push(Seg::Name(self.name(t)?));
            } else if self.sym("[") {
                let n = match self.next() {
                    Some(Tok::Ident(d)) => d.parse::<usize>().map_err(|_| "Invalid list index")?,
                    _ => return Err("Invalid list index".into()),
                };
                self.expect("]")?;
                p.push(Seg::Index(n));
            } else {
                return Ok(p);
            }
        }
    }

    fn path(&mut self) -> Result<Path, String> {
        let t = self.next().ok_or("Syntax error; expected a path")?;
        self.path_from(t)
    }

    fn value(&self, v: &str) -> Result<Value, String> {
        self.ctx
            .values
            .and_then(|m| m.get(v))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "An expression attribute value used in expression is not defined; attribute value: {v}"
                )
            })
    }

    fn operand(&mut self) -> Result<Operand, String> {
        let left = self.term()?;
        if self.sym("+") {
            self.operator()?;
            return Ok(Operand::Plus(Box::new(left), Box::new(self.term()?)));
        }
        if self.sym("-") {
            self.operator()?;
            return Ok(Operand::Minus(Box::new(left), Box::new(self.term()?)));
        }
        Ok(left)
    }

    fn term(&mut self) -> Result<Operand, String> {
        match self.next() {
            Some(Tok::Val(v)) => Ok(Operand::Value(self.value(&v)?)),
            Some(Tok::Ident(f)) if self.peek() == Some(&Tok::Sym("(")) => {
                self.pos += 1;
                self.operator()?;
                let out = match f.as_str() {
                    "size" => Operand::Size(self.path()?),
                    "if_not_exists" => {
                        let p = self.path()?;
                        self.expect(",")?;
                        Operand::IfNotExists(p, Box::new(self.nested(Self::operand)?))
                    }
                    "list_append" => {
                        let a = self.nested(Self::operand)?;
                        self.expect(",")?;
                        Operand::ListAppend(Box::new(a), Box::new(self.nested(Self::operand)?))
                    }
                    f => return Err(format!("Invalid function name; function: {f}")),
                };
                self.expect(")")?;
                Ok(out)
            }
            Some(t) => Ok(Operand::Path(self.path_from(t)?)),
            None => Err("Syntax error; expected an operand".into()),
        }
    }

    fn cond(&mut self) -> Result<Cond, String> {
        let mut terms = vec![self.and()?];
        while self.keyword("OR") {
            self.operator()?;
            terms.push(self.and()?);
        }
        Ok(balanced(terms, Cond::Or))
    }

    fn and(&mut self) -> Result<Cond, String> {
        let mut terms = vec![self.not()?];
        while self.keyword("AND") {
            self.operator()?;
            terms.push(self.not()?);
        }
        Ok(balanced(terms, Cond::And))
    }

    fn not(&mut self) -> Result<Cond, String> {
        if self.keyword("NOT") {
            self.operator()?;
            return Ok(Cond::Not(Box::new(self.nested(Self::not)?)));
        }
        self.atom()
    }

    fn atom(&mut self) -> Result<Cond, String> {
        if self.sym("(") {
            let c = self.nested(Self::cond)?;
            self.expect(")")?;
            return Ok(c);
        }
        if let (Some(Tok::Ident(f)), Some(Tok::Sym("("))) = (
            self.toks.get(self.pos).cloned(),
            self.toks.get(self.pos + 1),
        ) {
            if matches!(
                f.as_str(),
                "attribute_exists"
                    | "attribute_not_exists"
                    | "attribute_type"
                    | "begins_with"
                    | "contains"
            ) {
                self.pos += 2;
                self.operator()?;
                let mut args = vec![self.operand()?];
                while self.sym(",") {
                    args.push(self.operand()?);
                }
                self.expect(")")?;
                return Ok(Cond::Func(f, args));
            }
        }
        let left = self.operand()?;
        self.operator()?;
        if self.keyword("BETWEEN") {
            let lo = self.operand()?;
            if !self.keyword("AND") {
                return Err("Syntax error; BETWEEN needs AND".into());
            }
            return Ok(Cond::Between(left, lo, self.operand()?));
        }
        if self.keyword("IN") {
            self.expect("(")?;
            let mut list = vec![self.operand()?];
            while self.sym(",") {
                list.push(self.operand()?);
            }
            self.expect(")")?;
            return Ok(Cond::In(left, list));
        }
        let op = match self.next() {
            Some(Tok::Sym(s)) if ["=", "<>", "<", "<=", ">", ">="].contains(&s) => s,
            t => return Err(format!("Syntax error; expected a comparator near {t:?}")),
        };
        Ok(Cond::Cmp(left, op, self.operand()?))
    }
}

/// Joins an `AND` or `OR` chain into a tree of logarithmic height, keeping the order, so that a
/// long chain can be evaluated and dropped without deep recursion.
fn balanced(mut terms: Vec<Cond>, join: fn(Box<Cond>, Box<Cond>) -> Cond) -> Cond {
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

pub fn condition(s: &str, ctx: &Ctx) -> Result<Cond, String> {
    let mut p = Parser::new(s, ctx)?;
    let c = p.cond()?;
    p.done()?;
    Ok(c)
}

pub fn projection(s: &str, ctx: &Ctx) -> Result<Vec<Path>, String> {
    let mut p = Parser::new(s, ctx)?;
    let mut out = vec![p.path()?];
    while p.sym(",") {
        out.push(p.path()?);
    }
    p.done()?;
    Ok(out)
}

pub fn update(s: &str, ctx: &Ctx) -> Result<Vec<Action>, String> {
    let mut p = Parser::new(s, ctx)?;
    let mut out = Vec::new();
    let mut seen = Vec::new();
    while p.peek().is_some() {
        let clause = match p.next() {
            Some(Tok::Ident(w)) => w.to_ascii_uppercase(),
            t => {
                return Err(format!(
                    "Syntax error; expected SET, REMOVE, ADD or DELETE near {t:?}"
                ))
            }
        };
        if seen.contains(&clause) {
            return Err(format!(
                "The \"{clause}\" section can only be used once in an update expression"
            ));
        }
        seen.push(clause.clone());
        loop {
            let path = p.path()?;
            let a = match clause.as_str() {
                "SET" => {
                    p.expect("=")?;
                    Action::Set(path, p.operand()?)
                }
                "REMOVE" => Action::Remove(path),
                "ADD" => Action::Add(path, p.term()?),
                "DELETE" => Action::Delete(path, p.term()?),
                c => return Err(format!("Syntax error; unknown clause {c}")),
            };
            out.push(a);
            if !p.sym(",") {
                break;
            }
        }
    }
    if out.is_empty() {
        return Err("Invalid UpdateExpression: The expression can not be empty;".into());
    }
    let mut paths: Vec<&Path> = Vec::new();
    for a in &out {
        let p = match a {
            Action::Set(p, _) | Action::Remove(p) | Action::Add(p, _) | Action::Delete(p, _) => p,
        };
        if paths.iter().any(|q| overlaps(q, p)) {
            return Err(format!(
                "Invalid UpdateExpression: Two document paths overlap with each other; must remove or rewrite one of these paths; path one: [{}], path two: [{}]",
                show(paths.iter().find(|q| overlaps(q, p)).copied().unwrap_or(p)),
                show(p)
            ));
        }
        paths.push(p);
    }
    Ok(out)
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| x == y)
}

fn show(p: &Path) -> String {
    p.iter()
        .map(|s| match s {
            Seg::Name(n) => n.clone(),
            Seg::Index(i) => format!("[{i}]"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn first_name(p: &Path) -> &str {
    match p.first() {
        Some(Seg::Name(n)) => n,
        _ => "",
    }
}

pub fn get<'v>(item: &'v Item, path: &Path) -> Option<&'v Value> {
    let mut cur: Option<&Value> = None;
    for (i, seg) in path.iter().enumerate() {
        cur = match (i, seg, cur) {
            (0, Seg::Name(n), _) => item.get(n),
            (_, Seg::Name(n), Some(v)) => v.get("M").and_then(|m| m.get(n)),
            (_, Seg::Index(k), Some(v)) => v.get("L").and_then(|l| l.get(*k)),
            _ => None,
        };
        cur?;
    }
    cur
}

fn eval(item: &Item, o: &Operand) -> Result<Option<Value>, String> {
    Ok(match o {
        Operand::Path(p) => get(item, p).cloned(),
        Operand::Value(v) => Some(v.clone()),
        Operand::Size(p) => match get(item, p) {
            Some(v) => {
                Some(json!({"N": size_of(v).ok_or("Invalid operand type for size")?.to_string()}))
            }
            None => None,
        },
        Operand::IfNotExists(p, d) => match get(item, p) {
            Some(v) => Some(v.clone()),
            None => eval(item, d)?,
        },
        Operand::ListAppend(a, b) => {
            let (a, b) = (eval(item, a)?, eval(item, b)?);
            let la = a
                .as_ref()
                .and_then(|v| v.get("L"))
                .and_then(Value::as_array);
            let lb = b
                .as_ref()
                .and_then(|v| v.get("L"))
                .and_then(Value::as_array);
            match (la, lb) {
                (Some(x), Some(y)) => Some(json!({"L": x.iter().chain(y).cloned().collect::<Vec<_>>()})),
                _ => return Err("Invalid UpdateExpression: Incorrect operand type for operator or function; operator or function: list_append".into()),
            }
        }
        Operand::Plus(a, b) | Operand::Minus(a, b) => {
            let (x, y) = (eval(item, a)?, eval(item, b)?);
            let n = |v: &Option<Value>| {
                v.as_ref()
                    .and_then(|v| v.get("N"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            };
            let (Some(x), Some(y)) = (n(&x), n(&y)) else {
                return Err(
                    "An operand in the update expression has an incorrect data type".into(),
                );
            };
            let y = if matches!(o, Operand::Minus(..)) {
                match y.strip_prefix('-') {
                    Some(p) => p.to_string(),
                    None => format!("-{y}"),
                }
            } else {
                y
            };
            Some(json!({"N": add_numbers(&x, &y)?}))
        }
    })
}

pub fn check(item: &Item, c: &Cond) -> Result<bool, String> {
    Ok(match c {
        Cond::And(a, b) => check(item, a)? && check(item, b)?,
        Cond::Or(a, b) => check(item, a)? || check(item, b)?,
        Cond::Not(a) => !check(item, a)?,
        Cond::Cmp(a, op, b) => {
            let (Some(x), Some(y)) = (eval(item, a)?, eval(item, b)?) else {
                return Ok(*op == "<>" && (eval(item, a)?.is_some() != eval(item, b)?.is_some()));
            };
            match *op {
                "=" => equal(&x, &y),
                "<>" => !equal(&x, &y),
                op => match compare(&x, &y) {
                    Some(o) => match op {
                        "<" => o == Ordering::Less,
                        "<=" => o != Ordering::Greater,
                        ">" => o == Ordering::Greater,
                        _ => o != Ordering::Less,
                    },
                    None => false,
                },
            }
        }
        Cond::Between(a, lo, hi) => match (eval(item, a)?, eval(item, lo)?, eval(item, hi)?) {
            (Some(x), Some(l), Some(h)) => {
                if compare(&l, &h) == Some(Ordering::Greater) {
                    return Err("Invalid ConditionExpression: The BETWEEN operator requires upper bound to be greater than or equal to lower bound".into());
                }
                compare(&x, &l).is_some_and(|o| o != Ordering::Less)
                    && compare(&x, &h).is_some_and(|o| o != Ordering::Greater)
            }
            _ => false,
        },
        Cond::In(a, list) => match eval(item, a)? {
            Some(x) => {
                let mut hit = false;
                for o in list {
                    if eval(item, o)?.is_some_and(|y| equal(&x, &y)) {
                        hit = true;
                    }
                }
                hit
            }
            None => false,
        },
        Cond::Func(f, args) => {
            let path = |i: usize| {
                match args.get(i) {
                Some(Operand::Path(p)) => Ok(p),
                _ => Err(format!("Invalid ConditionExpression: Incorrect operand type for operator or function; operator or function: {f}")),
            }
            };
            match f.as_str() {
                "attribute_exists" => get(item, path(0)?).is_some(),
                "attribute_not_exists" => get(item, path(0)?).is_none(),
                "attribute_type" => {
                    let t = args.get(1).map(|o| eval(item, o)).transpose()?.flatten();
                    let t = t
                        .as_ref()
                        .and_then(|v| v.get("S"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !["S", "SS", "N", "NS", "B", "BS", "BOOL", "NULL", "L", "M"].contains(&t) {
                        return Err(format!("Invalid ConditionExpression: Invalid attribute type name found; type: {t}, valid types: {{B,NULL,SS,BOOL,L,BS,N,NS,S,M}}"));
                    }
                    get(item, path(0)?).is_some_and(|v| attr::type_of(v) == t)
                }
                "begins_with" => {
                    let (x, y) = (
                        eval(item, &args[0])?,
                        args.get(1).map(|o| eval(item, o)).transpose()?.flatten(),
                    );
                    match (x.as_ref().map(attr::scalar), y.as_ref().map(attr::scalar)) {
                        (Some(Some(attr::Scalar::S(a))), Some(Some(attr::Scalar::S(b)))) => {
                            a.starts_with(&b)
                        }
                        (Some(Some(attr::Scalar::B(a))), Some(Some(attr::Scalar::B(b)))) => {
                            a.starts_with(&b)
                        }
                        _ => false,
                    }
                }
                "contains" => {
                    let (Some(x), Some(y)) = (
                        eval(item, &args[0])?,
                        args.get(1).map(|o| eval(item, o)).transpose()?.flatten(),
                    ) else {
                        return Ok(false);
                    };
                    attr::contains(&x, &y)
                }
                f => return Err(format!("Invalid function name; function: {f}")),
            }
        }
    })
}

fn slot<'v>(item: &'v mut Item, path: &[Seg]) -> Result<Option<&'v mut Value>, String> {
    let (first, rest) = match path.split_first() {
        Some((Seg::Name(n), rest)) => (n, rest),
        _ => return Err("Invalid document path".into()),
    };
    let mut cur = match item.get_mut(first) {
        Some(v) => v,
        None => return Ok(None),
    };
    for seg in rest {
        cur = match seg {
            Seg::Name(n) => match cur.get_mut("M").and_then(|m| m.get_mut(n)) {
                Some(v) => v,
                None => return Ok(None),
            },
            Seg::Index(i) => match cur.get_mut("L").and_then(|l| l.get_mut(*i)) {
                Some(v) => v,
                None => return Ok(None),
            },
        };
    }
    Ok(Some(cur))
}

fn put(item: &mut Item, path: &Path, v: Value) -> Result<(), String> {
    let invalid =
        || "The document path provided in the update expression is invalid for update".to_string();
    match path.split_last() {
        Some((Seg::Name(n), [])) => {
            item.insert(n.clone(), v);
            Ok(())
        }
        Some((last, parent)) => {
            let p = slot(item, parent)?.ok_or_else(invalid)?;
            match last {
                Seg::Name(n) => {
                    p.get_mut("M")
                        .and_then(Value::as_object_mut)
                        .ok_or_else(invalid)?
                        .insert(n.clone(), v);
                }
                Seg::Index(i) => {
                    let l = p
                        .get_mut("L")
                        .and_then(Value::as_array_mut)
                        .ok_or_else(invalid)?;
                    if *i < l.len() {
                        l[*i] = v;
                    } else {
                        l.push(v);
                    }
                }
            }
            Ok(())
        }
        None => Err(invalid()),
    }
}

fn remove(item: &mut Item, path: &Path) -> Result<(), String> {
    match path.split_last() {
        Some((Seg::Name(n), [])) => {
            item.remove(n);
        }
        Some((last, parent)) => {
            if let Some(p) = slot(item, parent)? {
                match last {
                    Seg::Name(n) => {
                        if let Some(m) = p.get_mut("M").and_then(Value::as_object_mut) {
                            m.remove(n);
                        }
                    }
                    Seg::Index(i) => {
                        if let Some(l) = p.get_mut("L").and_then(Value::as_array_mut) {
                            if *i < l.len() {
                                l.remove(*i);
                            }
                        }
                    }
                }
            }
        }
        None => {}
    }
    Ok(())
}

/// Applies update actions; every operand is evaluated against the item as it was before.
pub fn apply(item: &Item, actions: &[Action]) -> Result<Item, String> {
    let mut out = item.clone();
    let mut removes: Vec<&Path> = Vec::new();
    for a in actions {
        match a {
            Action::Set(p, o) => {
                let v = eval(item, o)?.ok_or_else(|| {
                    "The provided expression refers to an attribute that does not exist in the item".to_string()
                })?;
                put(&mut out, p, v)?;
            }
            Action::Remove(p) => removes.push(p),
            Action::Add(p, o) => {
                let v = eval(item, o)?.ok_or("Invalid UpdateExpression: ADD needs a value")?;
                let cur = get(item, p).cloned();
                let next = match (cur, attr::type_of(&v)) {
                    (None, "N" | "SS" | "NS" | "BS") => v,
                    (Some(c), "N") if attr::type_of(&c) == "N" => json!({"N": add_numbers(
                        c["N"].as_str().unwrap_or("0"), v["N"].as_str().unwrap_or("0"))?}),
                    (Some(c), t) if attr::type_of(&c) == t && t.ends_with('S') => attr::set_union(&c, &v),
                    _ => return Err("Invalid UpdateExpression: Incorrect operand type for operator or function; operator: ADD".into()),
                };
                put(&mut out, p, next)?;
            }
            Action::Delete(p, o) => {
                let v = eval(item, o)?.ok_or("Invalid UpdateExpression: DELETE needs a value")?;
                if !attr::type_of(&v).ends_with('S') || attr::type_of(&v).len() != 2 {
                    return Err("Invalid UpdateExpression: Incorrect operand type for operator or function; operator: DELETE".into());
                }
                if let Some(c) = get(item, p) {
                    if attr::type_of(c) != attr::type_of(&v) {
                        return Err(
                            "An operand in the update expression has an incorrect data type".into(),
                        );
                    }
                    match attr::set_minus(c, &v) {
                        Some(n) => put(&mut out, p, n)?,
                        None => remove(&mut out, p)?,
                    }
                }
            }
        }
    }
    removes.sort_by(|a, b| b.cmp(a));
    for p in removes {
        remove(&mut out, p)?;
    }
    Ok(out)
}

impl PartialOrd for Seg {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Seg {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Seg::Index(a), Seg::Index(b)) => a.cmp(b),
            (Seg::Name(a), Seg::Name(b)) => a.cmp(b),
            (Seg::Name(_), Seg::Index(_)) => Ordering::Less,
            (Seg::Index(_), Seg::Name(_)) => Ordering::Greater,
        }
    }
}

impl Eq for Seg {}

/// The parts of an item that the paths name.
pub fn project(item: &Item, paths: &[Path]) -> Item {
    let mut out = Item::new();
    for p in paths {
        let Some(v) = get(item, p) else { continue };
        let mut built = v.clone();
        for (i, seg) in p.iter().enumerate().skip(1).rev() {
            built = match seg {
                Seg::Name(n) => json!({"M": {n.clone(): built}}),
                Seg::Index(_) => json!({"L": [built]}),
            };
            let _ = i;
        }
        let top = first_name(p).to_string();
        match out.remove(&top) {
            Some(existing) => {
                out.insert(top, merge(existing, built));
            }
            None => {
                out.insert(top, built);
            }
        }
    }
    out
}

fn merge(a: Value, b: Value) -> Value {
    match (a, b) {
        (Value::Object(mut x), Value::Object(y)) => {
            if let (Some(Value::Object(mx)), Some(Value::Object(my))) =
                (x.get("M").cloned(), y.get("M").cloned())
            {
                let mut m = mx;
                for (k, v) in my {
                    let merged = match m.remove(&k) {
                        Some(e) => merge(e, v),
                        None => v,
                    };
                    m.insert(k, merged);
                }
                x.insert("M".into(), Value::Object(m));
                return Value::Object(x);
            }
            if let (Some(Value::Array(lx)), Some(Value::Array(ly))) =
                (x.get("L").cloned(), y.get("L").cloned())
            {
                x.insert("L".into(), Value::Array(lx.into_iter().chain(ly).collect()));
                return Value::Object(x);
            }
            Value::Object(y)
        }
        (_, b) => b,
    }
}

pub fn set_paths(actions: &[Action]) -> Vec<&Path> {
    actions
        .iter()
        .map(|a| match a {
            Action::Set(p, _) | Action::Remove(p) | Action::Add(p, _) | Action::Delete(p, _) => p,
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    use super::*;

    fn parse(s: &str) -> Result<Cond, String> {
        let values = json!({":v": {"S": "1"}});
        condition(
            s,
            &Ctx {
                names: None,
                values: values.as_object(),
            },
        )
    }

    #[test]
    fn deep_and_long_expressions_are_refused() {
        for s in [
            format!("{}a = :v{}", "(".repeat(30_000), ")".repeat(30_000)),
            format!("{}a = :v", "NOT ".repeat(30_000)),
            format!("{}a = :v{}", "(".repeat(200), ")".repeat(200)),
            format!("{}a = :v", "NOT ".repeat(400)),
            format!("a{} = :v", ".b".repeat(33)),
        ] {
            assert!(parse(&s).is_err(), "{}", &s[..40.min(s.len())]);
        }
        let deepest = format!("{}a = :v{}", "(".repeat(100), ")".repeat(100));
        assert!(parse(&deepest).is_ok());
        let chain = vec!["a = :v"; 150].join(" AND ");
        let item = json!({"a": {"S": "1"}});
        assert!(check(item.as_object().unwrap(), &parse(&chain).unwrap()).unwrap());
    }

    #[test]
    fn items_nest_at_most_32_levels() {
        let nest = |n: usize| (1..n).fold(json!({"S": "x"}), |v, _| json!({"L": [v]}));
        assert!(attr::validate(&nest(32)).is_ok());
        assert!(attr::validate(&nest(33)).is_err());
    }
}
