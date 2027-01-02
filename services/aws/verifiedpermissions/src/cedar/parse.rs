//! Cedar's grammar, for the supported subset.

use super::{ActionScope, BinOp, Effect, Expr, Method, Policy, Scope, Target, Uid, Value, Var};

/// How deeply expressions may nest; it bounds the recursion of parsing and evaluating.
const MAX_DEPTH: usize = 48;
/// The longest chain of one operator or of member accesses.
const MAX_CHAIN: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParseError(pub String);

fn err<T>(message: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError(message.into()))
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    /// A string's source text, without its quotes; escapes differ for `like` patterns.
    Str(String),
    Num(u64),
    Slot(String),
    Punct(&'static str),
    End,
}

const PUNCT: [&str; 24] = [
    "::", "==", "!=", "<=", ">=", "&&", "||", "(", ")", "{", "}", "[", "]", ",", ";", ".", ":",
    "<", ">", "+", "-", "*", "!", "@",
];

fn lex(source: &str) -> Result<Vec<Token>, ParseError> {
    let mut out = Vec::new();
    let mut rest = source;
    loop {
        rest = rest.trim_start();
        if let Some(comment) = rest.strip_prefix("//") {
            rest = comment.find('\n').map_or("", |i| &comment[i..]);
            continue;
        }
        let Some(c) = rest.chars().next() else { break };
        let word = |s: &str| {
            s.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(s.len())
        };
        if c.is_ascii_digit() {
            let end = word(rest);
            let Ok(n) = rest[..end].parse() else {
                return err(format!("invalid number {}", &rest[..end]));
            };
            out.push(Token::Num(n));
            rest = &rest[end..];
        } else if c.is_ascii_alphabetic() || c == '_' {
            let end = word(rest);
            out.push(Token::Ident(rest[..end].to_string()));
            rest = &rest[end..];
        } else if c == '?' {
            let end = word(&rest[1..]) + 1;
            out.push(Token::Slot(rest[1..end].to_string()));
            rest = &rest[end..];
        } else if c == '"' {
            let mut escaped = false;
            let Some(end) = rest[1..].find(|c| {
                let closes = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                closes
            }) else {
                return err("unterminated string");
            };
            out.push(Token::Str(rest[1..=end].to_string()));
            rest = &rest[end + 2..];
        } else {
            let Some(p) = PUNCT.iter().find(|p| rest.starts_with(**p)) else {
                return err(format!("unexpected character `{c}`"));
            };
            out.push(Token::Punct(p));
            rest = &rest[p.len()..];
        }
    }
    out.push(Token::End);
    Ok(out)
}

/// A string literal's pieces: one, or more where a `like` pattern has wildcards.
fn unescape(raw: &str, pattern: bool) -> Result<Vec<String>, ParseError> {
    let mut parts = vec![String::new()];
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        let out = match c {
            '*' if pattern => {
                parts.push(String::new());
                continue;
            }
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('0') => '\0',
                Some(c @ ('\\' | '"' | '\'')) => c,
                Some('*') if pattern => '*',
                Some('u') => {
                    if chars.next() != Some('{') {
                        return err("invalid unicode escape");
                    }
                    let hex: String = chars.by_ref().take_while(|c| *c != '}').collect();
                    match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                        Some(c) => c,
                        None => return err("invalid unicode escape"),
                    }
                }
                _ => return err("invalid escape in a string"),
            },
            c => c,
        };
        if let Some(last) = parts.last_mut() {
            last.push(out);
        }
    }
    Ok(parts)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        self.tokens.get(self.at).unwrap_or(&Token::End)
    }

    fn next(&mut self) -> Token {
        let t = self.peek().clone();
        self.at += 1;
        t
    }

    fn punct(&mut self, p: &str) -> bool {
        let found = matches!(self.peek(), Token::Punct(x) if *x == p);
        if found {
            self.at += 1;
        }
        found
    }

    fn word(&mut self, w: &str) -> bool {
        let found = matches!(self.peek(), Token::Ident(x) if x == w);
        if found {
            self.at += 1;
        }
        found
    }

    fn expect(&mut self, p: &str) -> Result<(), ParseError> {
        match self.punct(p) {
            true => Ok(()),
            false => err(format!("expected `{p}`")),
        }
    }

    fn ident(&mut self) -> Result<String, ParseError> {
        match self.next() {
            Token::Ident(i) => Ok(i),
            _ => err("expected a name"),
        }
    }

    fn string(&mut self) -> Result<String, ParseError> {
        match self.next() {
            Token::Str(s) => Ok(unescape(&s, false)?.concat()),
            _ => err("expected a string"),
        }
    }

    /// `A::B`, up to a `::"id"` if there is one.
    fn path(&mut self, first: String) -> Result<(String, Option<String>), ParseError> {
        let mut path = first;
        while self.punct("::") {
            match self.peek() {
                Token::Str(_) => return Ok((path, Some(self.string()?))),
                _ => {
                    path.push_str("::");
                    path.push_str(&self.ident()?);
                }
            }
        }
        Ok((path, None))
    }

    fn type_name(&mut self) -> Result<String, ParseError> {
        let first = self.ident()?;
        match self.path(first)? {
            (ty, None) => Ok(ty),
            _ => err("expected an entity type"),
        }
    }

    fn uid(&mut self) -> Result<Uid, ParseError> {
        let first = self.ident()?;
        match self.path(first)? {
            (ty, Some(id)) => Ok(Uid { ty, id }),
            _ => err("expected an entity such as Type::\"id\""),
        }
    }

    fn target(&mut self, slot: &str) -> Result<Target, ParseError> {
        match self.peek().clone() {
            Token::Slot(s) if s == slot => {
                self.at += 1;
                Ok(Target::Slot)
            }
            Token::Slot(s) => err(format!("the slot ?{s} is not allowed here")),
            _ => Ok(Target::Entity(self.uid()?)),
        }
    }

    fn scope(&mut self, name: &str) -> Result<Scope, ParseError> {
        if !self.word(name) {
            return err(format!(
                "the scope must start with principal, action, resource; expected `{name}`"
            ));
        }
        if self.punct("==") {
            Ok(Scope::Eq(self.target(name)?))
        } else if self.word("in") {
            Ok(Scope::In(self.target(name)?))
        } else if self.word("is") {
            let ty = self.type_name()?;
            let within = match self.word("in") {
                true => Some(self.target(name)?),
                false => None,
            };
            Ok(Scope::Is(ty, within))
        } else {
            Ok(Scope::Any)
        }
    }

    fn action_scope(&mut self) -> Result<ActionScope, ParseError> {
        if !self.word("action") {
            return err("expected `action`");
        }
        if self.punct("==") {
            return Ok(ActionScope::Eq(self.uid()?));
        }
        if !self.word("in") {
            return Ok(ActionScope::Any);
        }
        if !self.punct("[") {
            return Ok(ActionScope::In(vec![self.uid()?]));
        }
        let mut all = Vec::new();
        while !self.punct("]") {
            all.push(self.uid()?);
            if !self.punct(",") {
                self.expect("]")?;
                break;
            }
        }
        Ok(ActionScope::In(all))
    }

    fn policy(&mut self) -> Result<Policy, ParseError> {
        while self.punct("@") {
            self.ident()?;
            if self.punct("(") {
                self.string()?;
                self.expect(")")?;
            }
        }
        let effect = match self.ident()?.as_str() {
            "permit" => Effect::Permit,
            "forbid" => Effect::Forbid,
            other => return err(format!("expected permit or forbid, found `{other}`")),
        };
        self.expect("(")?;
        let principal = self.scope("principal")?;
        self.expect(",")?;
        let action = self.action_scope()?;
        self.expect(",")?;
        let resource = self.scope("resource")?;
        self.expect(")")?;
        let mut conditions = Vec::new();
        loop {
            let when = if self.word("when") {
                true
            } else if self.word("unless") {
                false
            } else {
                break;
            };
            self.expect("{")?;
            conditions.push((when, self.expr()?));
            self.expect("}")?;
            if conditions.len() > MAX_CHAIN {
                return err("too many conditions");
            }
        }
        self.expect(";")?;
        Ok(Policy {
            effect,
            principal,
            action,
            resource,
            conditions,
        })
    }

    fn expr(&mut self) -> Result<Expr, ParseError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return err("the expression is nested too deeply for MCLE");
        }
        let out = if self.word("if") {
            let test = self.expr()?;
            if !self.word("then") {
                return err("expected `then`");
            }
            let yes = self.expr()?;
            if !self.word("else") {
                return err("expected `else`");
            }
            Expr::If(Box::new(test), Box::new(yes), Box::new(self.expr()?))
        } else {
            self.or()?
        };
        self.depth -= 1;
        Ok(out)
    }

    fn chain(
        &mut self,
        op: &str,
        next: fn(&mut Self) -> Result<Expr, ParseError>,
    ) -> Result<Vec<Expr>, ParseError> {
        let mut all = vec![next(self)?];
        while self.punct(op) {
            all.push(next(self)?);
            if all.len() > MAX_CHAIN {
                return err("the expression is too long for MCLE");
            }
        }
        Ok(all)
    }

    fn or(&mut self) -> Result<Expr, ParseError> {
        let mut all = self.chain("||", Self::and)?;
        Ok(if all.len() == 1 {
            all.remove(0)
        } else {
            Expr::Or(all)
        })
    }

    fn and(&mut self) -> Result<Expr, ParseError> {
        let mut all = self.chain("&&", Self::relation)?;
        Ok(if all.len() == 1 {
            all.remove(0)
        } else {
            Expr::And(all)
        })
    }

    fn relation(&mut self) -> Result<Expr, ParseError> {
        let left = self.sum()?;
        if self.word("has") {
            let name = match self.peek() {
                Token::Str(_) => self.string()?,
                _ => self.ident()?,
            };
            return Ok(Expr::Has(Box::new(left), name));
        }
        if self.word("like") {
            let Token::Str(raw) = self.next() else {
                return err("`like` needs a pattern string");
            };
            return Ok(Expr::Like(Box::new(left), unescape(&raw, true)?));
        }
        if self.word("is") {
            let ty = self.type_name()?;
            let within = match self.word("in") {
                true => Some(Box::new(self.sum()?)),
                false => None,
            };
            return Ok(Expr::Is(Box::new(left), ty, within));
        }
        let op = match self.peek() {
            Token::Punct("==") => BinOp::Eq,
            Token::Punct("!=") => BinOp::Ne,
            Token::Punct("<") => BinOp::Lt,
            Token::Punct("<=") => BinOp::Le,
            Token::Punct(">") => BinOp::Gt,
            Token::Punct(">=") => BinOp::Ge,
            Token::Ident(i) if i == "in" => BinOp::In,
            _ => return Ok(left),
        };
        self.at += 1;
        Ok(Expr::Bin(op, Box::new(left), Box::new(self.sum()?)))
    }

    fn sum(&mut self) -> Result<Expr, ParseError> {
        let first = self.product()?;
        let mut rest = Vec::new();
        loop {
            let minus = if self.punct("+") {
                false
            } else if self.punct("-") {
                true
            } else {
                break;
            };
            rest.push((minus, self.product()?));
            if rest.len() > MAX_CHAIN {
                return err("the expression is too long for MCLE");
            }
        }
        Ok(match rest.is_empty() {
            true => first,
            false => Expr::Sum(Box::new(first), rest),
        })
    }

    fn product(&mut self) -> Result<Expr, ParseError> {
        let mut all = self.chain("*", Self::unary)?;
        Ok(if all.len() == 1 {
            all.remove(0)
        } else {
            Expr::Product(all)
        })
    }

    fn unary(&mut self) -> Result<Expr, ParseError> {
        let op = if self.punct("!") {
            "!"
        } else if self.punct("-") {
            "-"
        } else {
            return self.member();
        };
        // The smallest long is written as the negation of a number too big to be one.
        if op == "-" && *self.peek() == Token::Num(i64::MIN.unsigned_abs()) {
            self.at += 1;
            return Ok(Expr::Lit(Value::Long(i64::MIN)));
        }
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return err("the expression is nested too deeply for MCLE");
        }
        let inner = Box::new(self.unary()?);
        self.depth -= 1;
        Ok(match op {
            "!" => Expr::Not(inner),
            _ => Expr::Neg(inner),
        })
    }

    fn member(&mut self) -> Result<Expr, ParseError> {
        let mut out = self.primary()?;
        let mut accesses = 0;
        loop {
            if self.punct(".") {
                let name = self.ident()?;
                if !self.punct("(") {
                    out = Expr::Attr(Box::new(out), name);
                } else {
                    let method = match name.as_str() {
                        "contains" => Method::Contains,
                        "containsAll" => Method::ContainsAll,
                        "containsAny" => Method::ContainsAny,
                        "isEmpty" => Method::IsEmpty,
                        other => {
                            return err(format!("MCLE does not evaluate the method {other}()"))
                        }
                    };
                    let argument = match method {
                        Method::IsEmpty => None,
                        _ => Some(Box::new(self.expr()?)),
                    };
                    self.expect(")")?;
                    out = Expr::Call(Box::new(out), method, argument);
                }
            } else if self.punct("[") {
                let name = self.string()?;
                self.expect("]")?;
                out = Expr::Attr(Box::new(out), name);
            } else {
                return Ok(out);
            }
            accesses += 1;
            if accesses > MAX_DEPTH {
                return err("the expression is nested too deeply for MCLE");
            }
        }
    }

    fn primary(&mut self) -> Result<Expr, ParseError> {
        match self.next() {
            Token::Num(n) => match i64::try_from(n) {
                Ok(n) => Ok(Expr::Lit(Value::Long(n))),
                Err(_) => err("the number does not fit in a long"),
            },
            Token::Str(s) => Ok(Expr::Lit(Value::String(unescape(&s, false)?.concat()))),
            Token::Punct("(") => {
                let inner = self.expr()?;
                self.expect(")")?;
                Ok(inner)
            }
            Token::Punct("[") => {
                let mut all = Vec::new();
                while !self.punct("]") {
                    all.push(self.expr()?);
                    if !self.punct(",") {
                        self.expect("]")?;
                        break;
                    }
                }
                Ok(Expr::Set(all))
            }
            Token::Punct("{") => {
                let mut all: Vec<(String, Expr)> = Vec::new();
                while !self.punct("}") {
                    let key = match self.peek() {
                        Token::Str(_) => self.string()?,
                        _ => self.ident()?,
                    };
                    if all.iter().any(|(k, _)| *k == key) {
                        return err(format!("the record has the key {key} twice"));
                    }
                    self.expect(":")?;
                    all.push((key, self.expr()?));
                    if !self.punct(",") {
                        self.expect("}")?;
                        break;
                    }
                }
                Ok(Expr::Record(all))
            }
            Token::Ident(i) => match i.as_str() {
                "true" => Ok(Expr::Lit(Value::Bool(true))),
                "false" => Ok(Expr::Lit(Value::Bool(false))),
                "principal" => Ok(Expr::Var(Var::Principal)),
                "action" => Ok(Expr::Var(Var::Action)),
                "resource" => Ok(Expr::Var(Var::Resource)),
                "context" => Ok(Expr::Var(Var::Context)),
                _ => match self.path(i)? {
                    (ty, Some(id)) => Ok(Expr::Lit(Value::Entity(Uid { ty, id }))),
                    (name, None) => err(format!(
                        "MCLE does not evaluate `{name}`: extension functions and types are not supported"
                    )),
                },
            },
            _ => err("unexpected token in an expression"),
        }
    }
}

/// The policies of `source`.
pub(crate) fn parse(source: &str) -> Result<Vec<Policy>, ParseError> {
    let mut p = Parser {
        tokens: lex(source)?,
        at: 0,
        depth: 0,
    };
    let mut out = Vec::new();
    while *p.peek() != Token::End {
        out.push(p.policy()?);
    }
    Ok(out)
}
