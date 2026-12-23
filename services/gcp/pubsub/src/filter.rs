//! Subscription filters: `attributes.k = "v"`, `attributes.k != "v"`, `attributes:k`,
//! `hasPrefix(attributes.k, "v")`, combined with `AND`, `OR`, `NOT`/`-` and parentheses.

use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Op(&'static str),
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '"' {
            let mut v = String::new();
            i += 1;
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                }
                v.push(c[i]);
                i += 1;
            }
            if i == c.len() {
                return Err("unterminated string".into());
            }
            i += 1;
            out.push(Tok::Str(v));
        } else if ch == '!' && c.get(i + 1) == Some(&'=') {
            out.push(Tok::Op("!="));
            i += 2;
        } else if let Some(op) = ["=", ":", "(", ")", ",", "-", "."]
            .into_iter()
            .find(|o| o.starts_with(ch))
        {
            out.push(Tok::Op(op));
            i += 1;
        } else if ch.is_alphanumeric() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push(Tok::Ident(c[start..i].iter().collect()));
        } else {
            return Err(format!("unexpected character '{ch}'"));
        }
    }
    Ok(out)
}

#[derive(Debug)]
pub enum Filter {
    Has(String),
    Eq(String, String),
    Ne(String, String),
    Prefix(String, String),
    Not(Box<Filter>),
    And(Vec<Filter>),
    Or(Vec<Filter>),
}

struct P {
    t: Vec<Tok>,
    i: usize,
}

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn next(&mut self) -> Option<&Tok> {
        self.i += 1;
        self.t.get(self.i - 1)
    }
    fn op(&mut self, o: &str) -> Result<(), String> {
        match self.next() {
            Some(Tok::Op(x)) if *x == o => Ok(()),
            _ => Err(format!("expected '{o}'")),
        }
    }
    fn word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(x)) if x == w)
    }
    fn string(&mut self) -> Result<String, String> {
        match self.next() {
            Some(Tok::Str(s)) => Ok(s.clone()),
            _ => Err("expected a quoted string".into()),
        }
    }
    fn key(&mut self) -> Result<(), String> {
        match self.next() {
            Some(Tok::Ident(a)) if a == "attributes" => Ok(()),
            _ => Err("expected 'attributes'".into()),
        }
    }
    fn attr(&mut self) -> Result<String, String> {
        match self.next() {
            Some(Tok::Ident(s) | Tok::Str(s)) => Ok(s.clone()),
            _ => Err("expected an attribute name".into()),
        }
    }

    fn expr(&mut self) -> Result<Filter, String> {
        let first = self.term()?;
        let mut ands = vec![first];
        let mut ors = Vec::new();
        loop {
            if self.word("AND") {
                self.i += 1;
                ands.push(self.term()?);
            } else if self.word("OR") {
                self.i += 1;
                ors.push(Filter::And(std::mem::take(&mut ands)));
                ands.push(self.term()?);
            } else {
                break;
            }
        }
        ors.push(Filter::And(ands));
        Ok(Filter::Or(ors))
    }

    fn term(&mut self) -> Result<Filter, String> {
        if self.word("NOT") {
            self.i += 1;
            return Ok(Filter::Not(Box::new(self.term()?)));
        }
        match self.peek() {
            Some(Tok::Op("-")) => {
                self.i += 1;
                return Ok(Filter::Not(Box::new(self.term()?)));
            }
            Some(Tok::Op("(")) => {
                self.i += 1;
                let e = self.expr()?;
                self.op(")")?;
                return Ok(e);
            }
            _ => {}
        }
        if self.word("hasPrefix") {
            self.i += 1;
            self.op("(")?;
            self.key()?;
            self.op(".")?;
            let k = self.attr()?;
            self.op(",")?;
            let v = self.string()?;
            self.op(")")?;
            return Ok(Filter::Prefix(k, v));
        }
        self.key()?;
        match self.next() {
            Some(Tok::Op(":")) => Ok(Filter::Has(self.attr()?)),
            Some(Tok::Op(".")) => {
                let k = self.attr()?;
                match self.next() {
                    Some(Tok::Op("=")) => Ok(Filter::Eq(k, self.string()?)),
                    Some(Tok::Op("!=")) => Ok(Filter::Ne(k, self.string()?)),
                    _ => Err("expected '=' or '!='".into()),
                }
            }
            _ => Err("expected '.' or ':' after 'attributes'".into()),
        }
    }
}

/// The documented length limit, which also bounds how deeply a filter can nest.
const MAX_FILTER: usize = 256;

pub fn parse(s: &str) -> Result<Filter, String> {
    if s.len() > MAX_FILTER {
        return Err(format!("the filter is longer than {MAX_FILTER} bytes"));
    }
    let mut p = P { t: lex(s)?, i: 0 };
    let f = p.expr()?;
    if p.i != p.t.len() {
        return Err("unexpected trailing input".into());
    }
    Ok(f)
}

impl Filter {
    pub fn matches(&self, attrs: &BTreeMap<String, String>) -> bool {
        match self {
            Filter::Has(k) => attrs.contains_key(k),
            Filter::Eq(k, v) => attrs.get(k) == Some(v),
            Filter::Ne(k, v) => attrs.get(k) != Some(v),
            Filter::Prefix(k, v) => attrs.get(k).is_some_and(|a| a.starts_with(v.as_str())),
            Filter::Not(f) => !f.matches(attrs),
            Filter::And(fs) => fs.iter().all(|f| f.matches(attrs)),
            Filter::Or(fs) => fs.iter().any(|f| f.matches(attrs)),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_attribute_filters() {
        let a: BTreeMap<String, String> = [("kind", "order"), ("region", "eu-west")]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        for (f, want) in [
            ("attributes.kind = \"order\"", true),
            ("attributes.kind != \"order\"", false),
            ("attributes:region AND NOT attributes:x", true),
            ("hasPrefix(attributes.region, \"eu-\")", true),
            ("attributes.kind = \"x\" OR -attributes:missing", true),
            (
                "(attributes.kind = \"x\" OR attributes.kind = \"y\") AND attributes:kind",
                false,
            ),
            ("attributes.\"kind\" = \"order\"", true),
        ] {
            assert_eq!(parse(f).unwrap().matches(&a), want, "{f}");
        }
        assert!(parse("attributes.kind ==").is_err());
        assert!(parse("kind = \"x\"").is_err());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn long_filters_are_refused() {
        assert!(super::parse(&format!("{}attributes:a", "NOT ".repeat(100_000))).is_err());
        assert!(super::parse(&format!("{}attributes:a", "-".repeat(244))).is_ok());
    }
}
