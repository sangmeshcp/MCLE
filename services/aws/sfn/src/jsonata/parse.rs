//! Tokens, the Pratt parser and the path rewriting that JSONata's grammar implies.

use super::regex::Regex;
use super::Error;
use std::rc::Rc;

/// Longest expression accepted, in bytes.
pub const MAX_SOURCE: usize = 65_536;
/// Most syntax nodes in one expression; also bounds how deep the tree can be.
const MAX_NODES: usize = 20_000;
/// Deepest nesting of brackets and prefix operators.
const MAX_NESTING: usize = 200;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Name(String),
    /// A backquoted name, never a keyword.
    Quoted(String),
    Var(String),
    Str(String),
    Num(f64),
    Regex(String, String),
    Op(&'static str),
    End,
}

impl Tok {
    fn text(&self) -> String {
        match self {
            Tok::Name(s) | Tok::Quoted(s) | Tok::Str(s) => s.clone(),
            Tok::Var(s) => format!("${s}"),
            Tok::Num(n) => n.to_string(),
            Tok::Regex(p, _) => format!("/{p}/"),
            Tok::Op(o) => (*o).to_string(),
            Tok::End => "(end)".into(),
        }
    }
}

const OPERATORS: [&str; 34] = [
    "..", ":=", "!=", "<=", ">=", "**", "~>", "?:", "??", ".", "[", "]", "{", "}", "(", ")", ",",
    "@", "#", ";", ":", "?", "+", "-", "*", "/", "%", "|", "=", "<", ">", "^", "&", "!",
];

struct Lexer<'a> {
    src: &'a str,
    at: usize,
}

impl Lexer<'_> {
    fn rest(&self) -> &str {
        &self.src[self.at..]
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.rest().chars().next()?;
        self.at += c.len_utf8();
        Some(c)
    }

    /// `prefix` says a value is expected, where `/` starts a regular expression.
    fn next(&mut self, prefix: bool) -> Result<Tok, Error> {
        loop {
            let r = self.rest();
            if let Some(c) = r.chars().next().filter(|c| c.is_whitespace()) {
                self.at += c.len_utf8();
            } else if let Some(body) = r.strip_prefix("/*") {
                let end = body
                    .find("*/")
                    .ok_or_else(|| Error::new("S0106", "comment has no closing tag"))?;
                self.at += end + 4;
            } else {
                break;
            }
        }
        let Some(c) = self.rest().chars().next() else {
            return Ok(Tok::End);
        };
        if c == '/' && prefix {
            self.at += 1;
            return self.regex();
        }
        if c == '"' || c == '\'' {
            self.at += 1;
            return self.string(c);
        }
        if c.is_ascii_digit() {
            return self.number();
        }
        if c == '`' {
            self.at += 1;
            let end = self
                .rest()
                .find('`')
                .ok_or_else(|| Error::new("S0105", "quoted name has no closing backquote"))?;
            let name = self.rest()[..end].to_string();
            self.at += end + 1;
            return Ok(Tok::Quoted(name));
        }
        if let Some(op) = OPERATORS.iter().find(|o| self.rest().starts_with(**o)) {
            if *op == "!" {
                return Err(Error::new("S0204", "unknown operator !"));
            }
            self.at += op.len();
            return Ok(Tok::Op(op));
        }
        if self.rest().starts_with('~') {
            return Err(Error::new("S0204", "unknown operator ~"));
        }
        let start = self.at;
        while let Some(c) = self.rest().chars().next() {
            let ends = c.is_whitespace()
                || OPERATORS.iter().any(|o| o.chars().eq([c]))
                || ["!=", "~>", "?:", "??"]
                    .iter()
                    .any(|o| self.rest().starts_with(o));
            if ends && self.at > start {
                break;
            }
            self.at += c.len_utf8();
        }
        let word = &self.src[start..self.at];
        Ok(match word.strip_prefix('$') {
            Some(v) => Tok::Var(v.to_string()),
            None => Tok::Name(word.to_string()),
        })
    }

    fn string(&mut self, quote: char) -> Result<Tok, Error> {
        let mut out = String::new();
        let unterminated = || Error::new("S0101", "string literal has no closing quote");
        loop {
            match self.bump().ok_or_else(unterminated)? {
                c if c == quote => return Ok(Tok::Str(out)),
                '\\' => match self.bump().ok_or_else(unterminated)? {
                    'u' => {
                        let mut unit = self.hex()?;
                        // A surrogate pair is written as two escapes.
                        if (0xd800..0xdc00).contains(&unit) && self.rest().starts_with("\\u") {
                            self.at += 2;
                            let low = self.hex()?;
                            unit = 0x10000
                                + ((unit - 0xd800) << 10)
                                + (low.wrapping_sub(0xdc00) & 0x3ff);
                        }
                        out.push(char::from_u32(unit).unwrap_or('\u{fffd}'));
                    }
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    c @ ('"' | '\\' | '/') => out.push(c),
                    c => {
                        return Err(Error::new("S0103", format!("unsupported escape \\{c}")));
                    }
                },
                c => out.push(c),
            }
        }
    }

    fn hex(&mut self) -> Result<u32, Error> {
        let digits = self.rest().get(..4).unwrap_or_default();
        let n = u32::from_str_radix(digits, 16)
            .ok()
            .filter(|_| digits.len() == 4)
            .ok_or_else(|| Error::new("S0104", "\\u must be followed by 4 hex digits"))?;
        self.at += 4;
        Ok(n)
    }

    fn number(&mut self) -> Result<Tok, Error> {
        let b = self.rest().as_bytes();
        let digits = |mut i: usize| {
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            i
        };
        let mut i = if b[0] == b'0' { 1 } else { digits(0) };
        if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i = digits(i + 1);
        }
        if matches!(b.get(i), Some(b'e' | b'E')) {
            let j = i + 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
            if b.get(j).is_some_and(u8::is_ascii_digit) {
                i = digits(j);
            }
        }
        let text = &self.rest()[..i];
        let n: f64 = text
            .parse()
            .ok()
            .filter(|n: &f64| n.is_finite())
            .ok_or_else(|| Error::new("S0102", format!("number out of range: {text}")))?;
        self.at += i;
        Ok(Tok::Num(n))
    }

    fn regex(&mut self) -> Result<Tok, Error> {
        let (mut depth, mut escaped, start) = (0i32, false, self.at);
        while let Some(c) = self.bump() {
            if escaped {
                escaped = false;
                continue;
            }
            match c {
                '\\' => escaped = true,
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                '/' if depth == 0 => {
                    let pattern = self.src[start..self.at - 1].to_string();
                    if pattern.is_empty() {
                        return Err(Error::new("S0301", "empty regular expression"));
                    }
                    let n = self
                        .rest()
                        .find(|c| c != 'i' && c != 'm')
                        .unwrap_or(self.rest().len());
                    let flags = self.rest()[..n].to_string();
                    self.at += n;
                    return Ok(Tok::Regex(pattern, flags));
                }
                _ => {}
            }
        }
        Err(Error::new("S0302", "regular expression has no closing /"))
    }
}

#[derive(Debug)]
pub struct Node {
    pub kind: Kind,
    /// `[...]` filters applied to the node's result.
    pub predicates: Vec<Node>,
    /// `{key: value}` grouping of the node's result.
    pub group: Option<Vec<(Node, Node)>>,
    pub keep_array: bool,
}

#[derive(Debug)]
pub enum Stage {
    Filter(Node),
    Index(String),
}

#[derive(Debug)]
pub struct Step {
    pub expr: Node,
    pub stages: Vec<Stage>,
    /// `@$name`.
    pub focus: Option<String>,
    /// `#$name` before any filter.
    pub index: Option<String>,
}

#[derive(Debug)]
pub struct SortTerm {
    pub descending: bool,
    pub expr: Node,
}

#[derive(Debug)]
pub enum Param {
    Given(Node),
    /// `?` of a partial application.
    Hole,
}

#[derive(Debug)]
pub struct Lambda {
    pub params: Vec<String>,
    pub signature: Option<String>,
    pub body: Node,
}

#[derive(Debug)]
pub enum Kind {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Regex(Rc<Regex>),
    /// A field name, always inside a path.
    Name(String),
    /// `$name`; the empty name is the context.
    Var(String),
    Wildcard,
    Descendant,
    Parent,
    Path {
        steps: Vec<Step>,
        keep_singleton: bool,
    },
    /// A `^( )` step of a path.
    Sort(Vec<SortTerm>),
    Neg(Box<Node>),
    Array {
        items: Vec<Node>,
        cons: bool,
    },
    Object(Vec<(Node, Node)>),
    Block(Vec<Node>),
    Binary(&'static str, Box<Node>, Box<Node>),
    Range(Box<Node>, Box<Node>),
    Cond(Box<Node>, Box<Node>, Option<Box<Node>>),
    Bind(String, Box<Node>),
    Call(Box<Node>, Vec<Param>),
    Lambda(Rc<Lambda>),
    Apply(Box<Node>, Box<Node>),
    Transform {
        pattern: Rc<Node>,
        update: Rc<Node>,
        delete: Option<Rc<Node>>,
    },
}

impl Node {
    fn new(kind: Kind) -> Node {
        Node {
            kind,
            predicates: Vec::new(),
            group: None,
            keep_array: false,
        }
    }

    /// The direct sub-expressions.
    pub fn children(&self) -> Vec<&Node> {
        let mut out: Vec<&Node> = self.predicates.iter().collect();
        for (k, v) in self.group.iter().flatten() {
            out.extend([k, v]);
        }
        match &self.kind {
            Kind::Path { steps, .. } => {
                for s in steps {
                    out.push(&s.expr);
                    out.extend(s.stages.iter().filter_map(|s| match s {
                        Stage::Filter(n) => Some(n),
                        Stage::Index(_) => None,
                    }));
                }
            }
            Kind::Sort(t) => out.extend(t.iter().map(|t| &t.expr)),
            Kind::Neg(a) | Kind::Bind(_, a) => out.push(a),
            Kind::Array { items, .. } | Kind::Block(items) => out.extend(items),
            Kind::Object(pairs) => out.extend(pairs.iter().flat_map(|(k, v)| [k, v])),
            Kind::Binary(_, a, b) | Kind::Range(a, b) | Kind::Apply(a, b) => {
                out.extend([&**a, &**b]);
            }
            Kind::Cond(a, b, c) => {
                out.extend([&**a, &**b]);
                out.extend(c.as_deref());
            }
            Kind::Call(f, args) => {
                out.push(f);
                out.extend(args.iter().filter_map(|p| match p {
                    Param::Given(n) => Some(n),
                    Param::Hole => None,
                }));
            }
            Kind::Lambda(l) => out.push(&l.body),
            Kind::Transform {
                pattern,
                update,
                delete,
            } => {
                out.extend([&**pattern, &**update]);
                out.extend(delete.as_deref());
            }
            _ => {}
        }
        out
    }
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    tok: Tok,
    nodes: usize,
    depth: usize,
}

fn power(t: &Tok) -> u8 {
    let Tok::Op(o) = t else {
        return match t {
            Tok::Name(n) if n == "and" => 30,
            Tok::Name(n) if n == "or" => 25,
            Tok::Name(n) if n == "in" => 40,
            _ => 0,
        };
    };
    match *o {
        "[" | "(" | "@" | "#" => 80,
        "." => 75,
        "{" => 70,
        "*" | "/" | "%" | "**" => 60,
        "+" | "-" | "&" => 50,
        "=" | "<" | ">" | "^" | "!=" | "<=" | ">=" | "~>" | "?:" | "??" => 40,
        "?" => 20,
        ":=" => 10,
        _ => 0,
    }
}

impl Parser<'_> {
    fn advance(&mut self, prefix: bool) -> Result<Tok, Error> {
        let next = self.lexer.next(prefix)?;
        Ok(std::mem::replace(&mut self.tok, next))
    }

    fn at(&self, op: &str) -> bool {
        matches!(&self.tok, Tok::Op(o) if *o == op)
    }

    /// Consumes `op`; `prefix` describes what may follow it.
    fn expect(&mut self, op: &str, prefix: bool) -> Result<(), Error> {
        if !self.at(op) {
            let code = if self.tok == Tok::End {
                "S0203"
            } else {
                "S0202"
            };
            return Err(Error::new(
                code,
                format!("expected {op}, got {}", self.tok.text()),
            ));
        }
        self.advance(prefix)?;
        Ok(())
    }

    fn node(&mut self, kind: Kind) -> Result<Node, Error> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err(Error::new("U1001", "the expression is too complex"));
        }
        Ok(Node::new(kind))
    }

    fn expression(&mut self, rbp: u8) -> Result<Node, Error> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(Error::new("U1001", "the expression is nested too deeply"));
        }
        // After a prefix operator another value follows; after a value, an operator.
        let opens = matches!(self.tok, Tok::Op("-" | "(" | "[" | "{" | "|"));
        let t = self.advance(opens)?;
        let mut left = self.prefix(t)?;
        while rbp < power(&self.tok) {
            let t = self.advance(true)?;
            left = self.infix(left, t)?;
        }
        self.depth -= 1;
        Ok(left)
    }

    fn name_step(&mut self, name: String) -> Result<Node, Error> {
        let step = self.node(Kind::Name(name))?;
        self.path(vec![Step::of(step)])
    }

    fn path(&mut self, steps: Vec<Step>) -> Result<Node, Error> {
        self.node(Kind::Path {
            steps,
            keep_singleton: false,
        })
    }

    fn prefix(&mut self, t: Tok) -> Result<Node, Error> {
        match t {
            Tok::Str(s) => self.node(Kind::Str(s)),
            Tok::Num(n) => self.node(Kind::Num(n)),
            Tok::Var(v) => self.node(Kind::Var(v)),
            Tok::Regex(p, f) => {
                let r = Regex::new(&p, &f)?;
                self.node(Kind::Regex(Rc::new(r)))
            }
            Tok::Quoted(n) => self.name_step(n),
            Tok::Name(n) => match n.as_str() {
                "true" => self.node(Kind::Bool(true)),
                "false" => self.node(Kind::Bool(false)),
                "null" => self.node(Kind::Null),
                _ => self.name_step(n),
            },
            Tok::Op("-") => {
                let inner = self.expression(70)?;
                match inner.kind {
                    Kind::Num(n) if inner.predicates.is_empty() => self.node(Kind::Num(-n)),
                    _ => self.node(Kind::Neg(Box::new(inner))),
                }
            }
            Tok::Op("*") => {
                let n = self.node(Kind::Wildcard)?;
                self.path(vec![Step::of(n)])
            }
            Tok::Op("**") => {
                let n = self.node(Kind::Descendant)?;
                self.path(vec![Step::of(n)])
            }
            Tok::Op("%") => {
                let n = self.node(Kind::Parent)?;
                self.path(vec![Step::of(n)])
            }
            Tok::Op("(") => {
                let mut items = Vec::new();
                while !self.at(")") {
                    items.push(self.expression(0)?);
                    if !self.at(";") {
                        break;
                    }
                    self.advance(true)?;
                }
                self.expect(")", false)?;
                self.node(Kind::Block(items))
            }
            Tok::Op("[") => {
                let mut items = Vec::new();
                if !self.at("]") {
                    loop {
                        let mut item = self.expression(0)?;
                        if self.at("..") {
                            self.advance(true)?;
                            let to = self.expression(0)?;
                            item = self.node(Kind::Range(Box::new(item), Box::new(to)))?;
                        }
                        items.push(item);
                        if !self.at(",") {
                            break;
                        }
                        self.advance(true)?;
                    }
                }
                self.expect("]", false)?;
                self.node(Kind::Array { items, cons: false })
            }
            Tok::Op("{") => {
                let pairs = self.pairs()?;
                self.node(Kind::Object(pairs))
            }
            Tok::Op("|") => {
                let pattern = self.expression(0)?;
                self.expect("|", true)?;
                let update = self.expression(0)?;
                let mut delete = None;
                if self.at(",") {
                    self.advance(true)?;
                    delete = Some(Rc::new(self.expression(0)?));
                }
                self.expect("|", false)?;
                self.node(Kind::Transform {
                    pattern: Rc::new(pattern),
                    update: Rc::new(update),
                    delete,
                })
            }
            Tok::End => Err(Error::new("S0207", "unexpected end of expression")),
            Tok::Op(o) => Err(Error::new("S0211", format!("unexpected operator {o}"))),
        }
    }

    /// Key and value pairs after `{`, through the closing `}`.
    fn pairs(&mut self) -> Result<Vec<(Node, Node)>, Error> {
        let mut pairs = Vec::new();
        if !self.at("}") {
            loop {
                let k = self.expression(0)?;
                self.expect(":", true)?;
                pairs.push((k, self.expression(0)?));
                if !self.at(",") {
                    break;
                }
                self.advance(true)?;
            }
        }
        self.expect("}", false)?;
        Ok(pairs)
    }

    fn infix(&mut self, left: Node, t: Tok) -> Result<Node, Error> {
        let op = match &t {
            Tok::Op(o) => *o,
            Tok::Name(n) if n == "and" => "and",
            Tok::Name(n) if n == "or" => "or",
            Tok::Name(n) if n == "in" => "in",
            _ => return Err(Error::new("S0201", format!("syntax error: {}", t.text()))),
        };
        let bp = power(&t);
        match op {
            "." => {
                let right = self.expression(bp)?;
                self.map(left, right)
            }
            "[" => {
                if self.at("]") {
                    self.advance(false)?;
                    let mut left = left;
                    left.keep_array = true;
                    if let Kind::Path {
                        steps,
                        keep_singleton,
                    } = &mut left.kind
                    {
                        *keep_singleton = true;
                        if let Some(s) = steps.last_mut() {
                            s.expr.keep_array = true;
                        }
                    }
                    return Ok(left);
                }
                let mut predicate = self.expression(0)?;
                if self.at("..") {
                    return Err(Error::new("S0204", "a range is only allowed in an array"));
                }
                self.expect("]", false)?;
                let mut left = left;
                predicate.keep_array = false;
                match &mut left.kind {
                    Kind::Path { steps, .. } => {
                        if left.group.is_some() {
                            return Err(Error::new("S0209", "a predicate cannot follow grouping"));
                        }
                        if let Some(s) = steps.last_mut() {
                            s.stages.push(Stage::Filter(predicate));
                        }
                    }
                    _ => {
                        if left.group.is_some() {
                            return Err(Error::new("S0209", "a predicate cannot follow grouping"));
                        }
                        left.predicates.push(predicate);
                    }
                }
                Ok(left)
            }
            "{" => {
                if left.group.is_some() {
                    return Err(Error::new("S0210", "a step can have only one grouping"));
                }
                let mut left = left;
                left.group = Some(self.pairs()?);
                Ok(left)
            }
            "^" => {
                self.expect("(", true)?;
                let mut terms = Vec::new();
                loop {
                    let descending = self.at(">");
                    if self.at("<") || self.at(">") {
                        self.advance(true)?;
                    }
                    terms.push(SortTerm {
                        descending,
                        expr: self.expression(0)?,
                    });
                    if !self.at(",") {
                        break;
                    }
                    self.advance(true)?;
                }
                self.expect(")", false)?;
                let sort = self.node(Kind::Sort(terms))?;
                let mut left = self.as_path(left)?;
                if let Kind::Path { steps, .. } = &mut left.kind {
                    steps.push(Step::of(sort));
                }
                Ok(left)
            }
            "@" | "#" => {
                let name = match self.advance(false)? {
                    Tok::Var(v) => v,
                    _ => {
                        return Err(Error::new(
                            "S0214",
                            format!("{op} must be followed by $name"),
                        ));
                    }
                };
                let mut left = self.as_path(left)?;
                if let Kind::Path { steps, .. } = &mut left.kind {
                    if let Some(s) = steps.last_mut() {
                        if op == "#" {
                            if s.stages.is_empty() {
                                s.index = Some(name);
                            } else {
                                s.stages.push(Stage::Index(name));
                            }
                        } else if !s.stages.is_empty() {
                            return Err(Error::new("S0215", "@ must precede any predicate"));
                        } else if matches!(s.expr.kind, Kind::Sort(_)) {
                            return Err(Error::new("S0216", "@ must precede the order-by"));
                        } else {
                            s.focus = Some(name);
                        }
                    }
                }
                Ok(left)
            }
            "(" => self.call(left),
            ":=" => {
                let (Kind::Var(name), true) = (left.kind, left.predicates.is_empty()) else {
                    return Err(Error::new(
                        "S0212",
                        "the left side of := must be a variable",
                    ));
                };
                let value = self.expression(bp - 1)?;
                self.node(Kind::Bind(name, Box::new(value)))
            }
            "?" => {
                let then = self.expression(0)?;
                let mut other = None;
                if self.at(":") {
                    self.advance(true)?;
                    other = Some(Box::new(self.expression(0)?));
                }
                self.node(Kind::Cond(Box::new(left), Box::new(then), other))
            }
            "~>" => {
                let right = self.expression(bp)?;
                self.node(Kind::Apply(Box::new(left), Box::new(right)))
            }
            ".." | "]" | "}" | ")" | "," | ";" | ":" | "|" | "!" => {
                Err(Error::new("S0201", format!("syntax error: {op}")))
            }
            _ => {
                let right = self.expression(bp)?;
                self.node(Kind::Binary(op, Box::new(left), Box::new(right)))
            }
        }
    }

    /// `function($a, $b){ body }` or a call.
    fn call(&mut self, callee: Node) -> Result<Node, Error> {
        let mut args = Vec::new();
        if !self.at(")") {
            loop {
                if self.at("?") {
                    self.advance(false)?;
                    args.push(Param::Hole);
                } else {
                    args.push(Param::Given(self.expression(0)?));
                }
                if !self.at(",") {
                    break;
                }
                self.advance(true)?;
            }
        }
        let lambda = matches!(&callee.kind, Kind::Path { steps, .. } if steps.len() == 1
            && matches!(&steps[0].expr.kind, Kind::Name(n) if n == "function" || n == "λ"));
        self.expect(")", false)?;
        if !lambda {
            return self.node(Kind::Call(Box::new(callee), args));
        }
        let params = args
            .into_iter()
            .map(|a| match a {
                Param::Given(Node {
                    kind: Kind::Var(v), ..
                }) => Ok(v),
                _ => Err(Error::new("S0208", "function parameters must be variables")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut signature = None;
        if self.at("<") {
            // The signature is read as raw text up to the body.
            let start = self.lexer.at - 1;
            let end = self.lexer.src[start..]
                .find('{')
                .ok_or_else(|| Error::new("S0402", "the signature has no body after it"))?;
            signature = Some(self.lexer.src[start..start + end].trim().to_string());
            if let Some(s) = &signature {
                super::funcs::Signature::parse(s)?;
            }
            self.lexer.at = start + end;
            self.advance(false)?;
        }
        self.expect("{", true)?;
        let body = self.expression(0)?;
        self.expect("}", false)?;
        self.node(Kind::Lambda(Rc::new(Lambda {
            params,
            signature,
            body,
        })))
    }

    fn as_path(&mut self, node: Node) -> Result<Node, Error> {
        match node.kind {
            Kind::Path { .. } => Ok(node),
            _ => self.path(vec![Step::of(node)]),
        }
    }

    /// The `.` operator: both sides join into one path.
    fn map(&mut self, left: Node, right: Node) -> Result<Node, Error> {
        let mut result = self.as_path(left)?;
        let Kind::Path {
            steps,
            keep_singleton,
        } = &mut result.kind
        else {
            return Ok(result);
        };
        let Node {
            kind,
            predicates,
            group,
            keep_array,
        } = right;
        match kind {
            Kind::Path {
                steps: more,
                keep_singleton: keep,
            } => {
                steps.extend(more);
                *keep_singleton |= keep;
            }
            kind => {
                let mut step = Step::of(Node {
                    kind,
                    predicates: Vec::new(),
                    group: None,
                    keep_array,
                });
                step.stages = predicates.into_iter().map(Stage::Filter).collect();
                steps.push(step);
            }
        }
        if group.is_some() {
            result.group = group;
        }
        let Kind::Path {
            steps,
            keep_singleton,
        } = &mut result.kind
        else {
            return Ok(result);
        };
        for s in steps.iter_mut() {
            match &mut s.expr.kind {
                Kind::Num(_) | Kind::Bool(_) | Kind::Null => {
                    return Err(Error::new("S0213", "a literal cannot be a path step"));
                }
                Kind::Str(name) => s.expr.kind = Kind::Name(std::mem::take(name)),
                _ => {}
            }
            *keep_singleton |= s.expr.keep_array;
        }
        let last = steps.len() - 1;
        for i in [0, last] {
            if let Kind::Array { cons, .. } = &mut steps[i].expr.kind {
                *cons = true;
            }
        }
        Ok(result)
    }
}

impl Step {
    fn of(expr: Node) -> Step {
        Step {
            expr,
            stages: Vec::new(),
            focus: None,
            index: None,
        }
    }
}

pub fn parse(source: &str) -> Result<Node, Error> {
    if source.len() > MAX_SOURCE {
        return Err(Error::new(
            "U1001",
            "the expression is longer than 65536 bytes",
        ));
    }
    let mut p = Parser {
        lexer: Lexer { src: source, at: 0 },
        tok: Tok::End,
        nodes: 0,
        depth: 0,
    };
    p.advance(true)?;
    let e = p.expression(0)?;
    if p.tok != Tok::End {
        return Err(Error::new(
            "S0201",
            format!("syntax error: {}", p.tok.text()),
        ));
    }
    Ok(e)
}
