//! The policy statement syntax: `Allow|Deny <subject> to <verb> <resource-type>|{permissions}
//! in <location> [where …]`, plus the cross-tenancy `Define`, `Endorse` and `Admit`.
//! What parses here is what MCLE enforces; anything else is refused when the policy is written.

use crate::conditions;
use std::fmt;

#[derive(Debug, PartialEq)]
pub enum Statement {
    Access(Access),
    /// `Define`, `Endorse` and `Admit`: there is no second tenancy for them to reach.
    CrossTenancy,
}

#[derive(Debug, PartialEq)]
pub struct Access {
    pub deny: bool,
    pub subjects: Vec<Subject>,
    pub action: Action,
    pub location: Location,
    /// The `where` clause, if any.
    pub condition: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Subject {
    Group(String),
    GroupId(String),
    DynamicGroup(String),
    DynamicGroupId(String),
    AnyUser,
    AnyGroup,
    /// Services, resources and other identity domains: no principal MCLE has.
    Nobody,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Verb { rank: u8, resource: String },
    Permissions(Vec<String>),
}

#[derive(Debug, PartialEq)]
pub enum Location {
    Tenancy,
    Compartment(String),
    CompartmentId(String),
}

/// Why a statement was refused, in OCI's words.
#[derive(Debug, PartialEq)]
pub enum Error {
    Token(String, usize),
    Verb(String, String),
    Trailing,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Token(t, at) => write!(
                f,
                "Failed to parse policy due to an issue with token: {t} at character: {at}"
            ),
            Error::Verb(verb, resource) => write!(
                f,
                "no permissions found for metaverb: {verb} and resource-kind: {resource}"
            ),
            Error::Trailing => f.write_str("Invalid parameter"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Token<'a> {
    pub text: &'a str,
    pub at: usize,
}

impl Token<'_> {
    pub fn is(&self, word: &str) -> bool {
        self.text.eq_ignore_ascii_case(word)
    }
}

/// Words, `{ } ( ) , = !=`, quoted strings (part of the word they touch) and, after a
/// comparison, `/patterns/`. `Err` is where a quote or pattern is left open.
pub(crate) fn tokens(src: &str) -> Result<Vec<Token<'_>>, usize> {
    let mut out: Vec<Token> = Vec::new();
    let mut chars = src.char_indices().peekable();
    while let Some(&(start, c)) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut end = start + c.len_utf8();
        if "{}(),=".contains(c) {
            chars.next();
        } else if src[start..].starts_with("!=") {
            chars.next();
            chars.next();
            end = start + 2;
        } else if c == '/' && out.last().is_some_and(|t| matches!(t.text, "=" | "!=")) {
            chars.next();
            let (i, _) = chars.find(|&(_, c)| c == '/').ok_or(start)?;
            end = i + 1;
        } else {
            while let Some(&(i, c)) = chars.peek() {
                if c.is_whitespace() || "{}(),=".contains(c) || src[i..].starts_with("!=") {
                    break;
                }
                chars.next();
                end = i + c.len_utf8();
                if c == '\'' || c == '"' {
                    let (j, _) = chars.find(|&(_, q)| q == c).ok_or(i)?;
                    end = j + 1;
                }
            }
        }
        out.push(Token {
            text: &src[start..end],
            at: start,
        });
    }
    Ok(out)
}

fn verb_rank(v: &str) -> Option<u8> {
    Some(match v.to_ascii_lowercase().as_str() {
        "inspect" => 1,
        "read" => 2,
        "use" => 3,
        "manage" => 4,
        _ => return None,
    })
}

fn unquoted(s: &str) -> String {
    s.replace(['\'', '"'], "")
}

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token<'a>>,
    at: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<Token<'a>> {
        self.toks.get(self.at).copied()
    }

    fn issue(&self) -> Error {
        match self.peek() {
            Some(t) => Error::Token(t.text.to_string(), t.at),
            None => Error::Token("<EOF>".to_string(), self.src.len()),
        }
    }

    fn eat(&mut self, word: &str) -> bool {
        let hit = self.peek().is_some_and(|t| t.is(word));
        self.at += usize::from(hit);
        hit
    }

    fn expect(&mut self, word: &str) -> Result<(), Error> {
        if self.eat(word) {
            Ok(())
        } else {
            Err(self.issue())
        }
    }

    /// One token that is not punctuation.
    fn word(&mut self) -> Result<&'a str, Error> {
        match self.peek() {
            Some(t) if !"{}(),=!=".contains(t.text) => {
                self.at += 1;
                Ok(t.text)
            }
            _ => Err(self.issue()),
        }
    }

    /// The words up to `,` or `to`, as names with spaces are written.
    fn name(&mut self) -> Result<String, Error> {
        let mut words = vec![self.word()?];
        while self.peek().is_some_and(|t| !t.is("to") && t.text != ",") {
            words.push(self.word()?);
        }
        Ok(words.join(" "))
    }

    fn subjects(&mut self) -> Result<Vec<Subject>, Error> {
        if self.eat("any-user") {
            return Ok(vec![Subject::AnyUser]);
        }
        if self.eat("any-group") {
            if self.eat("service") {
                self.name()?;
            }
            return Ok(vec![Subject::AnyGroup]);
        }
        let kind = ["group", "dynamic-group", "service", "resource"]
            .into_iter()
            .find(|k| self.eat(k))
            .ok_or_else(|| self.issue())?;
        let mut out = Vec::new();
        let mut by_id = false;
        loop {
            by_id = self.eat("id") || by_id;
            let name = self.name()?;
            let dynamic = kind == "dynamic-group";
            out.push(match kind {
                "service" | "resource" => Subject::Nobody,
                _ if by_id && dynamic => Subject::DynamicGroupId(name),
                _ if by_id => Subject::GroupId(name),
                _ => {
                    let name = unquoted(&name);
                    match name.split_once('/') {
                        Some((domain, _)) if !domain.eq_ignore_ascii_case("default") => {
                            Subject::Nobody
                        }
                        split => {
                            let name = split.map_or(name.as_str(), |(_, n)| n).to_string();
                            if dynamic {
                                Subject::DynamicGroup(name)
                            } else {
                                Subject::Group(name)
                            }
                        }
                    }
                }
            });
            if !self.eat(",") {
                return Ok(out);
            }
        }
    }

    fn action(&mut self) -> Result<Action, Error> {
        if self.eat("{") {
            let mut permissions = vec![self.word()?.to_string()];
            while self.eat(",") {
                permissions.push(self.word()?.to_string());
            }
            self.expect("}")?;
            return Ok(Action::Permissions(permissions));
        }
        let verb = self.word()?;
        let resource = self.word()?.to_ascii_lowercase();
        let rank = verb_rank(verb).ok_or_else(|| Error::Verb(verb.into(), resource.clone()))?;
        Ok(Action::Verb { rank, resource })
    }

    fn location(&mut self) -> Result<Location, Error> {
        if self.eat("tenancy") {
            return Ok(Location::Tenancy);
        }
        self.expect("compartment")?;
        if self.eat("id") {
            return Ok(Location::CompartmentId(self.word()?.to_string()));
        }
        Ok(Location::Compartment(unquoted(self.word()?)))
    }
}

pub fn parse(src: &str) -> Result<Statement, Error> {
    let toks = tokens(src).map_err(|at| Error::Token(src[at..].to_string(), at))?;
    let mut p = Parser { src, toks, at: 0 };
    let has = |p: &Parser, word: &str| p.toks.iter().any(|t| t.is(word));
    if p.eat("define") {
        p.word()?;
        p.word()?;
        p.expect("as")?;
        p.word()?;
        return match p.peek() {
            None => Ok(Statement::CrossTenancy),
            Some(_) => Err(Error::Trailing),
        };
    }
    let deny = p.eat("deny");
    let allow = !deny && p.eat("allow");
    if p.eat("endorse") || p.eat("admit") {
        // These have several shapes (`associate … with …`); none reaches anything here.
        return if has(&p, "to") {
            Ok(Statement::CrossTenancy)
        } else {
            p.at = p.toks.len();
            Err(p.issue())
        };
    }
    if !deny && !allow {
        return Err(p.issue());
    }
    let subjects = p.subjects()?;
    p.expect("to")?;
    let action = p.action()?;
    p.expect("in")?;
    let location = p.location()?;
    let condition = match p.peek() {
        None => None,
        Some(t) if t.is("where") => {
            let text = src[t.at + t.text.len()..].trim();
            if !conditions::well_formed(text) {
                p.at += 1;
                return Err(p.issue());
            }
            Some(text.to_string())
        }
        Some(_) => return Err(Error::Trailing),
    };
    Ok(Statement::Access(Access {
        deny,
        subjects,
        action,
        location,
        condition,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn access(s: &str) -> Access {
        match parse(s) {
            Ok(Statement::Access(a)) => a,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn statements() {
        let a = access("Allow group Devs to manage object-family in compartment app where request.region = 'iad'");
        assert_eq!(a.subjects, [Subject::Group("Devs".into())]);
        assert_eq!(
            a.action,
            Action::Verb {
                rank: 4,
                resource: "object-family".into()
            }
        );
        assert_eq!(a.location, Location::Compartment("app".into()));
        assert_eq!(a.condition.as_deref(), Some("request.region = 'iad'"));
        let a = access("deny group 'Default'/'My Admins', Other/x to {A_READ, B_READ} in tenancy");
        assert!(a.deny);
        assert_eq!(
            a.subjects,
            [Subject::Group("My Admins".into()), Subject::Nobody]
        );
        assert_eq!(
            a.action,
            Action::Permissions(vec!["A_READ".into(), "B_READ".into()])
        );
        assert_eq!(
            access("Allow group id g1, id g2 to read buckets in compartment id c").subjects,
            [Subject::GroupId("g1".into()), Subject::GroupId("g2".into())]
        );
        assert_eq!(
            parse("Deny endorse group X to manage all-resources in tenancy foo"),
            Ok(Statement::CrossTenancy)
        );
        assert_eq!(
            parse("Allow group A to manage buckets")
                .unwrap_err()
                .to_string(),
            "Failed to parse policy due to an issue with token: <EOF> at character: 31"
        );
        assert_eq!(
            parse("Allow group A to destroy buckets in tenancy").unwrap_err(),
            Error::Verb("destroy".into(), "buckets".into())
        );
        assert_eq!(
            parse("Allow group A to read buckets in tenancy extra"),
            Err(Error::Trailing)
        );
        for bad in [
            "Allow group 'A to read x in tenancy",
            "Allow group to read x in tenancy",
            "",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
