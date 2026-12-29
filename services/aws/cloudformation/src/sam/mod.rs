//! The `AWS::Serverless-2016-10-31` transform: serverless resources become the CloudFormation
//! resources SAM generates for them, under the same logical ids.

mod api;
mod function;
mod policies;

use mcle_engine_stack::StackError;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub const TRANSFORM: &str = "AWS::Serverless-2016-10-31";
const PREFIX: &str = "AWS::Serverless::";

fn transform_failed(why: impl std::fmt::Display) -> StackError {
    StackError::new(format!("Transform {TRANSFORM} failed with: {why}"))
}

fn bad(id: &str, why: impl std::fmt::Display) -> StackError {
    transform_failed(format_args!(
        "Invalid Serverless Application Specification document. Number of errors found: 1. \
         Resource with id [{id}] is invalid. {why}"
    ))
}

/// Whether the template asks for the transform; any other transform is refused.
pub fn declared(template: &Map<String, Value>) -> Result<bool, StackError> {
    let all: Vec<&Value> = match template.get("Transform") {
        None => return Ok(false),
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v) => vec![v],
    };
    if all.len() == 1 && all[0].as_str() == Some(TRANSFORM) {
        return Ok(true);
    }
    Err(StackError::new(
        "Template format error: MCLE supports only the AWS::Serverless-2016-10-31 transform",
    ))
}

/// Ten hex digits that change when what they stand for does.
fn digest(v: &Value) -> String {
    // FNV-1a; the value only has to be stable for equal input.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in v.to_string().bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")[..10].to_string()
}

fn reference(id: &str) -> Value {
    json!({ "Ref": id })
}

fn get_att(id: &str, attribute: &str) -> Value {
    json!({"Fn::GetAtt": [id, attribute]})
}

/// Refuses a property that is not in `known`.
fn only(id: &str, what: &str, o: &Map<String, Value>, known: &[&str]) -> Result<(), StackError> {
    match o.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(bad(
            id,
            format_args!("MCLE does not support the {what} property '{k}'."),
        )),
        None => Ok(()),
    }
}

fn object<'a>(id: &str, what: &str, v: &'a Value) -> Result<&'a Map<String, Value>, StackError> {
    v.as_object()
        .ok_or_else(|| bad(id, format_args!("Property '{what}' must be an object.")))
}

fn required<'a>(id: &str, o: &'a Map<String, Value>, key: &str) -> Result<&'a Value, StackError> {
    o.get(key)
        .filter(|v| !v.is_null())
        .ok_or_else(|| bad(id, format_args!("Missing required property '{key}'.")))
}

fn text<'a>(id: &str, what: &str, v: &'a Value) -> Result<&'a str, StackError> {
    v.as_str()
        .ok_or_else(|| bad(id, format_args!("Property '{what}' must be a string.")))
}

/// A resource map as `Globals` sets it: maps merge, lists join, anything else is replaced.
fn merge(global: &Value, local: &Value) -> Value {
    match (global, local) {
        (Value::Object(g), Value::Object(l)) => {
            // An intrinsic is a value, not a map to merge into.
            let intrinsic = |o: &Map<String, Value>| {
                o.len() == 1 && o.keys().all(|k| k == "Ref" || k.starts_with("Fn::"))
            };
            if intrinsic(g) || intrinsic(l) {
                return local.clone();
            }
            let mut out = g.clone();
            for (k, v) in l {
                let merged = g.get(k).map_or_else(|| v.clone(), |g| merge(g, v));
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        (Value::Array(g), Value::Array(l)) => Value::Array(g.iter().chain(l).cloned().collect()),
        _ => local.clone(),
    }
}

const GLOBALS: &[(&str, &[&str])] = &[
    (
        "Function",
        &[
            "Handler",
            "Runtime",
            "CodeUri",
            "DeadLetterQueue",
            "Description",
            "MemorySize",
            "Timeout",
            "Environment",
            "Tags",
            "Tracing",
            "AutoPublishAlias",
            "Layers",
            "Architectures",
            "EphemeralStorage",
            "PermissionsBoundary",
            "ReservedConcurrentExecutions",
        ],
    ),
    (
        "Api",
        &[
            "Name",
            "Cors",
            "Variables",
            "BinaryMediaTypes",
            "EndpointConfiguration",
        ],
    ),
    ("HttpApi", &["CorsConfiguration", "StageVariables", "Tags"]),
    ("SimpleTable", &["SSESpecification"]),
];

/// One serverless resource as written, with `Globals` applied.
struct Source {
    properties: Map<String, Value>,
    /// `Condition`, `DependsOn`, `Metadata` and the deletion policies.
    rest: Map<String, Value>,
}

/// The template being generated.
struct Out {
    resources: Map<String, Value>,
    /// `Function.Alias` and the like, to the logical id that holds it.
    aliases: BTreeMap<String, String>,
}

impl Out {
    /// Adds a generated resource that lives and dies with `source`.
    fn add(
        &mut self,
        source: &Source,
        id: &str,
        kind: &str,
        properties: Value,
    ) -> Result<(), StackError> {
        let mut r = json!({"Type": kind, "Properties": properties});
        if let Some(c) = source.rest.get("Condition") {
            r["Condition"] = c.clone();
        }
        self.insert(id, r)
    }

    fn insert(&mut self, id: &str, resource: Value) -> Result<(), StackError> {
        if self.resources.insert(id.to_string(), resource).is_some() {
            return Err(bad(id, "Two resources would have this logical id."));
        }
        Ok(())
    }
}

/// Expands every serverless resource of `template`.
pub fn transform(template: &mut Map<String, Value>) -> Result<(), StackError> {
    let globals = match template.remove("Globals") {
        None => Map::new(),
        Some(Value::Object(o)) => o,
        Some(_) => return Err(transform_failed("Globals must be an object")),
    };
    for (section, value) in &globals {
        let Some((_, known)) = GLOBALS.iter().find(|(s, _)| s == section) else {
            return Err(transform_failed(format_args!(
                "'Globals' section: MCLE does not support '{section}'"
            )));
        };
        let o = value.as_object().ok_or_else(|| {
            transform_failed(format_args!(
                "'Globals' section '{section}' must be an object"
            ))
        })?;
        if let Some(k) = o.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(transform_failed(format_args!(
                "'Globals' section: '{k}' is not a supported property of '{section}'"
            )));
        }
    }
    let resources = match template.remove("Resources") {
        Some(Value::Object(o)) => o,
        _ => return Err(transform_failed("'Resources' section is required")),
    };

    let mut out = Out {
        resources: Map::new(),
        aliases: BTreeMap::new(),
    };
    let mut serverless: Vec<(String, String, Source)> = Vec::new();
    for (id, resource) in resources {
        let kind = resource["Type"].as_str().unwrap_or_default().to_string();
        let Some(kind) = kind.strip_prefix(PREFIX) else {
            out.insert(&id, resource)?;
            continue;
        };
        let mut rest = object(&id, "resource", &resource)?.clone();
        rest.remove("Type");
        let own = rest.remove("Properties").unwrap_or_else(|| json!({}));
        let merged = match globals.get(kind) {
            Some(g) => merge(g, &own),
            None => own,
        };
        let properties = object(&id, "Properties", &merged)?.clone();
        serverless.push((id, kind.to_string(), Source { properties, rest }));
    }

    let global = |section: &str| {
        globals
            .get(section)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let mut apis = api::Apis::new(global("Api"), global("HttpApi"));
    for (id, kind, source) in &serverless {
        match kind.as_str() {
            "Api" => apis.declare(id, source, false)?,
            "HttpApi" => apis.declare(id, source, true)?,
            "Function" | "SimpleTable" | "StateMachine" => {}
            "LayerVersion" => {}
            other => {
                return Err(bad(
                    id,
                    format_args!("MCLE does not support the resource type {PREFIX}{other}."),
                ))
            }
        }
    }
    for (id, kind, source) in &serverless {
        match kind.as_str() {
            "Function" => function::function(&mut out, &mut apis, id, source)?,
            "StateMachine" => function::state_machine(&mut out, &mut apis, id, source)?,
            "SimpleTable" => simple_table(&mut out, id, source)?,
            "LayerVersion" => layer_version(&mut out, id, source)?,
            _ => {}
        }
    }
    apis.emit(&mut out)?;

    let aliases = std::mem::take(&mut out.aliases);
    let mut all = Value::Object(out.resources);
    rename(&mut all, &aliases);
    template.insert("Resources".into(), all);
    if let Some(outputs) = template.get_mut("Outputs") {
        rename(outputs, &aliases);
    }
    Ok(())
}

/// Rewrites references such as `!Ref MyFunction.Alias` to the resource SAM made.
fn rename(v: &mut Value, aliases: &BTreeMap<String, String>) {
    if aliases.is_empty() {
        return;
    }
    match v {
        Value::Array(a) => a.iter_mut().for_each(|x| rename(x, aliases)),
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                match (k.as_str(), &mut *x) {
                    ("Ref" | "DependsOn", Value::String(s)) => {
                        if let Some(to) = aliases.get(s.as_str()) {
                            *s = to.clone();
                        }
                    }
                    ("Fn::Sub", Value::String(s)) => sub_rename(s, aliases),
                    ("Fn::Sub", Value::Array(a)) => {
                        if let Some(Value::String(s)) = a.first_mut() {
                            sub_rename(s, aliases);
                        }
                        a.iter_mut().skip(1).for_each(|x| rename(x, aliases));
                    }
                    ("Fn::GetAtt", Value::Array(a)) if a.len() == 3 => {
                        let joined = format!(
                            "{}.{}",
                            a[0].as_str().unwrap_or_default(),
                            a[1].as_str().unwrap_or_default()
                        );
                        if let Some(to) = aliases.get(&joined) {
                            *x = json!([to, a[2]]);
                        }
                    }
                    ("Fn::GetAtt", Value::String(s)) => {
                        for (from, to) in aliases {
                            if let Some(attribute) = s.strip_prefix(&format!("{from}.")) {
                                *s = format!("{to}.{attribute}");
                                break;
                            }
                        }
                    }
                    _ => rename(x, aliases),
                }
            }
        }
        _ => {}
    }
}

fn sub_rename(s: &mut String, aliases: &BTreeMap<String, String>) {
    for (from, to) in aliases {
        *s = s
            .replace(&format!("${{{from}}}"), &format!("${{{to}}}"))
            .replace(&format!("${{{from}."), &format!("${{{to}."));
    }
}

/// The layer version's logical id carries a digest, so a change publishes a new version; the old
/// one is kept unless `RetentionPolicy` says to delete it.
fn layer_version(out: &mut Out, id: &str, source: &Source) -> Result<(), StackError> {
    let props = &source.properties;
    only(
        id,
        "LayerVersion",
        props,
        &[
            "LayerName",
            "ContentUri",
            "CompatibleRuntimes",
            "CompatibleArchitectures",
            "Description",
            "LicenseInfo",
            "RetentionPolicy",
        ],
    )?;
    let content = function::s3_location(id, required(id, props, "ContentUri")?)?;
    let mut layer = json!({
        "Content": content,
        "LayerName": props.get("LayerName").cloned().unwrap_or_else(|| json!(id)),
    });
    for k in [
        "CompatibleRuntimes",
        "CompatibleArchitectures",
        "Description",
        "LicenseInfo",
    ] {
        if let Some(v) = props.get(k) {
            layer[k] = v.clone();
        }
    }
    let retention = match props.get("RetentionPolicy") {
        None => "Retain",
        Some(v) => match text(id, "RetentionPolicy", v)? {
            r @ ("Retain" | "Delete") => r,
            other => {
                return Err(bad(
                    id,
                    format_args!("Invalid value for 'RetentionPolicy': {other}."),
                ))
            }
        },
    };
    let version_id = format!("{id}{}", digest(&layer));
    out.add(source, &version_id, "AWS::Lambda::LayerVersion", layer)?;
    out.resources[&version_id]["DeletionPolicy"] = json!(retention);
    out.aliases.insert(id.to_string(), version_id);
    Ok(())
}

fn simple_table(out: &mut Out, id: &str, source: &Source) -> Result<(), StackError> {
    let props = &source.properties;
    only(
        id,
        "SimpleTable",
        props,
        &["PrimaryKey", "ProvisionedThroughput", "TableName", "Tags"],
    )?;
    let (name, kind) = match props.get("PrimaryKey") {
        None => (json!("id"), "S"),
        Some(key) => {
            let key = object(id, "PrimaryKey", key)?;
            only(id, "PrimaryKey", key, &["Name", "Type"])?;
            let kind = match text(id, "Type", required(id, key, "Type")?)? {
                "String" => "S",
                "Number" => "N",
                "Binary" => "B",
                other => return Err(bad(id, format_args!("Invalid value for 'Type': {other}."))),
            };
            (required(id, key, "Name")?.clone(), kind)
        }
    };
    let mut table = json!({
        "AttributeDefinitions": [{"AttributeName": name, "AttributeType": kind}],
        "KeySchema": [{"AttributeName": name, "KeyType": "HASH"}],
    });
    match props.get("ProvisionedThroughput") {
        Some(t) => table["ProvisionedThroughput"] = t.clone(),
        None => table["BillingMode"] = json!("PAY_PER_REQUEST"),
    }
    if let Some(n) = props.get("TableName") {
        table["TableName"] = n.clone();
    }
    if let Some(tags) = props.get("Tags") {
        table["Tags"] = tag_list(id, tags)?;
    }
    let mut resource = json!({"Type": "AWS::DynamoDB::Table", "Properties": table});
    for (k, v) in &source.rest {
        resource[k] = v.clone();
    }
    out.insert(id, resource)
}

/// SAM writes tags as a map; CloudFormation resources mostly take a list.
fn tag_list(id: &str, tags: &Value) -> Result<Value, StackError> {
    Ok(object(id, "Tags", tags)?
        .iter()
        .map(|(k, v)| json!({"Key": k, "Value": v}))
        .collect())
}
