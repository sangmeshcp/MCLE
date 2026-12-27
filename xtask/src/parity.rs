//! Member models for `mcle record` (RFC 0019): one JSON file per service that has a
//! `parity.toml`, from the same spec as its routes. A member the model does not name is never
//! written to a recording.

use crate::ir::Matcher;
use crate::manifest::{root, ServiceEntry};
use crate::resolve::resolve;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// Host names of the service; `{label}` is one label, a leading one may hold dots.
    hosts: Vec<String>,
    /// `Shape.member` = `secret` or `payload`.
    #[serde(default)]
    mark: BTreeMap<String, String>,
    /// Shapes for services whose spec has none: member = type.
    #[serde(default)]
    shapes: BTreeMap<String, BTreeMap<String, String>>,
    /// Members of these names are secret in every shape that has them.
    #[serde(default)]
    secret_names: Vec<String>,
    #[serde(default)]
    ops: BTreeMap<String, AuthoredOp>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthoredOp {
    input: Option<String>,
    output: Option<String>,
    #[serde(default)]
    query: BTreeMap<String, String>,
}

const PRIMITIVES: &[&str] = &["string", "number", "bool", "blob", "timestamp", "document"];

#[derive(Default)]
struct Model {
    shapes: BTreeMap<String, Value>,
    /// Operation name to (input shape, output shape).
    ops: BTreeMap<String, (Option<String>, Option<String>)>,
    literal: BTreeMap<String, Vec<(String, String)>>,
    target_prefix: Option<String>,
    version: String,
}

// ---------- Smithy ----------

fn smithy_name(shapes: &Map<String, Value>, m: &mut Model, id: &str) -> String {
    if let Some(p) = id.strip_prefix("smithy.api#") {
        return match p.trim_start_matches("Primitive") {
            "String" => "string",
            "Boolean" => "bool",
            "Blob" => "blob",
            "Timestamp" => "timestamp",
            "Document" => "document",
            "Unit" => "unit",
            _ => "number",
        }
        .into();
    }
    let name = id.rsplit('#').next().unwrap_or(id).to_string();
    if m.shapes.contains_key(&name) {
        return name;
    }
    m.shapes.insert(name.clone(), Value::Null);
    let shape = smithy_shape(shapes, m, id);
    m.shapes.insert(name.clone(), shape);
    name
}

fn has(v: &Value, t: &str) -> bool {
    v.pointer("/traits").and_then(|x| x.get(t)).is_some()
}

fn text<'a>(v: &'a Value, t: &str) -> Option<&'a str> {
    v.pointer("/traits")?.get(t)?.as_str()
}

fn smithy_shape(shapes: &Map<String, Value>, m: &mut Model, id: &str) -> Value {
    let Some(s) = shapes.get(id) else {
        return json!({"type": "document"});
    };
    let kind = s.get("type").and_then(Value::as_str).unwrap_or("");
    let target = |v: Option<&Value>| {
        v.and_then(|v| v.get("target"))
            .and_then(Value::as_str)
            .unwrap_or("smithy.api#Document")
            .to_string()
    };
    let mut out = Map::new();
    let ty = match kind {
        "structure" | "union" => {
            let mut members = Map::new();
            for (name, v) in s
                .get("members")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let mut mem = Map::new();
                let t = target(Some(v));
                mem.insert("shape".into(), smithy_name(shapes, m, &t).into());
                if let Some(n) = text(v, "smithy.api#jsonName").filter(|n| n != name) {
                    mem.insert("wire".into(), n.into());
                }
                // The root of a payload is named after its shape unless this says otherwise.
                let payload = has(v, "smithy.api#httpPayload");
                if let Some(n) = text(v, "smithy.api#xmlName").filter(|n| payload || n != name) {
                    mem.insert("xml".into(), n.into());
                }
                for (tr, loc) in [
                    ("smithy.api#httpQuery", "query"),
                    ("smithy.api#httpHeader", "header"),
                    ("smithy.api#httpPrefixHeaders", "prefix"),
                ] {
                    if let Some(n) = text(v, tr) {
                        mem.insert("in".into(), loc.into());
                        mem.insert("wire".into(), n.into());
                    }
                }
                for (tr, loc) in [
                    ("smithy.api#httpLabel", "path"),
                    ("smithy.api#httpPayload", "payload"),
                    ("smithy.api#httpResponseCode", "status"),
                ] {
                    if has(v, tr) {
                        mem.insert("in".into(), loc.into());
                    }
                }
                for (tr, key) in [
                    ("smithy.api#xmlFlattened", "flat"),
                    ("smithy.api#xmlAttribute", "attr"),
                    ("smithy.api#sensitive", "secret"),
                ] {
                    if has(v, tr) {
                        mem.insert(key.into(), true.into());
                    }
                }
                // Object bodies are the caller's own data.
                if shapes
                    .get(&t)
                    .is_some_and(|s| has(s, "smithy.api#streaming"))
                    || t == "smithy.api#Blob" && has(v, "smithy.api#httpPayload")
                {
                    mem.insert("payload".into(), true.into());
                }
                members.insert(name.clone(), mem.into());
            }
            out.insert("members".into(), members.into());
            "struct"
        }
        "list" | "set" => {
            let item = s.get("member");
            let t = target(item);
            out.insert("member".into(), smithy_name(shapes, m, &t).into());
            if let Some(n) = item.and_then(|v| text(v, "smithy.api#xmlName")) {
                out.insert("item".into(), n.into());
            }
            "list"
        }
        "map" => {
            for (part, key) in [("key", "key"), ("value", "value")] {
                let v = s.get(part);
                let t = target(v);
                out.insert(key.into(), smithy_name(shapes, m, &t).into());
                if let Some(n) = v.and_then(|v| text(v, "smithy.api#xmlName")) {
                    out.insert(format!("{key}Name"), n.into());
                }
            }
            "map"
        }
        "enum" | "intEnum" => {
            let values: Vec<Value> = s
                .get("members")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .map(|(name, v)| {
                    v.pointer("/traits/smithy.api#enumValue")
                        .cloned()
                        .unwrap_or_else(|| name.clone().into())
                })
                .collect();
            out.insert("enum".into(), values.into());
            "string"
        }
        "string" => {
            if let Some(e) = s
                .pointer("/traits/smithy.api#enum")
                .and_then(Value::as_array)
            {
                let values: Vec<Value> = e.iter().filter_map(|v| v.get("value").cloned()).collect();
                out.insert("enum".into(), values.into());
            }
            "string"
        }
        "boolean" => "bool",
        "blob" => "blob",
        "timestamp" => "timestamp",
        "document" => "document",
        _ => "number",
    };
    out.insert("type".into(), ty.into());
    if has(s, "smithy.api#sensitive") {
        out.insert("secret".into(), true.into());
    }
    if let Some(n) = text(s, "smithy.api#xmlName") {
        out.insert("xml".into(), n.into());
    }
    out.into()
}

fn smithy(doc: &Value, m: &mut Model) {
    let Some(shapes) = doc.get("shapes").and_then(Value::as_object) else {
        return;
    };
    for (id, s) in shapes {
        match s.get("type").and_then(Value::as_str) {
            Some("service") => {
                m.target_prefix = id.rsplit('#').next().map(str::to_string);
                if let Some(v) = s.get("version").and_then(Value::as_str) {
                    m.version = v.to_string();
                }
            }
            Some("operation") => {
                let name = id.rsplit('#').next().unwrap_or(id).to_string();
                let mut io = |k: &str| {
                    let t = s.pointer(&format!("/{k}/target"))?.as_str()?;
                    (t != "smithy.api#Unit").then(|| smithy_name(shapes, m, t))
                };
                let pair = (io("input"), io("output"));
                if let Some(q) = s
                    .pointer("/traits/smithy.api#http/uri")
                    .and_then(Value::as_str)
                    .and_then(|u| u.split_once('?'))
                    .map(|(_, q)| q)
                {
                    let pairs = q
                        .split('&')
                        .filter_map(|kv| kv.split_once('='))
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect();
                    m.literal.insert(name.clone(), pairs);
                }
                m.ops.insert(name, pair);
            }
            _ => {}
        }
    }
}

// ---------- OpenAPI and Discovery ----------

/// The model name of a schema, adding it (and what it refers to) on first use.
fn schema(defs: &Map<String, Value>, m: &mut Model, s: &Value, hint: &str) -> String {
    if let Some(r) = s.get("$ref").and_then(Value::as_str) {
        // References into files that are not vendored have no model.
        if r.contains(".json") {
            return "document".into();
        }
        let name = r.rsplit('/').next().unwrap_or(r).to_string();
        let Some(def) = defs.get(&name) else {
            return "document".into();
        };
        if !m.shapes.contains_key(&name) {
            m.shapes.insert(name.clone(), Value::Null);
            let v = schema_value(defs, m, def, &name);
            m.shapes.insert(name.clone(), v);
        }
        return name;
    }
    let plain = s.get("enum").is_none() && s.get("x-ms-secret").is_none();
    let primitive = match (
        s.get("type").and_then(Value::as_str),
        s.get("format").and_then(Value::as_str),
    ) {
        (Some("string"), Some("date-time" | "google-datetime" | "date-time-rfc1123")) => {
            Some("timestamp")
        }
        (Some("string"), Some("byte")) => Some("blob"),
        (Some("string"), _) if plain => Some("string"),
        (Some("integer"), Some("unixtime")) => Some("timestamp"),
        (Some("integer" | "number"), _) => Some("number"),
        (Some("boolean"), _) => Some("bool"),
        _ => None,
    };
    if let Some(p) = primitive {
        return p.into();
    }
    let v = schema_value(defs, m, s, hint);
    if v == json!({"type": "document"}) {
        return "document".into();
    }
    let mut name = hint.to_string();
    let mut n = 1;
    while m.shapes.get(&name).is_some_and(|x| *x != v) || defs.contains_key(&name) {
        n += 1;
        name = format!("{hint}{n}");
    }
    m.shapes.insert(name.clone(), v);
    name
}

fn properties(defs: &Map<String, Value>, s: &Value, depth: u8, out: &mut Vec<(String, Value)>) {
    if depth > 8 {
        return;
    }
    for part in s
        .get("allOf")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match part.get("$ref").and_then(Value::as_str) {
            Some(r) => {
                if let Some(base) = defs.get(r.rsplit('/').next().unwrap_or(r)) {
                    properties(defs, base, depth + 1, out);
                }
            }
            None => properties(defs, part, depth + 1, out),
        }
    }
    for (k, v) in s
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if !out.iter().any(|(n, _)| n == k) {
            out.push((k.clone(), v.clone()));
        }
    }
}

fn schema_value(defs: &Map<String, Value>, m: &mut Model, s: &Value, hint: &str) -> Value {
    let secret = s.get("x-ms-secret").and_then(Value::as_bool) == Some(true);
    let mut out = Map::new();
    if secret {
        out.insert("secret".into(), true.into());
    }
    if s.get("properties").is_some() || s.get("allOf").is_some() {
        let mut props = Vec::new();
        properties(defs, s, 0, &mut props);
        let mut members = Map::new();
        for (name, p) in props {
            let mut mem = Map::new();
            let shape = schema(defs, m, &p, &format!("{hint}.{name}"));
            mem.insert("shape".into(), shape.into());
            if p.get("x-ms-secret").and_then(Value::as_bool) == Some(true) {
                mem.insert("secret".into(), true.into());
            }
            members.insert(name, mem.into());
        }
        out.insert("type".into(), "struct".into());
        out.insert("members".into(), members.into());
        return out.into();
    }
    match s.get("type").and_then(Value::as_str) {
        Some("array") => {
            let item = s.get("items").cloned().unwrap_or(Value::Null);
            let shape = schema(defs, m, &item, &format!("{hint}.item"));
            out.insert("type".into(), "list".into());
            out.insert("member".into(), shape.into());
        }
        Some("object") if s.get("additionalProperties").is_some_and(Value::is_object) => {
            let v = s["additionalProperties"].clone();
            let shape = schema(defs, m, &v, &format!("{hint}.value"));
            out.insert("type".into(), "map".into());
            out.insert("key".into(), "string".into());
            out.insert("value".into(), shape.into());
        }
        Some("string") => {
            out.insert("type".into(), "string".into());
            if let Some(e) = s.get("enum") {
                out.insert("enum".into(), e.clone());
            }
        }
        _ => {
            out.insert("type".into(), "document".into());
        }
    }
    out.into()
}

/// A struct of an operation's parameters and `body`.
fn input(m: &mut Model, op: &str, members: Map<String, Value>) -> Option<String> {
    if members.is_empty() {
        return None;
    }
    let name = format!("{op}.input");
    m.shapes
        .insert(name.clone(), json!({"type": "struct", "members": members}));
    Some(name)
}

fn parameter(
    defs: &Map<String, Value>,
    m: &mut Model,
    members: &mut Map<String, Value>,
    name: &str,
    p: &Value,
    op: &str,
) {
    let loc = p
        .get("in")
        .or_else(|| p.get("location"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if loc == "body" {
        let shape = schema(
            defs,
            m,
            p.get("schema").unwrap_or(&Value::Null),
            &format!("{op}.body"),
        );
        members.insert("body".into(), json!({"shape": shape, "in": "payload"}));
        return;
    }
    if !matches!(loc, "path" | "query" | "header") {
        return;
    }
    let shape = schema(
        defs,
        m,
        p.get("schema").unwrap_or(p),
        &format!("{op}.{name}"),
    );
    let mut mem = json!({"shape": shape, "in": loc});
    if p.get("x-ms-secret").is_some() {
        mem["secret"] = true.into();
    }
    members.insert(name.to_string(), mem);
}

fn openapi(doc: &Value, m: &mut Model) {
    let defs = doc
        .get("definitions")
        .or_else(|| doc.pointer("/components/schemas"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for item in doc
        .get("paths")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|p| p.values())
    {
        let shared = item.get("parameters").and_then(Value::as_array);
        for op in item.as_object().into_iter().flat_map(|o| o.values()) {
            let Some(id) = op.get("operationId").and_then(Value::as_str) else {
                continue;
            };
            let mut members = Map::new();
            let own = op.get("parameters").and_then(Value::as_array);
            for p in shared.into_iter().chain(own).flatten() {
                let p = match p.get("$ref").and_then(Value::as_str) {
                    Some(r) => match r
                        .strip_prefix("#/parameters/")
                        .and_then(|n| doc.pointer("/parameters")?.get(n))
                    {
                        Some(p) => p,
                        None => continue,
                    },
                    None => p,
                };
                let name = p.get("name").and_then(Value::as_str).unwrap_or("");
                parameter(&defs, m, &mut members, name, p, id);
            }
            if let Some(s) = op.pointer("/requestBody/content/application~1json/schema") {
                let shape = schema(&defs, m, s, &format!("{id}.body"));
                members.insert("body".into(), json!({"shape": shape, "in": "payload"}));
            }
            let output = ["200", "201", "202"].iter().find_map(|c| {
                let r = op.pointer(&format!("/responses/{c}"))?;
                r.get("schema")
                    .or_else(|| r.pointer("/content/application~1json/schema"))
            });
            let output = output
                .map(|s| schema(&defs, m, s, &format!("{id}.output")))
                .filter(|s| s != "document");
            let input = input(m, id, members);
            m.ops.entry(id.to_string()).or_insert((input, output));
        }
    }
}

fn discovery(doc: &Value, m: &mut Model) {
    let service = doc.get("name").and_then(Value::as_str).unwrap_or("");
    let defs = doc
        .get("schemas")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    fn walk(r: &Value, service: &str, defs: &Map<String, Value>, m: &mut Model) {
        for method in r
            .get("methods")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|x| x.values())
        {
            let id = method.get("id").and_then(Value::as_str).unwrap_or("");
            let op = id
                .strip_prefix(&format!("{service}."))
                .unwrap_or(id)
                .to_string();
            let mut members = Map::new();
            for (name, p) in method
                .get("parameters")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                // Path labels are read from the route; only the query needs declaring.
                if p.get("location").and_then(Value::as_str) == Some("query") {
                    parameter(defs, m, &mut members, name, p, &op);
                }
            }
            if let Some(s) = method.get("request") {
                let shape = schema(defs, m, s, &format!("{op}.body"));
                members.insert("body".into(), json!({"shape": shape, "in": "payload"}));
            }
            let output = method.get("response").map(|s| schema(defs, m, s, &op));
            let input = input(m, &op, members);
            m.ops.insert(op, (input, output));
        }
        for c in r
            .get("resources")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|c| c.values())
        {
            walk(c, service, defs, m);
        }
    }
    walk(doc, service, &defs, m);
}

// ---------- shapes written by hand ----------

/// `string`, `number`, `bool`, `blob`, `timestamp`, `document`, a shape name, `[type]` for a
/// list or `{type}` for a map with string keys.
fn authored_type(m: &mut Model, ty: &str) -> String {
    let inner = |a, b| ty.strip_prefix(a).and_then(|t: &str| t.strip_suffix(b));
    let shape = if let Some(item) = inner('[', ']') {
        json!({"type": "list", "member": authored_type(m, item)})
    } else if let Some(value) = inner('{', '}') {
        json!({"type": "map", "key": "string", "value": authored_type(m, value)})
    } else {
        return ty.to_string();
    };
    m.shapes.insert(ty.to_string(), shape);
    ty.to_string()
}

fn authored(cfg: &Config, m: &mut Model) -> Result<()> {
    for (name, members) in &cfg.shapes {
        let mut out = Map::new();
        for (member, decl) in members {
            let mut words = decl.split_whitespace();
            let ty = words.next().context("empty member type")?;
            let mut mem = Map::new();
            mem.insert("shape".into(), authored_type(m, ty).into());
            for flag in words {
                mem.insert(flag.to_string(), true.into());
            }
            out.insert(member.clone(), mem.into());
        }
        m.shapes
            .insert(name.clone(), json!({"type": "struct", "members": out}));
    }
    for (op, a) in &cfg.ops {
        let mut members = Map::new();
        for (name, ty) in &a.query {
            let shape = authored_type(m, ty);
            members.insert(name.clone(), json!({"shape": shape, "in": "query"}));
        }
        if let Some(body) = &a.input {
            let shape = authored_type(m, body);
            members.insert("body".into(), json!({"shape": shape, "in": "payload"}));
        }
        let output = a.output.as_ref().map(|o| authored_type(m, o));
        let input = input(m, op, members);
        m.ops.insert(op.clone(), (input, output));
    }
    Ok(())
}

// ---------- output ----------

fn check_names(m: &Model, file: &str) -> Result<()> {
    let known = |n: &str| PRIMITIVES.contains(&n) || n == "unit" || m.shapes.contains_key(n);
    for (name, s) in &m.shapes {
        let refs = s
            .get("members")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|x| x.values())
            .filter_map(|v| v.get("shape"))
            .chain(["member", "key", "value"].iter().filter_map(|k| s.get(*k)))
            .filter_map(Value::as_str);
        for r in refs {
            if !known(r) {
                bail!("{file}: shape `{name}` refers to unknown `{r}`");
            }
        }
    }
    Ok(())
}

fn render(e: &ServiceEntry, cfg: &Config) -> Result<String> {
    let resolved = resolve(e)?;
    let api = &e.toml.service.api;
    let mut m = Model {
        version: api.version.clone(),
        ..Model::default()
    };
    for rel in std::iter::once(&api.spec).chain(api.extra_specs.iter()) {
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(root().join(rel))?)?;
        match api.format.as_str() {
            "smithy" => smithy(&doc, &mut m),
            "discovery" => discovery(&doc, &mut m),
            _ => openapi(&doc, &mut m),
        }
    }
    authored(cfg, &mut m)?;
    let file = format!("{}/{}", e.toml.service.cloud, e.toml.service.name);
    for (key, mark) in &cfg.mark {
        let (shape, member) = key
            .rsplit_once('.')
            .with_context(|| format!("{file}: mark `{key}` is not Shape.member"))?;
        if !matches!(mark.as_str(), "secret" | "payload") {
            bail!("{file}: mark `{key}` is neither secret nor payload");
        }
        let Some(mem) = m
            .shapes
            .get_mut(shape)
            .and_then(|s| s.get_mut("members"))
            .and_then(|s| s.get_mut(member))
        else {
            bail!("{file}: mark `{key}` names no member");
        };
        mem[mark.as_str()] = true.into();
    }
    let lists: BTreeSet<String> = m
        .shapes
        .iter()
        .filter(|(_, s)| s.get("type").and_then(Value::as_str) == Some("list"))
        .map(|(name, _)| name.clone())
        .collect();
    for shape in m.shapes.values_mut() {
        let members = shape.get_mut("members").and_then(Value::as_object_mut);
        for (name, mem) in members.into_iter().flatten() {
            let ty = mem.get("shape").and_then(Value::as_str).unwrap_or("");
            let plain = ty != "bool" && !lists.contains(ty);
            if plain && cfg.secret_names.contains(name) {
                mem["secret"] = true.into();
            }
        }
    }
    check_names(&m, &file)?;
    let protocol = match resolved.protocol.as_str() {
        "awsJson1_0" | "awsJson1_1" | "awsQuery" | "restXml" | "restJson1" => &resolved.protocol,
        _ => "restJson1",
    };
    let line = |v: &Value| serde_json::to_string(v);
    let mut ops = Vec::new();
    for op in &resolved.ops {
        let Some((input, output)) = m.ops.get(&op.name) else {
            continue;
        };
        // An excerpt may name an operation without saying what it carries.
        let excerpt = api.format == "openapi";
        if excerpt && input.is_none() && output.is_none() && !cfg.ops.contains_key(&op.name) {
            continue;
        }
        let routes: Vec<Value> = std::iter::once(&op.matcher)
            .chain(op.alt_matchers.iter())
            .filter_map(|r| match r {
                Matcher::Rest {
                    method,
                    path,
                    query,
                } => Some(json!({"method": method, "path": path, "query": query})),
                Matcher::Target(t) if protocol.starts_with("awsJson") => Some(json!({"target": t})),
                Matcher::QueryAction(a) if protocol == "awsQuery" => Some(json!({"action": a})),
                _ => None,
            })
            .collect();
        if routes.is_empty() {
            continue;
        }
        let mut v = json!({"routes": routes});
        if let Some(i) = input {
            v["in"] = i.clone().into();
        }
        if let Some(o) = output {
            v["out"] = o.clone().into();
        }
        if let Some(l) = m.literal.get(&op.name).filter(|l| !l.is_empty()) {
            v["literal"] = json!(l);
        }
        ops.push(format!("{}:{}", line(&op.name.clone().into())?, line(&v)?));
    }
    let mut shapes = Vec::new();
    for (name, s) in &m.shapes {
        shapes.push(format!("{}:{}", line(&name.clone().into())?, line(s)?));
    }
    let head = json!({
        "cloud": e.toml.service.cloud,
        "service": e.toml.service.name,
        "protocol": protocol,
        "signing": resolved.signing_name,
        "target_prefix": m.target_prefix,
        "version": m.version,
        "hosts": cfg.hosts,
    });
    let head = line(&head)?;
    Ok(format!(
        "{},\n\"ops\":{{\n{}\n}},\n\"shapes\":{{\n{}\n}}}}\n",
        head.trim_end_matches('}'),
        ops.join(",\n"),
        shapes.join(",\n")
    ))
}

/// Writes `crates/mcle-parity/gen/`.
pub fn run(check: bool, stale: &mut Vec<String>) -> Result<()> {
    let dir = root().join("crates").join("mcle-parity").join("gen");
    let mut files = BTreeMap::new();
    for e in crate::manifest::load_all()? {
        let path = e.dir.join("parity.toml");
        if !path.exists() {
            continue;
        }
        let cfg: Config = toml::from_str(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("parsing {}", path.display()))?;
        let name = format!("{}-{}.json", e.toml.service.cloud, e.toml.service.name);
        files.insert(name, render(&e, &cfg)?);
    }
    let mut index = String::from(
        "// @generated by `cargo xtask codegen`. DO NOT EDIT.\npub(crate) static MODELS: &[&str] = &[\n",
    );
    for name in files.keys() {
        index.push_str(&format!("    include_str!({name:?}),\n"));
    }
    index.push_str("];\n");
    files.insert("mod.rs".into(), index);
    for (name, text) in files {
        let path = dir.join(&name);
        if std::fs::read_to_string(&path).unwrap_or_default() == text {
            continue;
        }
        let rel = format!("crates/mcle-parity/gen/{name}");
        if check {
            stale.push(rel);
        } else {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(&path, text)?;
            println!("codegen: wrote {rel}");
        }
    }
    Ok(())
}
