//! Object and default object ACLs. They are stored and returned; IAM alone decides access.

use crate::objects::error;
use mcle_cloud_gcp::project_number;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, 400, msg)
}

pub fn not_found() -> CloudError {
    error(ErrorKind::NotFound, 404, "Not Found")
}

/// The refusal for any ACL request on a bucket with uniform bucket-level access.
pub fn refuse_uniform(uniform: bool, verb: &str) -> Result<(), CloudError> {
    match uniform {
        true => Err(invalid(format!(
            "Cannot {verb} legacy ACL for an object when uniform bucket-level access is enabled. \
             Read more at https://cloud.google.com/storage/docs/uniform-bucket-level-access"
        ))),
        false => Ok(()),
    }
}

fn team(team: &str, number: &str, role: &str) -> Value {
    json!({"entity": format!("project-{team}-{number}"), "role": role})
}

/// What a bucket grants on new objects until told otherwise (`projectPrivate`).
pub fn project_private(number: &str) -> Vec<Value> {
    vec![
        team("owners", number, "OWNER"),
        team("editors", number, "OWNER"),
        team("viewers", number, "READER"),
    ]
}

/// The entries a predefined ACL stands for, without the object's own owner.
pub fn predefined(name: &str, number: &str) -> Result<Vec<Value>, CloudError> {
    Ok(match name {
        "private" => Vec::new(),
        "projectPrivate" => project_private(number),
        "publicRead" => vec![json!({"entity": "allUsers", "role": "READER"})],
        "authenticatedRead" => vec![json!({"entity": "allAuthenticatedUsers", "role": "READER"})],
        "bucketOwnerFullControl" => vec![team("owners", number, "OWNER")],
        "bucketOwnerRead" => vec![team("owners", number, "READER")],
        other => return Err(invalid(format!("Invalid predefined ACL: {other}"))),
    })
}

/// An entity as Cloud Storage writes it: project teams name the project by number.
pub fn entity(text: &str) -> Result<String, CloudError> {
    if matches!(text, "allUsers" | "allAuthenticatedUsers") {
        return Ok(text.to_string());
    }
    let (kind, rest) = text.split_once('-').unwrap_or((text, ""));
    match kind {
        "user" | "group" | "domain" if !rest.is_empty() => Ok(text.to_string()),
        "project" => match rest.split_once('-') {
            Some((t @ ("owners" | "editors" | "viewers"), project)) if !project.is_empty() => {
                let number = match project.bytes().all(|b| b.is_ascii_digit()) {
                    true => project.to_string(),
                    false => project_number(project),
                };
                Ok(format!("project-{t}-{number}"))
            }
            _ => Err(invalid(format!("Invalid entity: {text}"))),
        },
        _ => Err(invalid(format!("Invalid entity: {text}"))),
    }
}

/// One `{entity, role}` entry from a request.
pub fn entry(v: &Value) -> Result<Value, CloudError> {
    let e = v["entity"]
        .as_str()
        .ok_or_else(|| invalid("Required: entity"))?;
    let role = v["role"]
        .as_str()
        .ok_or_else(|| invalid("Required: role"))?;
    if !matches!(role, "OWNER" | "READER") {
        return Err(invalid(format!("Invalid role: {role}")));
    }
    Ok(json!({"entity": entity(e)?, "role": role}))
}

/// Adds `new`, replacing the entry its entity already has.
pub fn put(list: &mut Vec<Value>, new: Value) {
    match list.iter_mut().find(|e| e["entity"] == new["entity"]) {
        Some(e) => *e = new,
        None => list.push(new),
    }
}

/// A whole ACL from a request's `acl` or `defaultObjectAcl`.
pub fn list(v: &Value) -> Result<Vec<Value>, CloudError> {
    let mut out = Vec::new();
    for e in v.as_array().ok_or_else(|| invalid("Invalid ACL"))? {
        put(&mut out, entry(e)?);
    }
    Ok(out)
}

/// Puts the ACL a write asks for, by `predefinedAcl`-like parameter `query` or by the `acl`
/// property, into `fields`.
pub fn requested(
    fields: &mut Value,
    input: &OpInput,
    query: &str,
    uniform: bool,
    number: &str,
) -> Result<(), CloudError> {
    let predefined_name = input.query(query);
    let explicit = fields
        .get("acl")
        .filter(|a| !a.is_null())
        .filter(|a| predefined_name.is_none() || a.as_array().is_some_and(|a| !a.is_empty()));
    let new = match (predefined_name, explicit) {
        (Some(_), Some(_)) => return Err(invalid("Cannot provide both a predefined ACL and acl.")),
        (Some(name), None) => predefined(name, number)?,
        (None, Some(a)) => list(a)?,
        (None, None) => return Ok(()),
    };
    refuse_uniform(uniform, "insert")?;
    fields["acl"] = json!(new);
    Ok(())
}

/// The entity of an authenticated caller, who owns what they write.
pub fn caller(ctx: &RequestContext) -> Option<String> {
    let id = ctx.principal.id.as_str();
    let email = id.rsplit(':').next().filter(|e| e.contains('@'))?;
    Some(format!("user-{email}"))
}

/// `projection`, or `full` when a write's body carries the ACL itself.
pub fn full_projection(input: &OpInput, property: &str) -> bool {
    match input.query("projection") {
        Some(p) => p == "full",
        None => input.body.get(property).is_some(),
    }
}

/// An entry as an `objectAccessControl` resource, with `extra` naming what it is on.
pub fn resource(e: &Value, extra: &Map<String, Value>) -> Value {
    let name = e["entity"].as_str().unwrap_or_default();
    let mut out = Map::new();
    out.insert("kind".into(), json!("storage#objectAccessControl"));
    out.extend(extra.clone());
    out.insert("entity".into(), e["entity"].clone());
    out.insert("role".into(), e["role"].clone());
    let (kind, rest) = name.split_once('-').unwrap_or((name, ""));
    match kind {
        "user" | "group" if rest.contains('@') => {
            out.insert("email".into(), json!(rest));
        }
        "user" | "group" => {
            out.insert("entityId".into(), json!(rest));
        }
        "domain" => {
            out.insert("domain".into(), json!(rest));
        }
        "project" => {
            if let Some((t, number)) = rest.split_once('-') {
                out.insert(
                    "projectTeam".into(),
                    json!({"team": t, "projectNumber": number}),
                );
            }
        }
        _ => {}
    }
    out.insert("etag".into(), e["role"].clone());
    Value::Object(out)
}
