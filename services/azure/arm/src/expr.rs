//! The ARM template expression language: `[concat('a', parameters('b'))]`.

use mcle_engine_stack::StackError;
use serde_json::Value;

const MAX_DEPTH: usize = 64;

#[derive(Debug)]
pub enum Expr {
    Lit(Value),
    Call(String, Vec<Expr>),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
}

pub fn invalid(message: impl std::fmt::Display) -> StackError {
    StackError::new(format!("Deployment template validation failed: {message}"))
        .with_code("InvalidTemplate")
}

/// The expression in `s`, or `None` for a literal string.
pub fn parse(s: &str) -> Result<Option<Expr>, StackError> {
    if !s.starts_with('[') || !s.ends_with(']') || s.starts_with("[[") {
        return Ok(None);
    }
    let mut p = Parser {
        rest: &s[1..s.len() - 1],
        source: s,
    };
    let e = p.expr(0)?;
    if !p.rest.trim_start().is_empty() {
        return Err(p.error());
    }
    // Member chains build a tree deeper than the parser's own recursion.
    if taller(&e, MAX_DEPTH) {
        return Err(invalid("an expression is nested too deeply"));
    }
    Ok(Some(e))
}

fn taller(e: &Expr, limit: usize) -> bool {
    let child = |e: &Expr| limit == 0 || taller(e, limit - 1);
    match e {
        Expr::Lit(_) => false,
        Expr::Call(_, args) => args.iter().any(child),
        Expr::Member(of, _) => child(of),
        Expr::Index(of, i) => child(of) || child(i),
    }
}

struct Parser<'a> {
    rest: &'a str,
    source: &'a str,
}

impl Parser<'_> {
    fn error(&self) -> StackError {
        invalid(format_args!("the expression {} is not valid", self.source))
    }

    fn eat(&mut self, c: char) -> bool {
        self.rest = self.rest.trim_start();
        match self.rest.strip_prefix(c) {
            Some(r) => {
                self.rest = r;
                true
            }
            None => false,
        }
    }

    fn name(&mut self) -> Result<String, StackError> {
        self.rest = self.rest.trim_start();
        let n = self
            .rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(self.rest.len());
        let (name, rest) = self.rest.split_at(n);
        if name.is_empty() {
            return Err(self.error());
        }
        self.rest = rest;
        Ok(name.to_string())
    }

    fn expr(&mut self, depth: usize) -> Result<Expr, StackError> {
        if depth > MAX_DEPTH {
            return Err(invalid("an expression is nested too deeply"));
        }
        self.rest = self.rest.trim_start();
        let first = self.rest.chars().next().ok_or_else(|| self.error())?;
        let mut e = if first == '\'' {
            let mut out = String::new();
            let mut rest = &self.rest[1..];
            loop {
                let end = rest.find('\'').ok_or_else(|| self.error())?;
                out.push_str(&rest[..end]);
                rest = &rest[end + 1..];
                // A doubled quote is one quote.
                match rest.strip_prefix('\'') {
                    Some(r) => {
                        out.push('\'');
                        rest = r;
                    }
                    None => break,
                }
            }
            self.rest = rest;
            Expr::Lit(Value::String(out))
        } else if first == '-' || first.is_ascii_digit() {
            let n = self.rest[1..]
                .find(|c: char| !c.is_ascii_digit())
                .map_or(self.rest.len(), |i| i + 1);
            let (number, rest) = self.rest.split_at(n);
            let number: i64 = number.parse().map_err(|_| self.error())?;
            self.rest = rest;
            Expr::Lit(number.into())
        } else {
            let name = self.name()?.to_ascii_lowercase();
            if !self.eat('(') {
                return Err(self.error());
            }
            let mut args = Vec::new();
            if !self.eat(')') {
                loop {
                    args.push(self.expr(depth + 1)?);
                    if self.eat(')') {
                        break;
                    }
                    if !self.eat(',') {
                        return Err(self.error());
                    }
                }
            }
            Expr::Call(name, args)
        };
        let mut chain = depth;
        loop {
            chain += 1;
            if chain > MAX_DEPTH {
                return Err(invalid("an expression is nested too deeply"));
            }
            if self.eat('.') {
                e = Expr::Member(Box::new(e), self.name()?);
            } else if self.eat('[') {
                let index = self.expr(depth + 1)?;
                if !self.eat(']') {
                    return Err(self.error());
                }
                e = Expr::Index(Box::new(e), Box::new(index));
            } else {
                return Ok(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_calls_members_and_quotes() {
        assert!(parse("plain").unwrap().is_none());
        assert!(parse("[[not]").unwrap().is_none());
        let e = parse("[reference(concat('a''b', -1)).p['q']]").unwrap();
        assert!(matches!(e, Some(Expr::Index(..))));
        for bad in ["[]", "[a(]", "[a('x]", "[a() b]", "[parameters]"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn refuses_expressions_nested_too_deeply() {
        let nested = format!("[{}'a'{}]", "concat(".repeat(100_000), ")".repeat(100_000));
        let chained = format!("[a(){}]", ".b".repeat(100_000));
        let mixed = format!("[{}a{}]", "a(".repeat(40), ").b.b.b.b".repeat(40));
        let indexed = format!("[a(){}0{}]", "[a()".repeat(100_000), "]".repeat(100_000));
        for bad in [nested, chained, mixed, indexed] {
            assert!(parse(&bad).is_err());
        }
    }
}
