//! CouchDB collation and Mango selectors over JSON documents.

use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BTreeSet;

fn type_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(false) => 1,
        Value::Bool(true) => 2,
        Value::Number(_) => 3,
        Value::String(_) => 4,
        Value::Array(_) => 5,
        Value::Object(_) => 6,
    }
}

/// CouchDB's view collation: null, false, true, numbers, strings, arrays, objects. Strings
/// compare case-insensitively first, lowercase before uppercase on ties, as ICU does.
pub fn collate(a: &Value, b: &Value) -> Ordering {
    let (ra, rb) = (type_rank(a), type_rank(b));
    if ra != rb {
        return ra.cmp(&rb);
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&y.as_f64().unwrap_or(0.0)),
        (Value::String(x), Value::String(y)) => x
            .to_lowercase()
            .cmp(&y.to_lowercase())
            .then_with(|| y.cmp(x)),
        (Value::Array(x), Value::Array(y)) => {
            for (p, q) in x.iter().zip(y) {
                let o = collate(p, q);
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        (Value::Object(x), Value::Object(y)) => {
            for ((k1, v1), (k2, v2)) in x.iter().zip(y) {
                let o = k1.cmp(k2).then_with(|| collate(v1, v2));
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        _ => Ordering::Equal,
    }
}

/// A dotted field path; `\.` keeps a literal dot.
pub fn path(field: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => cur.extend(chars.next()),
            '.' => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

pub fn get<'a>(doc: &'a Value, field: &str) -> Option<&'a Value> {
    path(field).iter().try_fold(doc, |v, seg| v.get(seg))
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn is_operator_object(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| !o.is_empty() && o.keys().all(|k| k.starts_with('$')))
}

/// Checks a selector's operators before it is used.
pub fn validate(sel: &Value) -> Result<(), String> {
    let Some(o) = sel.as_object() else {
        return Err("Selector must be a JSON object".into());
    };
    for (k, v) in o {
        match k.as_str() {
            "$and" | "$or" | "$nor" => {
                for s in v.as_array().ok_or(format!("{k} requires an array"))? {
                    validate(s)?;
                }
            }
            "$not" => validate(v)?,
            k if k.starts_with('$') => return Err(format!("Invalid operator: {k}")),
            _ if is_operator_object(v) => {
                for (op, arg) in v.as_object().into_iter().flatten() {
                    check_op(op, arg)?;
                }
            }
            _ if v.is_object() => validate(v)?,
            _ => {}
        }
    }
    Ok(())
}

fn check_op(op: &str, arg: &Value) -> Result<(), String> {
    match op {
        "$lt" | "$lte" | "$eq" | "$ne" | "$gte" | "$gt" => Ok(()),
        "$exists" if arg.is_boolean() => Ok(()),
        "$type" if arg.is_string() => Ok(()),
        "$in" | "$nin" | "$all" if arg.is_array() => Ok(()),
        "$size" if arg.is_u64() => Ok(()),
        "$mod" if arg.as_array().is_some_and(|a| a.len() == 2) => Ok(()),
        "$regex" => arg
            .as_str()
            .ok_or_else(|| "$regex requires a string".to_string())
            .and_then(|s| Regex::new(s).map(|_| ())),
        "$elemMatch" | "$allMatch" | "$keyMapMatch" => {
            let combinators = ["$and", "$or", "$nor", "$not"];
            match arg.as_object() {
                Some(o)
                    if is_operator_object(arg)
                        && !o.keys().any(|k| combinators.contains(&k.as_str())) =>
                {
                    o.iter().try_for_each(|(op, a)| check_op(op, a))
                }
                _ => validate(arg),
            }
        }
        "$not" => {
            for (o, a) in arg.as_object().into_iter().flatten() {
                check_op(o, a)?;
            }
            Ok(())
        }
        _ => Err(format!("Invalid operator: {op}")),
    }
}

pub fn matches(sel: &Value, doc: &Value) -> bool {
    sel.as_object()
        .into_iter()
        .flatten()
        .all(|(k, v)| match k.as_str() {
            "$and" => v.as_array().into_iter().flatten().all(|s| matches(s, doc)),
            "$or" => v.as_array().into_iter().flatten().any(|s| matches(s, doc)),
            "$nor" => !v.as_array().into_iter().flatten().any(|s| matches(s, doc)),
            "$not" => !matches(v, doc),
            field => field_matches(get(doc, field), v),
        })
}

fn field_matches(val: Option<&Value>, cond: &Value) -> bool {
    if is_operator_object(cond) {
        return cond
            .as_object()
            .into_iter()
            .flatten()
            .all(|(op, arg)| op_matches(val, op, arg));
    }
    if let Some(o) = cond.as_object().filter(|o| !o.is_empty()) {
        return o.iter().all(|(k, c)| match k.as_str() {
            "$and" | "$or" | "$nor" | "$not" => {
                val.is_some_and(|v| matches(&serde_json::json!({k: c}), v))
            }
            _ => field_matches(val.and_then(|v| get(v, k)), c),
        });
    }
    op_matches(val, "$eq", cond)
}

fn op_matches(val: Option<&Value>, op: &str, arg: &Value) -> bool {
    if op == "$exists" {
        return val.is_some() == arg.as_bool().unwrap_or(true);
    }
    let Some(v) = val else { return false };
    let cmp = || collate(v, arg);
    match op {
        "$eq" => cmp() == Ordering::Equal,
        "$ne" => cmp() != Ordering::Equal,
        "$lt" => cmp() == Ordering::Less,
        "$lte" => cmp() != Ordering::Greater,
        "$gt" => cmp() == Ordering::Greater,
        "$gte" => cmp() != Ordering::Less,
        "$type" => arg.as_str() == Some(type_name(v)),
        "$in" => arg.as_array().into_iter().flatten().any(|a| {
            collate(v, a) == Ordering::Equal
                || v.as_array()
                    .is_some_and(|e| e.iter().any(|x| collate(x, a) == Ordering::Equal))
        }),
        "$nin" => !arg.as_array().into_iter().flatten().any(|a| {
            collate(v, a) == Ordering::Equal
                || v.as_array()
                    .is_some_and(|e| e.iter().any(|x| collate(x, a) == Ordering::Equal))
        }),
        "$size" => v.as_array().map(|a| a.len() as u64) == arg.as_u64(),
        "$mod" => {
            let (Some(d), Some(r)) = (arg[0].as_i64(), arg[1].as_i64()) else {
                return false;
            };
            d != 0 && v.as_i64().is_some_and(|n| n % d == r)
        }
        "$regex" => v.as_str().is_some_and(|s| {
            Regex::new(arg.as_str().unwrap_or_default()).is_ok_and(|r| r.is_match(s))
        }),
        "$all" => v.as_array().is_some_and(|items| {
            arg.as_array()
                .into_iter()
                .flatten()
                .all(|a| items.iter().any(|x| collate(x, a) == Ordering::Equal))
        }),
        "$elemMatch" => v
            .as_array()
            .is_some_and(|items| items.iter().any(|x| elem_matches(arg, x))),
        "$allMatch" => v
            .as_array()
            .is_some_and(|items| !items.is_empty() && items.iter().all(|x| elem_matches(arg, x))),
        "$keyMapMatch" => v.as_object().is_some_and(|o| {
            o.keys()
                .any(|k| elem_matches(arg, &Value::String(k.clone())))
        }),
        "$not" => !field_matches(Some(v), arg),
        _ => false,
    }
}

/// An element selector is either operators on the element or a selector over it.
fn elem_matches(sel: &Value, elem: &Value) -> bool {
    if is_operator_object(sel)
        && sel.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| !matches!(k.as_str(), "$and" | "$or" | "$nor" | "$not"))
        })
    {
        return field_matches(Some(elem), sel);
    }
    matches(sel, elem)
}

/// A small regular expression engine: literals, `.`, classes, `\d \w \s`, anchors, the
/// `* + ?` quantifiers, groups with alternation, and a leading `(?i)`.
pub struct Regex {
    node: Node,
    anchored: bool,
    ci: bool,
}

#[derive(Clone, Debug)]
enum Node {
    Char(char),
    Any,
    Class(Vec<(char, char)>, bool),
    Start,
    End,
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Repeat(Box<Node>, usize, usize),
}

impl Regex {
    pub fn new(src: &str) -> Result<Regex, String> {
        let (src, ci) = match src.strip_prefix("(?i)") {
            Some(s) => (s, true),
            None => (src, false),
        };
        let chars: Vec<char> = src.chars().collect();
        let mut pos = 0;
        if chars.len() > MAX_PATTERN {
            return Err("Invalid regular expression: too long".into());
        }
        let node = parse_alt(&chars, &mut pos, 0)?;
        if pos != chars.len() {
            return Err(format!("Invalid regular expression: {src}"));
        }
        Ok(Regex {
            node,
            anchored: false,
            ci,
        })
    }

    pub fn is_match(&self, s: &str) -> bool {
        let text: Vec<char> = if self.ci {
            s.to_lowercase().chars().collect()
        } else {
            s.chars().collect()
        };
        let starts = if self.anchored { 0..=0 } else { 0..=text.len() };
        !ends(&self.node, &text, &starts.collect(), self.ci).is_empty()
    }
}

/// Patterns come from requests: their length and group nesting are bounded.
const MAX_PATTERN: usize = 1000;
const MAX_GROUPS: usize = 32;

fn parse_alt(c: &[char], pos: &mut usize, depth: usize) -> Result<Node, String> {
    if depth > MAX_GROUPS {
        return Err("Invalid regular expression: nested too deeply".into());
    }
    let mut alts = vec![parse_seq(c, pos, depth)?];
    while *pos < c.len() && c[*pos] == '|' {
        *pos += 1;
        alts.push(parse_seq(c, pos, depth)?);
    }
    Ok(if alts.len() == 1 {
        alts.remove(0)
    } else {
        Node::Alt(alts)
    })
}

fn parse_seq(c: &[char], pos: &mut usize, depth: usize) -> Result<Node, String> {
    let mut items = Vec::new();
    while *pos < c.len() && c[*pos] != '|' && c[*pos] != ')' {
        let atom = match c[*pos] {
            '(' => {
                *pos += 1;
                if c.get(*pos) == Some(&'?') && c.get(*pos + 1) == Some(&':') {
                    *pos += 2;
                }
                let n = parse_alt(c, pos, depth + 1)?;
                if c.get(*pos) != Some(&')') {
                    return Err("Invalid regular expression: missing )".into());
                }
                *pos += 1;
                n
            }
            '[' => {
                *pos += 1;
                let neg = c.get(*pos) == Some(&'^');
                if neg {
                    *pos += 1;
                }
                let mut ranges = Vec::new();
                while *pos < c.len() && c[*pos] != ']' {
                    let a = if c[*pos] == '\\' {
                        *pos += 1;
                        match c.get(*pos) {
                            Some('d') => {
                                ranges.push(('0', '9'));
                                *pos += 1;
                                continue;
                            }
                            Some(&x) => x,
                            None => return Err("Invalid regular expression".into()),
                        }
                    } else {
                        c[*pos]
                    };
                    *pos += 1;
                    if c.get(*pos) == Some(&'-') && c.get(*pos + 1).is_some_and(|x| *x != ']') {
                        ranges.push((a, c[*pos + 1]));
                        *pos += 2;
                    } else {
                        ranges.push((a, a));
                    }
                }
                if c.get(*pos) != Some(&']') {
                    return Err("Invalid regular expression: missing ]".into());
                }
                *pos += 1;
                Node::Class(ranges, neg)
            }
            '\\' => {
                *pos += 1;
                let e = *c.get(*pos).ok_or("Invalid regular expression")?;
                *pos += 1;
                match e {
                    'd' => Node::Class(vec![('0', '9')], false),
                    'D' => Node::Class(vec![('0', '9')], true),
                    'w' => Node::Class(word(), false),
                    'W' => Node::Class(word(), true),
                    's' => Node::Class(vec![(' ', ' '), ('\t', '\r')], false),
                    'S' => Node::Class(vec![(' ', ' '), ('\t', '\r')], true),
                    x => Node::Char(x),
                }
            }
            '.' => {
                *pos += 1;
                Node::Any
            }
            '^' => {
                *pos += 1;
                Node::Start
            }
            '$' => {
                *pos += 1;
                Node::End
            }
            '*' | '+' | '?' => return Err("Invalid regular expression: nothing to repeat".into()),
            x => {
                *pos += 1;
                Node::Char(x)
            }
        };
        let atom = match c.get(*pos) {
            Some('*') => Node::Repeat(Box::new(atom), 0, usize::MAX),
            Some('+') => Node::Repeat(Box::new(atom), 1, usize::MAX),
            Some('?') => Node::Repeat(Box::new(atom), 0, 1),
            _ => {
                items.push(atom);
                continue;
            }
        };
        *pos += 1;
        if c.get(*pos) == Some(&'?') {
            *pos += 1;
        }
        items.push(atom);
    }
    Ok(Node::Seq(items))
}

fn word() -> Vec<(char, char)> {
    vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')]
}

fn class_hit(ranges: &[(char, char)], neg: bool, ch: char, ci: bool) -> bool {
    let test = |x: char| ranges.iter().any(|(a, b)| *a <= x && x <= *b);
    let hit = test(ch) || (ci && ch.to_uppercase().any(test));
    hit != neg
}

/// The positions where `n` can end, starting from any of `from`. Working on sets of positions
/// instead of backtracking keeps the time polynomial and the stack independent of the value.
fn ends(n: &Node, t: &[char], from: &BTreeSet<usize>, ci: bool) -> BTreeSet<usize> {
    let step = |hit: &dyn Fn(char) -> bool| {
        from.iter()
            .filter(|i| t.get(**i).is_some_and(|c| hit(*c)))
            .map(|i| i + 1)
            .collect()
    };
    match n {
        Node::Char(c) => {
            let c = if ci {
                c.to_lowercase().next().unwrap_or(*c)
            } else {
                *c
            };
            step(&|x| x == c)
        }
        Node::Any => step(&|x| x != '\n'),
        Node::Class(r, neg) => step(&|x| class_hit(r, *neg, x, ci)),
        Node::Start => from.iter().copied().filter(|i| *i == 0).collect(),
        Node::End => from.iter().copied().filter(|i| *i == t.len()).collect(),
        Node::Seq(items) => items.iter().fold(from.clone(), |at, n| ends(n, t, &at, ci)),
        Node::Alt(alts) => alts.iter().flat_map(|a| ends(a, t, from, ci)).collect(),
        Node::Repeat(inner, min, max) => {
            let mut reached = if *min == 0 {
                from.clone()
            } else {
                BTreeSet::new()
            };
            let mut frontier = from.clone();
            let mut rounds = 0;
            while rounds < *max && !frontier.is_empty() {
                frontier = ends(inner, t, &frontier, ci)
                    .difference(&reached)
                    .copied()
                    .collect();
                reached.extend(&frontier);
                rounds += 1;
            }
            reached
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selectors_and_regex() {
        let d = json!({"a": 3, "b": {"c": "Hello"}, "tags": ["x", "y"]});
        assert!(matches(
            &json!({"a": {"$gt": 2}, "b.c": {"$regex": "^H.l+o$"}}),
            &d
        ));
        assert!(matches(&json!({"b": {"c": "Hello"}}), &d));
        assert!(matches(&json!({"tags": {"$elemMatch": {"$eq": "y"}}}), &d));
        assert!(matches(
            &json!({"$or": [{"a": 1}, {"tags": {"$all": ["x"]}}]}),
            &d
        ));
        assert!(!matches(&json!({"missing": {"$ne": 1}}), &d));
        assert!(Regex::new("(?i)^ab(c|d)+$").unwrap().is_match("ABCDC"));
        assert!(!Regex::new("^a[0-9]?b").unwrap().is_match("a12b"));
        assert_eq!(collate(&json!("a"), &json!("B")), Ordering::Less);
        assert_eq!(collate(&json!(true), &json!(1)), Ordering::Less);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn deep_and_slow_patterns() {
        assert!(super::Regex::new(&"(".repeat(100_000)).is_err());
        let re = |p: &str| super::Regex::new(p).unwrap();
        let long = "a".repeat(100_000);
        assert!(re("^a*$").is_match(&long));
        assert!(!re("^(a*)*b$").is_match(&"a".repeat(2_000)));
        assert!(re("(ab|a)+?c").is_match("xxaabacx"));
    }
}
