//! Azure ABAC conditions (conditionVersion 2.0) on role and deny assignments.
//!
//! Supported: `AND`/`&&`, `OR`/`||`, `NOT`/`!`, parentheses, `ActionMatches{…}`,
//! `SubOperationMatches{…}`, `@Resource`/`@Request` attributes that name a segment of the
//! request's resource ID (`…/containers:name`, `…/blobs:path`), `@Environment[UtcNow]`, and the
//! String*, DateTime* and Bool* operators with single values or `{'a', 'b'}` sets. An attribute
//! MCLE can't resolve (tags, custom security attributes) makes its comparison unknown, which
//! neither `NOT` nor anything else turns into a yes or a no.

use mcle_sdk::util::glob_match;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub struct Env<'a> {
    pub action: &'a str,
    /// ARM resource ID of the target (`…/containers/c/blobs/a/b.txt`).
    pub id: &'a str,
    pub now: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Open,
    Close,
    And,
    Or,
    Not,
    Str(String),
    Set(Vec<String>),
    Attr(String),
    Word(String),
}

fn strings(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(a) = rest.find('\'') {
        let Some(b) = rest[a + 1..].find('\'') else {
            break;
        };
        out.push(rest[a + 1..a + 1 + b].to_string());
        rest = &rest[a + b + 2..];
    }
    out
}

fn lex(src: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let until = |i: usize, end: char| c[i..].iter().position(|&x| x == end).map(|p| i + p);
    while i < c.len() {
        match c[i] {
            x if x.is_whitespace() => i += 1,
            '(' => {
                out.push(Tok::Open);
                i += 1;
            }
            ')' => {
                out.push(Tok::Close);
                i += 1;
            }
            '!' => {
                out.push(Tok::Not);
                i += 1;
            }
            '&' if c.get(i + 1) == Some(&'&') => {
                out.push(Tok::And);
                i += 2;
            }
            '|' if c.get(i + 1) == Some(&'|') => {
                out.push(Tok::Or);
                i += 2;
            }
            '\'' => {
                let end = until(i + 1, '\'')?;
                out.push(Tok::Str(c[i + 1..end].iter().collect()));
                i = end + 1;
            }
            '{' => {
                let end = until(i, '}')?;
                out.push(Tok::Set(strings(&c[i + 1..end].iter().collect::<String>())));
                i = end + 1;
            }
            '@' => {
                let end = until(i, ']')?;
                out.push(Tok::Attr(c[i + 1..end + 1].iter().collect()));
                i = end + 1;
            }
            _ => {
                let start = i;
                while i < c.len() && !c[i].is_whitespace() && !"(){}'!@".contains(c[i]) {
                    i += 1;
                }
                let w: String = c[start..i].iter().collect();
                out.push(match w.to_ascii_uppercase().as_str() {
                    "AND" => Tok::And,
                    "OR" => Tok::Or,
                    "NOT" => Tok::Not,
                    _ => Tok::Word(w),
                });
            }
        }
    }
    Some(out)
}

/// `None` is unknown.
type Truth = Option<bool>;

fn either(a: Truth, b: Truth) -> Truth {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

fn both(a: Truth, b: Truth) -> Truth {
    either(a.map(|v| !v), b.map(|v| !v)).map(|v| !v)
}

struct Parser<'a, 'e> {
    toks: Vec<Tok>,
    at: usize,
    nesting: usize,
    env: &'a Env<'e>,
}

/// `NOT` and parentheses inside one another; each costs a stack frame.
const MAX_NESTING: usize = 64;

impl Parser<'_, '_> {
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.at).cloned();
        self.at += 1;
        t
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn or(&mut self) -> Option<Truth> {
        let mut v = self.and()?;
        while self.peek() == Some(&Tok::Or) {
            self.at += 1;
            v = either(v, self.and()?);
        }
        Some(v)
    }

    fn and(&mut self) -> Option<Truth> {
        let mut v = self.unary()?;
        while self.peek() == Some(&Tok::And) {
            self.at += 1;
            v = both(v, self.unary()?);
        }
        Some(v)
    }

    /// Every recursion in this grammar passes through here.
    fn unary(&mut self) -> Option<Truth> {
        if self.nesting == MAX_NESTING {
            return None;
        }
        self.nesting += 1;
        let out = self.primary();
        self.nesting -= 1;
        out
    }

    fn primary(&mut self) -> Option<Truth> {
        match self.next()? {
            Tok::Not => Some(self.unary()?.map(|v| !v)),
            Tok::Open => {
                let v = self.or()?;
                (self.next()? == Tok::Close).then_some(v)
            }
            Tok::Word(w) if w.eq_ignore_ascii_case("ActionMatches") => match self.next()? {
                Tok::Set(p) => Some(Some(p.iter().any(|p| like(p, self.env.action, true)))),
                _ => None,
            },
            Tok::Word(w) if w.eq_ignore_ascii_case("SubOperationMatches") => match self.next()? {
                Tok::Set(_) => Some(None),
                _ => None,
            },
            Tok::Attr(a) => {
                let Tok::Word(op) = self.next()? else {
                    return None;
                };
                let values = match self.next()? {
                    Tok::Str(s) => vec![s],
                    Tok::Set(s) => s,
                    Tok::Word(w) => vec![w],
                    _ => return None,
                };
                Some(compare(attribute(&a, self.env).as_deref(), &op, &values))
            }
            _ => None,
        }
    }
}

/// Whether `cond` is known to hold for `env`.
pub fn evaluate(cond: &str, env: &Env) -> bool {
    judge(cond, env) == Some(true)
}

/// Whether `cond` holds for `env`; `None` when MCLE can't parse or resolve enough of it to say.
pub fn judge(cond: &str, env: &Env) -> Option<bool> {
    let mut p = Parser {
        toks: lex(cond)?,
        at: 0,
        nesting: 0,
        env,
    };
    p.or().filter(|_| p.at == p.toks.len()).flatten()
}

/// `*` and `?` wildcards.
fn like(pattern: &str, value: &str, ignore_case: bool) -> bool {
    if ignore_case {
        glob_match(&pattern.to_lowercase(), &value.to_lowercase())
    } else {
        glob_match(pattern, value)
    }
}

/// The value of `Resource[Microsoft.Storage/…/containers:name]` and friends.
fn attribute(attr: &str, env: &Env) -> Option<String> {
    let (source, rest) = attr.split_once('[')?;
    let name = rest.strip_suffix(']')?;
    match source {
        "Environment" if name.eq_ignore_ascii_case("UtcNow") => env.now.format(&Rfc3339).ok(),
        "Environment" if name.eq_ignore_ascii_case("isPrivateLink") => Some("false".into()),
        "Resource" | "Request" => {
            let (ty, field) = name.rsplit_once(':')?;
            let last = ty.rsplit('/').next()?.to_ascii_lowercase();
            let lower = env.id.to_ascii_lowercase();
            let at = lower.find(&format!("/{last}/"))? + last.len() + 2;
            let tail = &env.id[at..];
            match field {
                "path" if last == "blobs" => Some(tail.to_string()),
                "name" => Some(tail.split('/').next()?.to_string()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn compare(actual: Option<&str>, op: &str, values: &[String]) -> Truth {
    let actual = actual?;
    let op = op.rsplit(':').next().unwrap_or(op).to_ascii_lowercase();
    let (negate, base) = match op.replacen("not", "", 1) {
        b if b != op => (true, b),
        _ => (false, op.clone()),
    };
    let ic = base.ends_with("ignorecase");
    let base = base.trim_end_matches("ignorecase");
    let eq = |a: &str, b: &str| {
        if ic {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let known = [
        "stringequals",
        "stringlike",
        "stringstartswith",
        "boolequals",
        "datetimeequals",
        "datetimegreaterthan",
        "datetimegreaterthanequals",
        "datetimelessthan",
        "datetimelessthanequals",
    ];
    if !known.contains(&base) {
        return None;
    }
    let time = |s: &str| OffsetDateTime::parse(s, &Rfc3339).ok();
    let one = |v: &String| match base {
        "stringequals" => eq(actual, v),
        "stringlike" => like(v, actual, ic),
        "stringstartswith" => {
            if ic {
                actual.to_lowercase().starts_with(&v.to_lowercase())
            } else {
                actual.starts_with(v.as_str())
            }
        }
        "boolequals" => actual.eq_ignore_ascii_case(v),
        "datetimeequals"
        | "datetimegreaterthan"
        | "datetimegreaterthanequals"
        | "datetimelessthan"
        | "datetimelessthanequals" => match (time(actual), time(v)) {
            (Some(a), Some(b)) => match base {
                "datetimeequals" => a == b,
                "datetimegreaterthan" => a > b,
                "datetimegreaterthanequals" => a >= b,
                "datetimelessthan" => a < b,
                _ => a <= b,
            },
            _ => false,
        },
        _ => false,
    };
    Some(values.iter().any(one) != negate)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const ID: &str = "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Storage/storageAccounts/acct/blobServices/default/containers/logs/blobs/2024/a.txt";

    fn env(action: &str) -> Env<'_> {
        Env {
            action,
            id: ID,
            now: OffsetDateTime::parse("2025-01-01T00:00:00Z", &Rfc3339).unwrap(),
        }
    }

    fn holds(cond: &str, env: &Env) -> bool {
        super::evaluate(cond, env)
    }

    #[test]
    fn container_and_path_conditions() {
        let read = "Microsoft.Storage/storageAccounts/blobServices/containers/blobs/read";
        let cond = "((!(ActionMatches{'Microsoft.Storage/storageAccounts/blobServices/containers/blobs/read'})) OR (@Resource[Microsoft.Storage/storageAccounts/blobServices/containers:name] StringEquals 'logs'))";
        assert!(holds(cond, &env(read)));
        assert!(!holds(&cond.replace("'logs'", "'other'"), &env(read)));
        assert!(holds(
            &cond.replace("'logs'", "'other'"),
            &env("Microsoft.Storage/storageAccounts/blobServices/containers/blobs/write")
        ));
        assert!(holds(
            "@Resource[Microsoft.Storage/storageAccounts/blobServices/containers/blobs:path] StringLike '2024/*'",
            &env(read)
        ));
        assert!(holds(
            "@Resource[Microsoft.Storage/storageAccounts:name] ForAnyOfAnyValues:StringEqualsIgnoreCase {'ACCT', 'b'}",
            &env(read)
        ));
        assert!(holds(
            "@Resource[Microsoft.Storage/storageAccounts/blobServices/containers:name] StringNotEquals 'x' && @Environment[UtcNow] DateTimeLessThan '2026-01-01T00:00:00.000Z'",
            &env(read)
        ));
        assert!(!holds(
            "@Resource[Microsoft.Storage/storageAccounts/blobServices/containers/blobs/tags:k<$key_case_sensitive$>] StringEquals 'v'",
            &env(read)
        ));
        assert!(!holds("(unbalanced", &env(read)));
    }

    #[test]
    fn what_cannot_be_judged_stays_unknown_under_not() {
        let tag = "@Resource[Microsoft.Storage/storageAccounts/blobServices/containers/blobs/tags:k] StringEquals 'v'";
        let read = env("Microsoft.Storage/storageAccounts/blobServices/containers/blobs/read");
        assert_eq!(judge(&format!("!({tag})"), &read), None);
        assert_eq!(
            judge(
                &format!("NOT SubOperationMatches{{'Blob.List'}} AND {tag}"),
                &read
            ),
            None
        );
        assert_eq!(
            judge(&format!("{tag} OR ActionMatches{{'*/read'}}"), &read),
            Some(true)
        );
        assert_eq!(judge("@Environment[UtcNow] NumericEquals '1'", &read), None);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn deeply_nested_conditions_never_hold() {
        let env = super::Env {
            action: "a",
            id: "/x",
            now: time::OffsetDateTime::UNIX_EPOCH,
        };
        for open in ["!", "("] {
            let deep = format!("{}ActionMatches{{'a'}}", open.repeat(100_000));
            // Too deep to judge is unknown, so it cannot lift a deny under `NOT`.
            assert_eq!(super::judge(&deep, &env), None);
            assert_eq!(super::judge(&open.repeat(100_000), &env), None);
        }
        let ok = format!("{}ActionMatches{{'a'}}{}", "(".repeat(63), ")".repeat(63));
        assert!(super::evaluate(&ok, &env));
    }
}
