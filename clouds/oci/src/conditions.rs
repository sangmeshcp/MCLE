//! Conditions in OCI dynamic-group matching rules and policy `where` clauses.
//!
//! Grammar: `ANY {c, …}`, `ALL {c, …}`, or a single `variable op value`, where `op` is `=` or
//! `!=` and `value` is a quoted or bare string, or `/pattern/` with `*` wildcards. A variable can
//! have several values (`request.groups.id`); `=` holds when any of them matches and `!=` when
//! none does. A variable MCLE cannot resolve leaves its condition unknown: an allow then grants
//! nothing, as OCI declines it, and a deny stays in force.

use crate::statement::{tokens, Token};

/// Resolves a variable (`request.permission`, `instance.compartment.id`) to its values.
pub trait Vars {
    fn get(&self, name: &str) -> Option<Vec<String>>;
}

impl<F: Fn(&str) -> Option<Vec<String>>> Vars for F {
    fn get(&self, name: &str) -> Option<Vec<String>> {
        self(name)
    }
}

fn wildcard(pattern: &str, value: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern.eq_ignore_ascii_case(value);
    }
    let (p, v) = (pattern.to_ascii_lowercase(), value.to_ascii_lowercase());
    let parts: Vec<&str> = p.split('*').collect();
    let mut rest = v.as_str();
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else if let Some(at) = rest.find(part) {
            rest = &rest[at + part.len()..];
        } else {
            return false;
        }
    }
    true
}

/// `ANY`/`ALL` groups inside one another; each costs a stack frame.
const MAX_NESTING: usize = 32;

enum Cond<'a> {
    Any(Vec<Cond<'a>>),
    All(Vec<Cond<'a>>),
    Compare {
        name: &'a str,
        negate: bool,
        value: &'a str,
    },
    /// `in`, `before`, `after` and `between`: OCI syntax MCLE does not evaluate.
    Unjudged,
}

struct Parser<'a> {
    toks: Vec<Token<'a>>,
    at: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.toks.get(self.at).map(|t| t.text)
    }

    fn eat(&mut self, word: &str) -> bool {
        let hit = self.peek().is_some_and(|t| t.eq_ignore_ascii_case(word));
        self.at += usize::from(hit);
        hit
    }

    fn word(&mut self) -> Option<&'a str> {
        let t = self.peek().filter(|t| !"{}(),=!=".contains(*t))?;
        self.at += 1;
        Some(t)
    }

    fn list(&mut self, close: &str, depth: usize) -> Option<Vec<Cond<'a>>> {
        let mut out = Vec::new();
        loop {
            if self.eat(close) {
                return (!out.is_empty()).then_some(out);
            }
            out.push(self.cond(depth)?);
            if !self.eat(",") {
                return self.eat(close).then_some(out);
            }
        }
    }

    fn cond(&mut self, depth: usize) -> Option<Cond<'a>> {
        if depth == MAX_NESTING {
            return None;
        }
        let name = self.word()?;
        for (keyword, all) in [("any", false), ("all", true)] {
            if name.eq_ignore_ascii_case(keyword) && self.eat("{") {
                let parts = self.list("}", depth + 1)?;
                return Some(if all {
                    Cond::All(parts)
                } else {
                    Cond::Any(parts)
                });
            }
        }
        let negate = self.peek() == Some("!=");
        if self.eat("=") || self.eat("!=") {
            let value = self.word()?;
            return Some(Cond::Compare {
                name,
                negate,
                value,
            });
        }
        self.eat("not");
        if self.eat("in") {
            if !self.eat("(") {
                return None;
            }
            self.word()?;
            while self.eat(",") {
                self.word()?;
            }
            if !self.eat(")") {
                return None;
            }
        } else if self.eat("between") {
            self.word()?;
            if !self.eat("and") {
                return None;
            }
            self.word()?;
        } else if self.eat("before") || self.eat("after") {
            self.word()?;
        } else {
            return None;
        }
        Some(Cond::Unjudged)
    }
}

fn read(cond: &str) -> Option<Cond<'_>> {
    let mut p = Parser {
        toks: tokens(cond).ok()?,
        at: 0,
    };
    let out = p.cond(0)?;
    (p.at == p.toks.len()).then_some(out)
}

/// Whether `cond` is written in the condition syntax.
pub fn well_formed(cond: &str) -> bool {
    read(cond).is_some()
}

fn holds(cond: &Cond, vars: &dyn Vars) -> Option<bool> {
    match cond {
        Cond::Any(parts) => combine(parts, vars, true),
        Cond::All(parts) => combine(parts, vars, false),
        Cond::Unjudged => None,
        Cond::Compare {
            name,
            negate,
            value,
        } => {
            let (pattern, literal) =
                if value.len() >= 2 && value.starts_with('/') && value.ends_with('/') {
                    (true, &value[1..value.len() - 1])
                } else {
                    (false, value.trim_matches(['\'', '"']))
                };
            let actual = vars.get(&name.to_ascii_lowercase())?;
            let hit = actual.iter().any(|a| {
                if pattern {
                    wildcard(literal, a)
                } else {
                    a.eq_ignore_ascii_case(literal)
                }
            });
            Some(hit != *negate)
        }
    }
}

/// `ANY` when `decides` is `true`, `ALL` when it is `false`.
fn combine(parts: &[Cond], vars: &dyn Vars, decides: bool) -> Option<bool> {
    let mut out = Some(!decides);
    for part in parts {
        match holds(part, vars) {
            Some(v) if v == decides => return Some(decides),
            Some(_) => {}
            None => out = None,
        }
    }
    out
}

/// Whether `cond` is known to hold.
pub fn evaluate(cond: &str, vars: &dyn Vars) -> bool {
    judge(cond, vars) == Some(true)
}

/// Whether `cond` holds; `None` when MCLE can't parse or resolve enough of it to say.
pub fn judge(cond: &str, vars: &dyn Vars) -> Option<bool> {
    holds(&read(cond)?, vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(name: &str) -> Option<Vec<String>> {
        let v = |s: &[&str]| Some(s.iter().map(|x| x.to_string()).collect());
        match name {
            "instance.compartment.id" => v(&["ocid1.compartment.oc1..a"]),
            "request.groups.id" => v(&["g1", "g2"]),
            "target.bucket.name" => v(&["logs-2024"]),
            "tag.ops.env.value" => v(&["prod"]),
            _ => None,
        }
    }

    #[test]
    fn rules_and_where_clauses() {
        assert!(evaluate(
            "ALL {instance.compartment.id = 'ocid1.compartment.oc1..a'}",
            &vars
        ));
        assert!(evaluate(
            "Any {instance.id = 'x', tag.ops.env.value = 'prod'}",
            &vars
        ));
        assert!(!evaluate(
            "ALL {instance.compartment.id = 'ocid1.compartment.oc1..a', instance.id = 'x'}",
            &vars
        ));
        assert!(evaluate("target.bucket.name = /logs-*/", &vars));
        assert!(evaluate("target.bucket.name != 'other'", &vars));
        assert!(evaluate("request.groups.id = 'g2'", &vars));
        assert!(!evaluate("request.groups.id != 'g2'", &vars));
        assert!(!evaluate("request.region = 'iad'", &vars));
        assert_eq!(judge("target.bucket.name = 'x'", &vars), Some(false));
        for unknown in [
            "request.region = 'iad'",
            "request.utc-timestamp before '2000-01-01T00:00Z'",
            "any {target.bucket.name = 'x', request.region = 'iad'}",
            "all {target.bucket.name = 'logs-2024', request.region = 'iad'}",
            "all {",
        ] {
            assert_eq!(judge(unknown, &vars), None, "{unknown}");
        }
        let decided = "all {request.region = 'iad', target.bucket.name = 'x'}";
        assert_eq!(judge(decided, &vars), Some(false));
        let nest = |n: usize| {
            format!(
                "{}target.bucket.name!='a'{}",
                "all{".repeat(n),
                "}".repeat(n)
            )
        };
        assert!(!evaluate(&nest(100_000), &vars));
        assert!(evaluate(&nest(31), &vars));
        assert!(evaluate(
            "ANY {ALL {request.groups.id = 'g1', target.bucket.name = 'logs-2024'}, instance.id = 'y'}",
            &vars
        ));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn deeply_nested_conditions_never_hold() {
        let vars = |_: &str| Some(vec!["a".to_string()]);
        let nest = |n: usize| format!("{}x='a'{}", "ALL{".repeat(n), "}".repeat(n));
        // Too deep to judge is unknown, not false: a deny statement with it stays in force.
        assert_eq!(super::judge(&nest(100_000), &vars), None);
        assert!(super::evaluate(&nest(31), &vars));
    }
}
