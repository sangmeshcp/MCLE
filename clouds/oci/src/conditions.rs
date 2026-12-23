//! Conditions in OCI dynamic-group matching rules and policy `where` clauses.
//!
//! Grammar: `ANY {c, …}`, `ALL {c, …}`, or a single `variable op value`, where `op` is `=` or
//! `!=` and `value` is a quoted or bare string, or `/pattern/` with `*` wildcards. A variable can
//! have several values (`request.groups.id`); `=` holds when any of them matches and `!=` when
//! none does. A variable that doesn't apply to the request makes its condition false, as in OCI.

/// Resolves a variable (`request.permission`, `instance.compartment.id`) to its values.
pub trait Vars {
    fn get(&self, name: &str) -> Option<Vec<String>>;
}

impl<F: Fn(&str) -> Option<Vec<String>>> Vars for F {
    fn get(&self, name: &str) -> Option<Vec<String>> {
        self(name)
    }
}

fn split_top(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None, 0);
    for (i, c) in body.char_indices() {
        match c {
            '\'' | '"' if quote.is_none() => quote = Some(c),
            q if quote == Some(q) => quote = None,
            '{' if quote.is_none() => depth += 1,
            '}' if quote.is_none() => depth -= 1,
            ',' if quote.is_none() && depth == 0 => {
                out.push(body[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(body[start..].trim());
    out.into_iter().filter(|s| !s.is_empty()).collect()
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

/// Whether `cond` holds. Unparseable conditions don't.
pub fn evaluate(cond: &str, vars: &dyn Vars) -> bool {
    evaluate_at(cond, vars, 0)
}

fn evaluate_at(cond: &str, vars: &dyn Vars, depth: usize) -> bool {
    if depth == MAX_NESTING {
        return false;
    }
    let c = cond.trim();
    let upper = c.to_ascii_uppercase();
    for (kw, all) in [("ANY", false), ("ALL", true)] {
        if let Some(rest) = upper.strip_prefix(kw) {
            let rest = rest.trim_start();
            if rest.starts_with('{') && c.ends_with('}') {
                let body = &c[c.len() - rest.len() + 1..c.len() - 1];
                let parts = split_top(body);
                return if all {
                    !parts.is_empty() && parts.iter().all(|p| evaluate_at(p, vars, depth + 1))
                } else {
                    parts.iter().any(|p| evaluate_at(p, vars, depth + 1))
                };
            }
        }
    }
    let (name, negate, value) = match (c.find("!="), c.find('=')) {
        (Some(i), _) => (&c[..i], true, &c[i + 2..]),
        (None, Some(i)) => (&c[..i], false, &c[i + 1..]),
        _ => return false,
    };
    let value = value.trim();
    let (pattern, literal) = if value.len() >= 2 && value.starts_with('/') && value.ends_with('/') {
        (true, &value[1..value.len() - 1])
    } else {
        (false, value.trim_matches(['\'', '"']))
    };
    let Some(actual) = vars.get(&name.trim().to_ascii_lowercase()) else {
        return false;
    };
    let hit = actual.iter().any(|a| {
        if pattern {
            wildcard(literal, a)
        } else {
            a.eq_ignore_ascii_case(literal)
        }
    });
    hit != negate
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
        assert!(!super::evaluate(&nest(100_000), &vars));
        assert!(super::evaluate(&nest(31), &vars));
    }
}
