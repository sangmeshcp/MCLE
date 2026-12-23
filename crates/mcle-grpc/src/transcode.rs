//! `google.api.http`: from a request message (as proto3 JSON) to verb, path, query and body.

use mcle_sdk::util::percent_encode;
use prost_reflect::{DynamicMessage, Kind, MessageDescriptor, Value as Proto};
use serde_json::Value;

#[derive(Debug, PartialEq)]
pub struct RestCall {
    pub verb: String,
    pub path: String,
    pub query: String,
    pub body: Option<Value>,
}

#[derive(Debug, PartialEq)]
enum Segment {
    Literal(String),
    /// A field path and the pattern its value must match.
    Variable(Vec<String>, String),
}

pub(crate) struct Rule {
    verb: String,
    template: Vec<Segment>,
    body: String,
}

fn parse_template(path: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}').map(|c| c + open) else {
            break;
        };
        out.push(Segment::Literal(rest[..open].to_string()));
        let variable = &rest[open + 1..close];
        let (field, pattern) = variable.split_once('=').unwrap_or((variable, "*"));
        let field = field.split('.').map(str::to_string).collect();
        out.push(Segment::Variable(field, pattern.to_string()));
        rest = &rest[close + 1..];
    }
    out.push(Segment::Literal(rest.to_string()));
    out
}

fn matches(pattern: &str, value: &str) -> bool {
    let mut values = value.split('/');
    for p in pattern.split('/') {
        match p {
            "**" => return true,
            "*" => {
                if values.next().is_none_or(str::is_empty) {
                    return false;
                }
            }
            literal => {
                if values.next() != Some(literal) {
                    return false;
                }
            }
        }
    }
    values.next().is_none()
}

/// The JSON member names along a field path written with proto names.
fn json_path(message: &MessageDescriptor, field: &[String]) -> Option<Vec<String>> {
    let mut message = message.clone();
    let mut out = Vec::new();
    for (i, name) in field.iter().enumerate() {
        let f = message.get_field_by_name(name)?;
        out.push(f.json_name().to_string());
        if i + 1 < field.len() {
            match f.kind() {
                Kind::Message(m) => message = m,
                _ => return None,
            }
        }
    }
    Some(out)
}

fn take(json: &mut Value, path: &[String]) -> Option<Value> {
    let (last, parents) = path.split_last()?;
    let mut at = json;
    for p in parents {
        at = at.get_mut(p)?;
    }
    at.as_object_mut()?.remove(last)
}

fn query_pairs(prefix: &str, v: &Value, out: &mut Vec<String>) {
    let scalar = |s: &str| format!("{}={}", percent_encode(prefix), percent_encode(s));
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                let name = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                query_pairs(&name, v, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| query_pairs(prefix, v, out)),
        Value::String(s) => out.push(scalar(s)),
        Value::Null => {}
        other => out.push(scalar(&other.to_string())),
    }
}

impl Rule {
    pub(crate) fn new(verb: &str, path: &str, body: &str) -> Rule {
        Rule {
            verb: verb.to_ascii_uppercase(),
            template: parse_template(path),
            body: body.to_string(),
        }
    }

    /// Appends the rule in a `google.api.HttpRule` message and its additional bindings.
    pub(crate) fn collect(rule: &DynamicMessage, out: &mut Vec<Rule>) {
        let text = |name: &str| {
            rule.get_field_by_name(name)
                .filter(|_| rule.has_field_by_name(name))
                .and_then(|v| v.as_str().map(str::to_string))
        };
        let body = text("body").unwrap_or_default();
        for verb in ["get", "put", "post", "delete", "patch"] {
            if let Some(path) = text(verb) {
                out.push(Rule::new(verb, &path, &body));
            }
        }
        if let Some(extra) = rule.get_field_by_name("additional_bindings") {
            for v in extra.as_list().into_iter().flatten() {
                if let Proto::Message(m) = v {
                    Rule::collect(m, out);
                }
            }
        }
    }

    pub(crate) fn sample(&self) -> (&str, String) {
        let path = self.template.iter().map(|s| match s {
            Segment::Literal(l) => l.clone(),
            Segment::Variable(_, pattern) => pattern.replace('*', "x"),
        });
        (&self.verb, path.collect::<String>().replace("xx", "x"))
    }

    /// `None` when the message does not fit this binding's path.
    pub(crate) fn apply(&self, input: &MessageDescriptor, json: &Value) -> Option<RestCall> {
        let mut rest = json.clone();
        let mut path = String::new();
        for segment in &self.template {
            match segment {
                Segment::Literal(l) => path.push_str(l),
                Segment::Variable(field, pattern) => {
                    let names = json_path(input, field)?;
                    let value = take(&mut rest, &names)?;
                    let value = value.as_str()?;
                    if !matches(pattern, value) {
                        return None;
                    }
                    let encoded: Vec<String> = value.split('/').map(percent_encode).collect();
                    path.push_str(&encoded.join("/"));
                }
            }
        }
        let body = match self.body.as_str() {
            "" => None,
            "*" => Some(std::mem::take(&mut rest)),
            field => {
                let names = json_path(input, &[field.to_string()])?;
                Some(take(&mut rest, &names).unwrap_or_else(|| Value::Object(Default::default())))
            }
        };
        let mut query = Vec::new();
        query_pairs("", &rest, &mut query);
        Some(RestCall {
            verb: self.verb.clone(),
            path,
            query: query.join("&"),
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_expand_and_validate() {
        assert_eq!(
            parse_template("/v1/{secret.name=projects/*/secrets/*}:x")[1],
            Segment::Variable(
                vec!["secret".into(), "name".into()],
                "projects/*/secrets/*".into()
            )
        );
        assert!(matches("projects/*/secrets/*", "projects/p/secrets/s"));
        assert!(!matches(
            "projects/*/secrets/*",
            "projects/p/secrets/s/versions/1"
        ));
        assert!(!matches("projects/*", "projects/"));
        assert!(matches("**", "a/b/c"));
    }

    #[test]
    fn leftover_fields_become_the_query() {
        let mut out = Vec::new();
        let v = serde_json::json!({"pageSize": 2, "a": {"b": "x y"}, "r": ["1", "2"]});
        query_pairs("", &v, &mut out);
        out.sort();
        assert_eq!(out, ["a.b=x%20y", "pageSize=2", "r=1", "r=2"]);
    }
}
