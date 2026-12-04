use crate::ir::{guess_crud, last_path_param, snake, IrOp, IrService, Matcher, Verb};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::collections::BTreeMap;

// In SDK preference order: clients pick the first protocol they support.
const PROTOCOLS: &[(&str, &str)] = &[
    ("smithy.protocols#rpcv2Cbor", "rpcv2Cbor"),
    ("aws.protocols#awsJson1_0", "awsJson1_0"),
    ("aws.protocols#awsJson1_1", "awsJson1_1"),
    ("aws.protocols#restJson1", "restJson1"),
    ("aws.protocols#restXml", "restXml"),
    ("aws.protocols#awsQuery", "awsQuery"),
    ("aws.protocols#ec2Query", "ec2Query"),
];

/// Protocols the service shape declares, in SDK preference order.
pub fn protocols(doc: &Value) -> Vec<String> {
    let traits = doc
        .get("shapes")
        .and_then(Value::as_object)
        .and_then(|s| {
            s.values()
                .find(|v| v.get("type").and_then(Value::as_str) == Some("service"))
        })
        .and_then(|s| s.get("traits"));
    PROTOCOLS
        .iter()
        .filter(|(k, _)| traits.is_some_and(|t| t.get(*k).is_some()))
        .map(|(_, v)| v.to_string())
        .collect()
}

fn short(id: &str) -> &str {
    id.rsplit('#').next().unwrap_or(id)
}

pub fn parse(doc: &Value) -> Result<IrService> {
    let shapes = doc
        .get("shapes")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("smithy: missing `shapes`"))?;
    let (svc_id, svc) = shapes
        .iter()
        .find(|(_, s)| s.get("type").and_then(Value::as_str) == Some("service"))
        .ok_or_else(|| anyhow!("smithy: no service shape"))?;
    let traits = svc.get("traits").cloned().unwrap_or(Value::Null);
    let declared = protocols(doc);
    let protocol = declared
        .first()
        .cloned()
        .unwrap_or_else(|| "awsJson1_1".into());
    let arn_ns = traits
        .pointer("/aws.api#service/arnNamespace")
        .and_then(Value::as_str)
        .or_else(|| {
            traits
                .pointer("/aws.auth#sigv4/name")
                .and_then(Value::as_str)
        })
        .unwrap_or("unknown")
        .to_string();
    let signing = traits
        .pointer("/aws.auth#sigv4/name")
        .and_then(Value::as_str)
        .unwrap_or(&arn_ns)
        .to_string();
    let svc_short = short(svc_id).to_string();

    let mut ops: BTreeMap<String, Option<(String, Verb)>> = BTreeMap::new();
    let targets = |v: Option<&Value>| -> Vec<String> {
        v.and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.get("target").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    for t in targets(svc.get("operations")) {
        ops.entry(t).or_insert(None);
    }
    let mut stack = targets(svc.get("resources"));
    while let Some(rid) = stack.pop() {
        let Some(r) = shapes.get(&rid) else { continue };
        let rname = snake(short(&rid));
        for (k, verb) in [
            ("create", Verb::Create),
            ("put", Verb::Upsert),
            ("read", Verb::Read),
            ("update", Verb::Update),
            ("delete", Verb::Delete),
            ("list", Verb::List),
        ] {
            if let Some(t) = r.pointer(&format!("/{k}/target")).and_then(Value::as_str) {
                ops.insert(t.to_string(), Some((rname.clone(), verb)));
            }
        }
        for t in targets(r.get("operations"))
            .into_iter()
            .chain(targets(r.get("collectionOperations")))
        {
            ops.entry(t).or_insert(None);
        }
        stack.extend(targets(r.get("resources")));
    }

    let mut out = Vec::new();
    for (oid, lifecycle) in ops {
        let Some(op) = shapes.get(&oid) else { continue };
        let name = short(&oid).to_string();
        let otraits = op.get("traits").cloned().unwrap_or(Value::Null);
        let rpc = |p: &str| match p {
            "awsJson1_0" | "awsJson1_1" => Some(Matcher::Target(format!("{svc_short}.{name}"))),
            "awsQuery" | "ec2Query" => Some(Matcher::QueryAction(name.clone())),
            "rpcv2Cbor" => Some(Matcher::Rest {
                method: "POST".into(),
                path: format!("/service/{svc_short}/operation/{name}"),
                query: vec![],
            }),
            _ => None,
        };
        // RPC services answer every RPC protocol their model declares, so older clients work.
        let mut alt_matchers: Vec<Matcher> = Vec::new();
        if rpc(&protocol).is_some() {
            for p in declared.iter().skip(1) {
                if let Some(m) = rpc(p).filter(|m| !alt_matchers.contains(m)) {
                    alt_matchers.push(m);
                }
            }
        }
        let matcher = match rpc(&protocol) {
            Some(m) => m,
            None => {
                let method = otraits
                    .pointer("/smithy.api#http/method")
                    .and_then(Value::as_str)
                    .unwrap_or("POST");
                let uri = otraits
                    .pointer("/smithy.api#http/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("/");
                let (path, q) = uri.split_once('?').unwrap_or((uri, ""));
                let query = q
                    .split('&')
                    .filter(|s| !s.is_empty())
                    .map(|kv| kv.split('=').next().unwrap_or(kv).to_string())
                    // `x-id=<Op>` is sent by some SDKs only (not botocore), so it can't be required.
                    .filter(|k| k != "x-id")
                    .collect::<Vec<String>>();
                // Required `httpQuery` members also identify the op (`?uploadId=` on AbortMultipartUpload).
                let mut query = query;
                if let Some(members) = op
                    .pointer("/input/target")
                    .and_then(Value::as_str)
                    .and_then(|t| shapes.get(t))
                    .and_then(|i| i.get("members"))
                    .and_then(Value::as_object)
                {
                    for m in members.values() {
                        let required = m.pointer("/traits/smithy.api#required").is_some();
                        if let (true, Some(q)) = (
                            required,
                            m.pointer("/traits/smithy.api#httpQuery")
                                .and_then(Value::as_str),
                        ) {
                            if !query.iter().any(|x| x == q) {
                                query.push(q.to_string());
                            }
                        }
                    }
                }
                Matcher::Rest {
                    method: method.into(),
                    path: path.into(),
                    query,
                }
            }
        };
        let input = op
            .pointer("/input/target")
            .and_then(Value::as_str)
            .and_then(|t| shapes.get(t));
        let token = input
            .and_then(|i| i.get("members"))
            .and_then(Value::as_object)
            .and_then(|m| {
                m.iter()
                    .find(|(_, mv)| mv.pointer("/traits/smithy.api#idempotencyToken").is_some())
                    .map(|(k, _)| k.clone())
            });
        let idempotency = match token {
            Some(t) => format!("token:{t}"),
            None if otraits.get("smithy.api#idempotent").is_some()
                || otraits.get("smithy.api#readonly").is_some() =>
            {
                "natural".into()
            }
            None => "none".into(),
        };
        let last = match &matcher {
            Matcher::Rest { path, .. } => last_path_param(path),
            _ => None,
        };
        out.push(IrOp {
            alt_matchers,
            iam_action: format!("{arn_ns}:{name}"),
            crud_guess: lifecycle.or_else(|| guess_crud(&name)),
            lro: "none".into(),
            last_path_param: last,
            idempotency,
            name,
            matcher,
        });
    }
    Ok(IrService {
        protocol,
        signing_name: signing,
        ops: out,
    })
}

/// XML serialization hints for the outputs of `ops` (by short name): `xml.ns`,
/// `xml.name.<Member>` (xmlName), `xml.item.<Member>` (list member xmlName),
/// `xml.flat.<Member>` (xmlFlattened), `xml.map.<Member>` (map-typed member).
/// `cbor.time.<member>` / `cbor.float.<member>` for timestamp and floating-point members
/// reachable from the outputs of `ops` (CBOR keeps these types; JSON does not).
pub fn cbor_hints(doc: &Value, ops: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(shapes) = doc.get("shapes").and_then(Value::as_object) else {
        return out;
    };
    let mut stack: Vec<String> = shapes
        .iter()
        .filter(|(id, s)| {
            s.get("type").and_then(Value::as_str) == Some("operation")
                && ops.iter().any(|o| o == short(id))
        })
        .filter_map(|(_, s)| s.pointer("/output/target").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(shape) = shapes.get(&id) else {
            continue;
        };
        let children: Vec<(Option<&String>, &Value)> =
            match shape.get("type").and_then(Value::as_str) {
                Some("structure" | "union") => shape
                    .get("members")
                    .and_then(Value::as_object)
                    .map(|m| m.iter().map(|(k, v)| (Some(k), v)).collect())
                    .unwrap_or_default(),
                Some("list" | "set") => shape
                    .get("member")
                    .map(|m| vec![(None, m)])
                    .unwrap_or_default(),
                Some("map") => shape
                    .get("value")
                    .map(|m| vec![(None, m)])
                    .unwrap_or_default(),
                _ => vec![],
            };
        for (name, m) in children {
            let Some(target) = m.get("target").and_then(Value::as_str) else {
                continue;
            };
            let ty = match target {
                "smithy.api#Timestamp" => Some("timestamp"),
                "smithy.api#Float" | "smithy.api#Double" => Some("double"),
                t => shapes
                    .get(t)
                    .and_then(|s| s.get("type"))
                    .and_then(Value::as_str),
            };
            match (ty, name) {
                (Some("timestamp"), Some(n)) => {
                    out.insert(format!("cbor.time.{n}"), "1".into());
                }
                (Some("float" | "double"), Some(n)) => {
                    out.insert(format!("cbor.float.{n}"), "1".into());
                }
                (Some("timestamp" | "float" | "double"), None) => {}
                _ => stack.push(target.to_string()),
            }
        }
    }
    out
}

pub fn xml_hints(doc: &Value, ops: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(shapes) = doc.get("shapes").and_then(Value::as_object) else {
        return out;
    };
    if let Some(ns) = shapes
        .values()
        .find(|s| s.get("type").and_then(Value::as_str) == Some("service"))
        .and_then(|s| s.pointer("/traits/smithy.api#xmlNamespace/uri"))
        .and_then(Value::as_str)
    {
        out.insert("xml.ns".into(), ns.to_string());
    }
    for (id, s) in shapes.iter().filter(|(id, s)| {
        s.get("type").and_then(Value::as_str) == Some("operation")
            && ops.iter().any(|o| o == short(id))
    }) {
        let output = s
            .pointer("/output/target")
            .and_then(Value::as_str)
            .and_then(|t| shapes.get(t));
        // A structure `httpPayload` member is the document root (its xmlName, its target's, or its name).
        let payload_root = output
            .and_then(|o| o.get("members"))
            .and_then(Value::as_object)
            .and_then(|m| {
                m.iter()
                    .find(|(_, v)| v.pointer("/traits/smithy.api#httpPayload").is_some())
            })
            .and_then(|(name, m)| {
                let target = m
                    .get("target")
                    .and_then(Value::as_str)
                    .and_then(|t| shapes.get(t))?;
                if target.get("type").and_then(Value::as_str) != Some("structure") {
                    return None;
                }
                m.pointer("/traits/smithy.api#xmlName")
                    .or_else(|| target.pointer("/traits/smithy.api#xmlName"))
                    .and_then(Value::as_str)
                    .or(Some(name.as_str()))
            });
        let root = payload_root.or_else(|| {
            output
                .and_then(|o| o.pointer("/traits/smithy.api#xmlName"))
                .and_then(Value::as_str)
        });
        if let Some(r) = root {
            out.insert(format!("xml_root.{}", short(id)), r.to_string());
        }
    }
    let mut stack: Vec<String> = shapes
        .iter()
        .filter(|(id, s)| {
            s.get("type").and_then(Value::as_str) == Some("operation")
                && ops.iter().any(|o| o == short(id))
        })
        .filter_map(|(_, s)| s.pointer("/output/target").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    // Top-level output members get op-scoped names: two ops may name the same member differently.
    for (id, s) in shapes.iter().filter(|(id, s)| {
        s.get("type").and_then(Value::as_str) == Some("operation")
            && ops.iter().any(|o| o == short(id))
    }) {
        let members = s
            .pointer("/output/target")
            .and_then(Value::as_str)
            .and_then(|t| shapes.get(t))
            .and_then(|o| o.get("members"))
            .and_then(Value::as_object);
        for (name, m) in members.into_iter().flatten() {
            if let Some(x) = m
                .pointer("/traits/smithy.api#xmlName")
                .and_then(Value::as_str)
            {
                out.insert(format!("xml.name.{}.{name}", short(id)), x.to_string());
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(shape) = shapes.get(&id) else {
            continue;
        };
        let Some(members) = shape.get("members").and_then(Value::as_object) else {
            continue;
        };
        for (name, m) in members {
            let target = m.get("target").and_then(Value::as_str).unwrap_or_default();
            let traits = m.get("traits");
            let tr = |k: &str| traits.and_then(|t| t.get(k));
            if let Some(x) = tr("smithy.api#xmlName").and_then(Value::as_str) {
                out.entry(format!("xml.name.{name}"))
                    .or_insert_with(|| x.to_string());
            }
            if tr("smithy.api#xmlFlattened").is_some() {
                out.entry(format!("xml.flat.{name}"))
                    .or_insert_with(|| "1".into());
            }
            let Some(t) = shapes.get(target) else {
                continue;
            };
            match t.get("type").and_then(Value::as_str) {
                Some("list" | "set") => {
                    if let Some(x) = t
                        .pointer("/member/traits/smithy.api#xmlName")
                        .and_then(Value::as_str)
                    {
                        out.entry(format!("xml.item.{name}"))
                            .or_insert_with(|| x.to_string());
                    }
                    if let Some(inner) = t.pointer("/member/target").and_then(Value::as_str) {
                        stack.push(inner.to_string());
                    }
                }
                Some("map") => {
                    out.entry(format!("xml.map.{name}"))
                        .or_insert_with(|| "1".into());
                    if let Some(inner) = t.pointer("/value/target").and_then(Value::as_str) {
                        stack.push(inner.to_string());
                    }
                }
                Some("structure" | "union") => stack.push(target.to_string()),
                _ => {}
            }
        }
    }
    out
}

/// The `smithy.api#http` success code of operation `op` (short name), when declared.
pub fn http_code(doc: &Value, op: &str) -> Option<u64> {
    doc.get("shapes")?
        .as_object()?
        .iter()
        .find(|(id, s)| {
            short(id) == op && s.get("type").and_then(Value::as_str) == Some("operation")
        })
        .and_then(|(_, s)| s.pointer("/traits/smithy.api#http/code"))
        .and_then(Value::as_u64)
}
