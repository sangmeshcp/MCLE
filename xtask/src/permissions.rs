//! Checks the declared `permissions` of operations (RFC 0018). Every path has to exist under
//! the names the request uses on the wire, since one that does not would never match.

use crate::manifest::{root, ServiceEntry};
use crate::resolve::{Resolved, ResolvedOp, ResolvedPermission};
use anyhow::{Context, Result};
use serde_json::{Map, Value};

/// Placeholders filled from the request itself, not from a member.
const SPECIAL: [&str; 6] = [
    "region",
    "account",
    "project",
    "subscription",
    "host",
    "copy-source",
];

pub fn check(entry: &ServiceEntry, resolved: &Resolved) -> Result<Vec<String>> {
    let declaring: Vec<&ResolvedOp> = resolved
        .ops
        .iter()
        .filter(|o| !o.permissions.is_empty())
        .collect();
    if declaring.is_empty() {
        return Ok(Vec::new());
    }
    let api = &entry.toml.service.api;
    let mut shapes = Map::new();
    if api.format == "smithy" {
        for rel in std::iter::once(&api.spec).chain(&api.extra_specs) {
            let text = std::fs::read_to_string(root().join(rel))
                .with_context(|| format!("reading spec {rel}"))?;
            let doc: Value = serde_json::from_str(&text)?;
            shapes.extend(doc["shapes"].as_object().cloned().unwrap_or_default());
        }
    }
    let discovery: Value = if api.format == "discovery" {
        let text = std::fs::read_to_string(root().join(&api.spec))
            .with_context(|| format!("reading spec {}", api.spec))?;
        serde_json::from_str(&text)?
    } else {
        Value::Null
    };
    // An OpenAPI request body reads like a Discovery method's request with its schema inline.
    let openapi: Vec<(String, Value)> = if api.format == "openapi" {
        let text = std::fs::read_to_string(root().join(&api.spec))
            .with_context(|| format!("reading spec {}", api.spec))?;
        openapi_requests(&serde_json::from_str(&text)?)
    } else {
        Vec::new()
    };
    let mut errors = Vec::new();
    for op in declaring {
        let body = openapi.iter().find(|(id, _)| *id == op.name);
        let input = match method_of(&discovery, &op.name) {
            Some(method) => Some(Input::Discovery(&discovery, method)),
            None => body
                .map(|(_, method)| Input::Discovery(&discovery, method))
                .or_else(|| input_of(&shapes, &op.name).map(Input::Smithy)),
        };
        if op.iam_action.starts_with("none:") {
            errors.push(format!("{}: `permissions` with no iam_action", op.name));
        }
        for p in &op.permissions {
            if let Err(e) = permission(&shapes, input, &resolved.protocol, p) {
                errors.push(format!("{}: permission {}: {e}", op.name, p.action));
            }
        }
    }
    Ok(errors)
}

/// The operations of an OpenAPI document that describe their JSON request body inline.
fn openapi_requests(document: &Value) -> Vec<(String, Value)> {
    let paths = document["paths"].as_object().into_iter().flatten();
    paths
        .flat_map(|(path, methods)| {
            methods
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(move |(_, op)| {
                    let body = &op["requestBody"]["content"]["application/json"]["schema"];
                    let id = op["operationId"].as_str()?;
                    (!body.is_null()).then(|| {
                        (
                            id.to_string(),
                            serde_json::json!({"flatPath": path, "request": body}),
                        )
                    })
                })
        })
        .collect()
}

fn input_of<'a>(shapes: &'a Map<String, Value>, op: &str) -> Option<&'a str> {
    let suffix = format!("#{op}");
    shapes
        .iter()
        .find(|(id, s)| id.ends_with(&suffix) && s["type"] == "operation")
        .and_then(|(_, s)| s["input"]["target"].as_str())
}

/// What an operation's request is described by.
#[derive(Clone, Copy)]
enum Input<'a> {
    Smithy(&'a str),
    /// The document and the method in it.
    Discovery(&'a Value, &'a Value),
}

/// The Discovery method whose id is `<api>.<op>`.
fn method_of<'a>(resource: &'a Value, op: &str) -> Option<&'a Value> {
    let own = resource["methods"]
        .as_object()
        .into_iter()
        .flatten()
        .find(|(_, m)| {
            let id = m["id"].as_str().and_then(|id| id.split_once('.'));
            id.is_some_and(|(_, id)| id == op)
        });
    own.map(|(_, m)| m).or_else(|| {
        let nested = resource["resources"].as_object()?;
        nested.values().find_map(|r| method_of(r, op))
    })
}

/// A parameter (the path's `{projectsId}` and the like come from `flatPath`), or a member of the
/// request body; `[]` steps into an array.
fn discovery_path(document: &Value, method: &Value, key: &str) -> Result<(), String> {
    let in_path = |p: &str| p.contains(&format!("{{{key}}}"));
    if method["parameters"][key].is_object() || method["flatPath"].as_str().is_some_and(in_path) {
        return Ok(());
    }
    let mut at = &method["request"];
    for segment in key.split('.') {
        let name = segment.trim_end_matches("[]");
        if let Some(schema) = at["$ref"].as_str() {
            at = &document["schemas"][schema];
        }
        at = &at["properties"][name];
        for _ in 0..(segment.len() - name.len()) / 2 {
            at = &at["items"];
        }
        if at.is_null() {
            return Err(format!("`{key}`: no `{segment}` in the request"));
        }
    }
    match at["type"].as_str() {
        Some("string") => Ok(()),
        _ => Err(format!("`{key}` is not a string")),
    }
}

fn permission(
    shapes: &Map<String, Value>,
    input: Option<Input<'_>>,
    protocol: &str,
    p: &ResolvedPermission,
) -> Result<(), String> {
    // Google Cloud permissions are `service.resource.verb`.
    // A gRPC-only op has no request shape to say which cloud it is, so the protocol does.
    let google = (matches!(input, Some(Input::Discovery(..))) || protocol.starts_with("gcp"))
        && p.action.split('.').count() > 2
        && p.action.split('.').all(|s| !s.is_empty());
    // Oracle Cloud permissions are `RESOURCE_VERB`.
    let oracle = protocol.starts_with("oci")
        && p.action.contains('_')
        && p.action.chars().all(|c| c.is_ascii_uppercase() || c == '_');
    if !google
        && !oracle
        && !matches!(p.action.split_once(':'), Some((s, a)) if !s.is_empty() && !a.is_empty())
    {
        return Err("the action is not `service:Action`".into());
    }
    if !["always", "if-sent", "deny-only"].contains(&p.check.as_str()) {
        return Err(format!("unknown check `{}`", p.check));
    }
    let Some(template) = &p.resource else {
        return Err("needs a `resource`: the operation's is not declared as a template".into());
    };
    let mut fan: Option<&str> = None;
    // A context value that is `{name}` is read from the request the same way.
    for value in p.context.values() {
        if let Some(key) = value.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
            if key.contains(['[', '{']) {
                return Err(format!("context value `{value}` cannot read a list"));
            }
            if !SPECIAL.contains(&key) {
                match input {
                    Some(Input::Smithy(input)) => path(shapes, input, protocol, key)?,
                    Some(Input::Discovery(document, method)) => {
                        discovery_path(document, method, key)?
                    }
                    None if !key.contains('.') => {}
                    None => return Err("paths can only be checked against a spec".into()),
                }
            }
        }
    }
    let mut rest = template.as_str();
    while let Some(open) = rest.find('{') {
        let mut depth = 0usize;
        let close = rest[open..]
            .char_indices()
            .find_map(|(i, c)| {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                (depth == 0).then_some(open + i)
            })
            .ok_or_else(|| format!("unbalanced braces in `{template}`"))?;
        let key = &rest[open + 1..close];
        rest = &rest[close + 1..];
        if SPECIAL.contains(&key) {
            continue;
        }
        let fan_end = key.rfind("[]").max(key.rfind("{}")).map_or(0, |at| at + 2);
        if fan_end > 0 {
            let this = &key[..fan_end];
            if fan.is_some_and(|f| f != this) {
                return Err(format!("`{template}` reads two different lists"));
            }
            fan = Some(this);
        }
        match input {
            Some(Input::Smithy(input)) => path(shapes, input, protocol, key)?,
            Some(Input::Discovery(document, method)) => discovery_path(document, method, key)?,
            // A gRPC-only op, or one MCLE added itself, has no spec here to read; only a plain
            // field name is taken.
            None if !key.contains(['.', '[', '{']) => {}
            None => {
                return Err("paths can only be checked against a smithy or Discovery spec".into())
            }
        }
    }
    Ok(())
}

/// The name a member goes by on the wire.
fn wire<'a>(name: &'a str, member: &'a Value, protocol: &str) -> String {
    let t = &member["traits"];
    let named = |k: &str| t[k].as_str().map(str::to_string);
    let capital = |s: String| {
        let mut c = s.chars();
        c.next()
            .map(|f| f.to_uppercase().chain(c).collect())
            .unwrap_or_default()
    };
    match protocol {
        "ec2Query" => named("aws.protocols#ec2QueryName")
            .unwrap_or_else(|| capital(named("smithy.api#xmlName").unwrap_or_else(|| name.into()))),
        "awsQuery" | "restXml" => named("smithy.api#xmlName").unwrap_or_else(|| name.into()),
        "restJson1" => named("smithy.api#jsonName")
            .or_else(|| named("smithy.api#httpQuery"))
            .unwrap_or_else(|| name.into()),
        _ => name.into(),
    }
}

/// Whether `shape` is a list whose elements are called `name` in a query request.
fn names_items(shapes: &Map<String, Value>, shape: &str, name: &str) -> bool {
    shapes
        .get(shape)
        .is_some_and(|s| s["type"] == "list" && s["member"]["traits"]["smithy.api#xmlName"] == name)
}

fn path(shapes: &Map<String, Value>, input: &str, protocol: &str, key: &str) -> Result<(), String> {
    let mut shape = input;
    for (depth, segment) in key.split('.').enumerate() {
        let name_end = segment.find(['[', '{']).unwrap_or(segment.len());
        let (name, mut markers) = segment.split_at(name_end);
        if !name.is_empty() && shapes.get(shape).is_some_and(|s| s["type"] == "map") {
            // A key of a map: the spec cannot say which keys there are.
            shape = shapes
                .get(shape)
                .and_then(|s| s["value"]["target"].as_str())
                .ok_or_else(|| format!("`{key}`: `{name}` has no value shape"))?;
        } else if !name.is_empty() && protocol == "awsQuery" && names_items(shapes, shape, name) {
            // `Roles.RoleArn.1`: the list's elements carry a name of their own, and the markers
            // after it step into the list.
            if !markers.starts_with("[]") {
                return Err(format!("`{key}`: `{name}` names the elements of a list"));
            }
        } else if !name.is_empty() {
            let members = shapes
                .get(shape)
                .and_then(|s| s["members"].as_object())
                .ok_or_else(|| format!("`{key}`: `{name}` is not inside a structure"))?;
            shape = members
                .iter()
                .find(|(n, m)| {
                    // A REST path label carries the member's own name.
                    wire(n, m, protocol) == name
                        || depth == 0
                            && m["traits"]["smithy.api#httpLabel"].is_object()
                            && n.as_str() == name
                })
                .and_then(|(_, m)| m["target"].as_str())
                .ok_or_else(|| format!("`{key}`: no member `{name}` on the wire"))?;
        }
        while !markers.is_empty() {
            let kind = shapes.get(shape).and_then(|s| s["type"].as_str());
            let (member, expected) = match markers.get(..2) {
                Some("[]") => ("member", "list"),
                Some("{}") => ("value", "map"),
                _ => return Err(format!("`{key}`: bad markers")),
            };
            // `{}` also steps over the members of a structure used as a tagged union.
            let tagged = expected == "map" && matches!(kind, Some("structure" | "union"));
            if kind != Some(expected) && !tagged {
                return Err(format!("`{key}`: `{segment}` is not a {expected}"));
            }
            if protocol == "restXml" {
                return Err(format!("`{key}`: lists in XML bodies are not supported"));
            }
            if tagged {
                let rest: Vec<&str> = key.split('.').skip(depth + 1).collect();
                let members = shapes
                    .get(shape)
                    .and_then(|s| s["members"].as_object())
                    .ok_or_else(|| format!("`{key}`: empty structure"))?;
                // The path after it has to exist under every one of them.
                return members.values().try_for_each(|m| {
                    let target = m["target"].as_str().ok_or("a member with no target")?;
                    match rest.is_empty() {
                        true => Ok(()),
                        false => path(shapes, target, protocol, &rest.join(".")),
                    }
                });
            }
            shape = shapes
                .get(shape)
                .and_then(|s| s[member]["target"].as_str())
                .ok_or_else(|| format!("`{key}`: `{segment}` has no element shape"))?;
            markers = &markers[2..];
        }
    }
    let leaf = shapes.get(shape).and_then(|s| s["type"].as_str());
    // A `{}` that ends the path yields the keys themselves.
    let keys = key.ends_with("{}");
    match leaf {
        Some("string" | "enum") => Ok(()),
        None if shape == "smithy.api#String" => Ok(()),
        _ if keys => Ok(()),
        _ => Err(format!("`{key}` is not a string")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_resolve_against_wire_names() {
        let shapes = json!({
            "a#In": {"type": "structure", "members": {
                "Role": {"target": "smithy.api#String", "traits": {"smithy.api#jsonName": "role"}},
                "Targets": {"target": "a#Targets"},
                "Items": {"target": "a#Items"},
                "Count": {"target": "smithy.api#Integer"}
            }},
            "a#Targets": {"type": "list", "member": {"target": "a#Target"}},
            "a#Target": {"type": "structure", "members": {"Arn": {"target": "smithy.api#String"}}},
            "a#Items": {"type": "map", "value": {"target": "a#Target"}}
        });
        let shapes = shapes.as_object().unwrap();
        let ok = |p| path(shapes, "a#In", "restJson1", p);
        assert!(ok("role").is_ok() && ok("Targets[].Arn").is_ok());
        assert!(ok("Items{}").is_ok() && ok("Items{}.Arn").is_ok());
        assert!(ok("Items.anyKey.Arn").is_ok() && ok("Items.anyKey.Nope").is_err());
        assert!(ok("Role").is_err() && ok("Targets.Arn").is_err());
        assert!(ok("Targets[].Nope").is_err() && ok("Count").is_err());
        assert!(path(shapes, "a#In", "awsJson1_1", "Role").is_ok());
    }
    #[test]
    fn query_lists_with_named_elements() {
        let shapes = json!({
            "a#In": {"type": "structure", "members": {"Roles": {"target": "a#Roles"}}},
            "a#Roles": {"type": "list", "member": {
                "target": "smithy.api#String", "traits": {"smithy.api#xmlName": "RoleArn"}
            }}
        });
        let shapes = shapes.as_object().unwrap();
        let ok = |p| path(shapes, "a#In", "awsQuery", p);
        assert!(ok("Roles.RoleArn[]").is_ok());
        assert!(ok("Roles.RoleArn").is_err() && ok("Roles.Other[]").is_err());
        assert!(path(shapes, "a#In", "awsJson1_1", "Roles.RoleArn[]").is_err());
    }
    #[test]
    fn discovery_paths_resolve_against_parameters_and_the_request() {
        let document = json!({
            "resources": {"objects": {"methods": {"compose": {
                "id": "storage.objects.compose",
                "parameters": {"destinationBucket": {"type": "string"}},
                "request": {"$ref": "ComposeRequest"}
            }}}},
            "schemas": {"ComposeRequest": {"properties": {"sourceObjects": {
                "type": "array", "items": {"properties": {"name": {"type": "string"}}}
            }}}}
        });
        let method = method_of(&document, "objects.compose").unwrap();
        let ok = |p| discovery_path(&document, method, p);
        assert!(ok("destinationBucket").is_ok() && ok("sourceObjects[].name").is_ok());
        assert!(ok("sourceObjects.name").is_err() && ok("sourceObjects[].nope").is_err());
        assert!(method_of(&document, "objects.copy").is_none());
    }
}
