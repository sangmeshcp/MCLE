//! Wire messages to and from values that hold only modelled members.

use crate::model::{Member, Model, Op, Shape};
use mcle_sdk::util::parse_query;
use serde_json::{Map, Number, Value};

/// A request or response, its body already de-chunked and decompressed.
#[derive(Clone, Debug, Default)]
pub struct Message {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub status: u16,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The body could not be decoded, so `body` is not what was sent.
    pub unreadable: bool,
}

impl Message {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

const MAX_DEPTH: u8 = 24;

pub fn encode_segment(s: &str, keep_slash: bool) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || keep_slash && b == b'/' {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn form_pairs(body: &[u8]) -> Vec<(String, String)> {
    parse_query(&String::from_utf8_lossy(body))
}

fn scalar(shape: &Shape, text: &str) -> Value {
    match shape.kind.as_str() {
        "number" => text
            .parse::<i64>()
            .map(Value::from)
            .ok()
            .or_else(|| {
                text.parse::<f64>()
                    .ok()
                    .and_then(Number::from_f64)
                    .map(Value::Number)
            })
            .unwrap_or_else(|| text.into()),
        "bool" => match text {
            "true" => true.into(),
            "false" => false.into(),
            _ => text.into(),
        },
        _ => text.into(),
    }
}

fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

// ---------- JSON ----------

/// The modelled part of `v`. A value of the wrong type is dropped, not carried over.
pub fn from_json(model: &Model, shape: &str, v: &Value, depth: u8) -> Option<Value> {
    let s = model.shape(shape);
    if depth > MAX_DEPTH || v.is_null() {
        return None;
    }
    match (s.kind.as_str(), v) {
        ("struct", Value::Object(o)) => {
            let mut out = Map::new();
            for (name, m) in &s.members {
                let found = o.get(m.wire.as_deref().unwrap_or(name));
                if let Some(x) = found.and_then(|x| from_json(model, &m.shape, x, depth + 1)) {
                    out.insert(name.clone(), x);
                }
            }
            Some(out.into())
        }
        ("list", Value::Array(a)) => {
            let item = s.member.as_deref()?;
            Some(Value::Array(
                a.iter()
                    .filter_map(|x| from_json(model, item, x, depth + 1))
                    .collect(),
            ))
        }
        ("map", Value::Object(o)) => {
            let value = s.value.as_deref()?;
            Some(Value::Object(
                o.iter()
                    .filter_map(|(k, x)| Some((k.clone(), from_json(model, value, x, depth + 1)?)))
                    .collect(),
            ))
        }
        ("document", v) => Some(v.clone()),
        ("struct" | "list" | "map", _) => None,
        (_, Value::Object(_) | Value::Array(_)) => None,
        (_, v) => Some(v.clone()),
    }
}

/// `v` with wire names, for sending.
pub fn to_json(model: &Model, shape: &str, v: &Value) -> Value {
    let s = model.shape(shape);
    match (s.kind.as_str(), v) {
        ("struct", Value::Object(o)) => Value::Object(
            s.members
                .iter()
                .filter_map(|(name, m)| {
                    let wire = m.wire.as_deref().unwrap_or(name).to_string();
                    Some((wire, to_json(model, &m.shape, o.get(name)?)))
                })
                .collect(),
        ),
        ("list", Value::Array(a)) => {
            let item = s.member.as_deref().unwrap_or("document");
            Value::Array(a.iter().map(|x| to_json(model, item, x)).collect())
        }
        ("map", Value::Object(o)) => {
            let value = s.value.as_deref().unwrap_or("document");
            Value::Object(
                o.iter()
                    .map(|(k, x)| (k.clone(), to_json(model, value, x)))
                    .collect(),
            )
        }
        (_, v) => v.clone(),
    }
}

// ---------- awsQuery ----------

fn from_form(
    model: &Model,
    shape: &str,
    member: Option<&Member>,
    pairs: &[(String, String)],
    prefix: &str,
    depth: u8,
) -> Option<Value> {
    let s = model.shape(shape);
    if depth > MAX_DEPTH {
        return None;
    }
    let under = |p: &str| {
        pairs
            .iter()
            .any(|(k, _)| k == p || k.strip_prefix(p).is_some_and(|r| r.starts_with('.')))
    };
    let flat = member.is_some_and(|m| m.flat);
    match s.kind.as_str() {
        "struct" => {
            let mut out = Map::new();
            for (name, m) in &s.members {
                let wire = m.xml.as_deref().unwrap_or(name);
                let key = if prefix.is_empty() {
                    wire.to_string()
                } else {
                    format!("{prefix}.{wire}")
                };
                if let Some(v) = from_form(model, &m.shape, Some(m), pairs, &key, depth + 1) {
                    out.insert(name.clone(), v);
                }
            }
            (!out.is_empty() || prefix.is_empty()).then(|| out.into())
        }
        "list" | "map" => {
            let entry = match (s.kind.as_str(), flat) {
                (_, true) => prefix.to_string(),
                ("list", _) => format!("{prefix}.{}", s.item.as_deref().unwrap_or("member")),
                _ => format!("{prefix}.entry"),
            };
            let mut list = Vec::new();
            let mut map = Map::new();
            for n in 1.. {
                let at = format!("{entry}.{n}");
                if !under(&at) {
                    break;
                }
                if s.kind == "list" {
                    let item = s.member.as_deref()?;
                    list.extend(from_form(model, item, None, pairs, &at, depth + 1));
                } else {
                    let key = format!("{at}.{}", s.key_name.as_deref().unwrap_or("key"));
                    let value = format!("{at}.{}", s.value_name.as_deref().unwrap_or("value"));
                    let k = pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v);
                    let v = from_form(model, s.value.as_deref()?, None, pairs, &value, depth + 1);
                    if let (Some(k), Some(v)) = (k, v) {
                        map.insert(k.clone(), v);
                    }
                }
            }
            // An empty list is sent as the bare name.
            let present = under(prefix);
            present.then(|| match s.kind.as_str() {
                "list" => list.into(),
                _ => map.into(),
            })
        }
        _ => pairs
            .iter()
            .find(|(k, _)| k == prefix)
            .map(|(_, v)| scalar(s, v)),
    }
}

fn to_form(
    model: &Model,
    shape: &str,
    member: Option<&Member>,
    v: &Value,
    prefix: &str,
    out: &mut Vec<(String, String)>,
) {
    let s = model.shape(shape);
    let flat = member.is_some_and(|m| m.flat);
    match (s.kind.as_str(), v) {
        ("struct", Value::Object(o)) => {
            for (name, m) in &s.members {
                let wire = m.xml.as_deref().unwrap_or(name);
                let key = if prefix.is_empty() {
                    wire.to_string()
                } else {
                    format!("{prefix}.{wire}")
                };
                if let Some(x) = o.get(name) {
                    to_form(model, &m.shape, Some(m), x, &key, out);
                }
            }
        }
        ("list", Value::Array(a)) => {
            let item = s.item.as_deref().unwrap_or("member");
            if a.is_empty() {
                out.push((prefix.to_string(), String::new()));
            }
            for (i, x) in a.iter().enumerate() {
                let at = match flat {
                    true => format!("{prefix}.{}", i + 1),
                    false => format!("{prefix}.{item}.{}", i + 1),
                };
                to_form(
                    model,
                    s.member.as_deref().unwrap_or("string"),
                    None,
                    x,
                    &at,
                    out,
                );
            }
        }
        ("map", Value::Object(o)) => {
            for (i, (k, x)) in o.iter().enumerate() {
                let at = match flat {
                    true => format!("{prefix}.{}", i + 1),
                    false => format!("{prefix}.entry.{}", i + 1),
                };
                let key = format!("{at}.{}", s.key_name.as_deref().unwrap_or("key"));
                out.push((key, k.clone()));
                let value = format!("{at}.{}", s.value_name.as_deref().unwrap_or("value"));
                to_form(
                    model,
                    s.value.as_deref().unwrap_or("string"),
                    None,
                    x,
                    &value,
                    out,
                );
            }
        }
        (_, v) => out.push((prefix.to_string(), plain(v))),
    }
}

// ---------- XML ----------

#[derive(Debug, Default)]
pub struct Element {
    pub name: String,
    attrs: Vec<(String, String)>,
    pub children: Vec<Element>,
    pub text: String,
}

impl Element {
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }
}

pub fn parse_xml(raw: &[u8]) -> Option<Element> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(raw);
    let mut stack = vec![Element::default()];
    let mut buf = Vec::new();
    let local = |name: &str| name.rsplit(':').next().unwrap_or(name).to_string();
    loop {
        match reader.read_event_into(&mut buf).ok()? {
            Event::Start(e) => {
                if stack.len() > usize::from(MAX_DEPTH) {
                    return None;
                }
                let mut el = Element {
                    name: AsRef::<str>::as_ref(&e.local_name()).to_string(),
                    ..Element::default()
                };
                for a in e.attributes().flatten() {
                    let key = local(AsRef::<str>::as_ref(&a.key));
                    let raw = String::from_utf8_lossy(a.value.as_ref().as_ref()).into_owned();
                    el.attrs.push((key, raw));
                }
                stack.push(el);
            }
            Event::Empty(e) => {
                let el = Element {
                    name: AsRef::<str>::as_ref(&e.local_name()).to_string(),
                    ..Element::default()
                };
                stack.last_mut()?.children.push(el);
            }
            Event::Text(t) => stack
                .last_mut()?
                .text
                .push_str(&t.xml_content(quick_xml::XmlVersion::Implicit1_0)),
            Event::CData(t) => stack
                .last_mut()?
                .text
                .push_str(&t.xml_content(quick_xml::XmlVersion::Implicit1_0)),
            Event::GeneralRef(r) => {
                let c = match r.resolve_char_ref().ok().flatten() {
                    Some(c) => c,
                    None => match AsRef::<str>::as_ref(&*r) {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        "apos" => '\'',
                        _ => return None,
                    },
                };
                stack.last_mut()?.text.push(c);
            }
            Event::End(_) => {
                let el = stack.pop()?;
                stack.last_mut()?.children.push(el);
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if stack.len() != 1 {
        return None;
    }
    stack.pop()?.children.into_iter().next()
}

fn from_xml(model: &Model, shape: &str, el: &Element, depth: u8) -> Option<Value> {
    let s = model.shape(shape);
    if depth > MAX_DEPTH {
        return None;
    }
    match s.kind.as_str() {
        "struct" => {
            let mut out = Map::new();
            for (name, m) in &s.members {
                if m.location.is_some() {
                    continue;
                }
                let wire = m.xml.as_deref().unwrap_or(name);
                let target = model.shape(&m.shape);
                if m.attr {
                    let attr = wire.rsplit(':').next().unwrap_or(wire);
                    if let Some((_, v)) = el.attrs.iter().find(|(k, _)| k == attr) {
                        out.insert(name.clone(), scalar(target, v));
                    }
                    continue;
                }
                let found: Vec<&Element> = el.children.iter().filter(|c| c.name == wire).collect();
                if found.is_empty() {
                    continue;
                }
                let v = match target.kind.as_str() {
                    "list" if m.flat => {
                        let item = target.member.as_deref()?;
                        Some(Value::Array(
                            found
                                .iter()
                                .filter_map(|c| from_xml(model, item, c, depth + 1))
                                .collect(),
                        ))
                    }
                    "map" if m.flat => Some(xml_entries(model, target, &found, depth)),
                    _ => from_xml(model, &m.shape, found[0], depth + 1),
                };
                if let Some(v) = v {
                    out.insert(name.clone(), v);
                }
            }
            Some(out.into())
        }
        "list" => {
            let item = s.member.as_deref()?;
            let tag = s.item.as_deref().unwrap_or("member");
            Some(Value::Array(
                el.children
                    .iter()
                    .filter(|c| c.name == tag)
                    .filter_map(|c| from_xml(model, item, c, depth + 1))
                    .collect(),
            ))
        }
        "map" => {
            let entries: Vec<&Element> = el.children.iter().filter(|c| c.name == "entry").collect();
            Some(xml_entries(model, s, &entries, depth))
        }
        _ if el.children.is_empty() => Some(scalar(s, &el.text)),
        _ => None,
    }
}

fn xml_entries(model: &Model, map: &Shape, entries: &[&Element], depth: u8) -> Value {
    let mut out = Map::new();
    for e in entries {
        let key = e.child(map.key_name.as_deref().unwrap_or("key"));
        let value = e.child(map.value_name.as_deref().unwrap_or("value"));
        if let (Some(k), Some(v), Some(shape)) = (key, value, map.value.as_deref()) {
            if let Some(v) = from_xml(model, shape, v, depth + 1) {
                out.insert(k.text.clone(), v);
            }
        }
    }
    out.into()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn to_xml(model: &Model, shape: &str, v: &Value, tag: &str, out: &mut String) {
    let s = model.shape(shape);
    match (s.kind.as_str(), v) {
        ("struct", Value::Object(o)) => {
            out.push_str(&format!("<{tag}"));
            for (name, m) in s.members.iter().filter(|(_, m)| m.attr) {
                if let Some(x) = o.get(name) {
                    let wire = m.xml.as_deref().unwrap_or(name);
                    if wire.starts_with("xsi:") {
                        out.push_str(" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"");
                    }
                    out.push_str(&format!(" {wire}=\"{}\"", escape(&plain(x))));
                }
            }
            out.push('>');
            for (name, m) in s.members.iter().filter(|(_, m)| !m.attr) {
                let Some(x) = o.get(name) else { continue };
                let wire = m.xml.as_deref().unwrap_or(name);
                match (model.shape(&m.shape), x) {
                    (t, Value::Array(a)) if m.flat => {
                        for x in a {
                            to_xml(model, t.member.as_deref().unwrap_or("string"), x, wire, out);
                        }
                    }
                    _ => to_xml(model, &m.shape, x, wire, out),
                }
            }
            out.push_str(&format!("</{tag}>"));
        }
        ("list", Value::Array(a)) => {
            out.push_str(&format!("<{tag}>"));
            let item = s.item.as_deref().unwrap_or("member");
            for x in a {
                to_xml(model, s.member.as_deref().unwrap_or("string"), x, item, out);
            }
            out.push_str(&format!("</{tag}>"));
        }
        ("map", Value::Object(o)) => {
            out.push_str(&format!("<{tag}>"));
            let key = s.key_name.as_deref().unwrap_or("key");
            let value = s.value_name.as_deref().unwrap_or("value");
            for (k, x) in o {
                out.push_str(&format!("<entry><{key}>{}</{key}>", escape(k)));
                to_xml(model, s.value.as_deref().unwrap_or("string"), x, value, out);
                out.push_str("</entry>");
            }
            out.push_str(&format!("</{tag}>"));
        }
        (_, v) => out.push_str(&format!("<{tag}>{}</{tag}>", escape(&plain(v)))),
    }
}

// ---------- messages ----------

/// Members of an operation's input. `labels` are the path and host parameters.
pub fn decode_request(model: &Model, op: &Op, msg: &Message, labels: &[(String, String)]) -> Value {
    let mut out = Map::new();
    let shape = op.input.as_deref().unwrap_or("unit");
    let s = model.shape(shape);
    match model.protocol.as_str() {
        "awsJson1_0" | "awsJson1_1" => {
            let body = serde_json::from_slice::<Value>(&msg.body).unwrap_or_default();
            return from_json(model, shape, &body, 0).unwrap_or_else(|| Map::new().into());
        }
        "awsQuery" => {
            let mut pairs = form_pairs(&msg.body);
            pairs.extend(msg.query.iter().cloned());
            return from_form(model, shape, None, &pairs, "", 0)
                .unwrap_or_else(|| Map::new().into());
        }
        _ => {}
    }
    // Path parameters the spec does not declare (Discovery) are still members.
    for (k, v) in labels {
        out.insert(k.clone(), v.clone().into());
    }
    let mut body_members = false;
    for (name, m) in &s.members {
        let target = model.shape(&m.shape);
        let wire = m.wire.as_deref().unwrap_or(name);
        let v = match m.location.as_deref() {
            Some("query") => {
                let all: Vec<Value> = msg
                    .query
                    .iter()
                    .filter(|(k, _)| k == wire)
                    .map(|(_, v)| {
                        let t = target.member.as_deref().map_or(target, |m| model.shape(m));
                        scalar(t, v)
                    })
                    .collect();
                match target.kind.as_str() {
                    "list" => (!all.is_empty()).then(|| all.into()),
                    _ => all.into_iter().next(),
                }
            }
            Some("header") => msg.header(wire).map(|v| scalar(target, v)),
            Some("prefix") => {
                let prefix = wire.to_ascii_lowercase();
                let found: Map<String, Value> = msg
                    .headers
                    .iter()
                    .filter_map(|(k, v)| {
                        Some((k.strip_prefix(&prefix)?.to_string(), v.clone().into()))
                    })
                    .collect();
                (!found.is_empty()).then(|| found.into())
            }
            Some("payload") if msg.body.is_empty() => None,
            Some("payload") => payload(model, &m.shape, &msg.body),
            Some(_) => None,
            None => {
                body_members = true;
                None
            }
        };
        if let Some(v) = v {
            out.insert(name.clone(), v);
        }
    }
    if body_members && !msg.body.is_empty() {
        let body = match model.protocol.as_str() {
            "restXml" => parse_xml(&msg.body).and_then(|el| from_xml(model, shape, &el, 0)),
            _ => serde_json::from_slice(&msg.body)
                .ok()
                .and_then(|v| from_json(model, shape, &v, 0)),
        };
        if let Some(Value::Object(body)) = body {
            out.extend(body);
        }
    }
    out.into()
}

/// A member that is the whole body.
fn payload(model: &Model, shape: &str, body: &[u8]) -> Option<Value> {
    let s = model.shape(shape);
    match s.kind.as_str() {
        "blob" | "string" => Some(match std::str::from_utf8(body) {
            Ok(t) => t.into(),
            Err(_) => format!("<bytes:{}>", body.len()).into(),
        }),
        _ if model.protocol == "restXml" => {
            parse_xml(body).and_then(|el| from_xml(model, shape, &el, 0))
        }
        _ => serde_json::from_slice(body)
            .ok()
            .and_then(|v| from_json(model, shape, &v, 0)),
    }
}

/// The only member of an output whose document is that member itself (S3's `LocationConstraint`).
fn unwrapped<'a>(output: &'a Shape, root: &Element) -> Option<(&'a str, &'a str)> {
    let mut members = output.members.iter().filter(|(_, m)| m.location.is_none());
    let (name, m) = members.next()?;
    let only = members.next().is_none() && !m.flat;
    let is_root = root.name == m.xml.as_deref().unwrap_or(name) && root.children.is_empty();
    (only && is_root).then_some((name.as_str(), m.shape.as_str()))
}

/// Members of a successful response.
pub fn decode_response(model: &Model, name: &str, op: &Op, msg: &Message) -> Value {
    let shape = op.output.as_deref().unwrap_or("unit");
    let s = model.shape(shape);
    let empty = || Value::Object(Map::new());
    match model.protocol.as_str() {
        "awsJson1_0" | "awsJson1_1" => {
            let body = serde_json::from_slice::<Value>(&msg.body).unwrap_or_default();
            return from_json(model, shape, &body, 0).unwrap_or_else(empty);
        }
        "awsQuery" => {
            let result = format!("{name}Result");
            return parse_xml(&msg.body)
                .and_then(|root| from_xml(model, shape, root.child(&result)?, 0))
                .unwrap_or_else(empty);
        }
        _ => {}
    }
    if s.kind != "struct" {
        return serde_json::from_slice(&msg.body)
            .ok()
            .and_then(|v| from_json(model, shape, &v, 0))
            .unwrap_or_else(empty);
    }
    let mut out = Map::new();
    let mut body_members = false;
    for (member, m) in &s.members {
        let target = model.shape(&m.shape);
        let wire = m.wire.as_deref().unwrap_or(member);
        let v = match m.location.as_deref() {
            Some("header") => msg.header(wire).map(|v| scalar(target, v)),
            Some("prefix") => {
                let prefix = wire.to_ascii_lowercase();
                let found: Map<String, Value> = msg
                    .headers
                    .iter()
                    .filter_map(|(k, v)| {
                        Some((k.strip_prefix(&prefix)?.to_string(), v.clone().into()))
                    })
                    .collect();
                (!found.is_empty()).then(|| found.into())
            }
            Some("payload") if msg.body.is_empty() => None,
            Some("payload") => payload(model, &m.shape, &msg.body),
            Some(_) => None,
            None => {
                body_members = true;
                None
            }
        };
        if let Some(v) = v {
            out.insert(member.clone(), v);
        }
    }
    if body_members && !msg.body.is_empty() {
        let body = match model.protocol.as_str() {
            "restXml" => parse_xml(&msg.body).and_then(|el| match unwrapped(s, &el) {
                Some((name, target)) => {
                    let v = from_xml(model, target, &el, 0)?;
                    Some(Map::from_iter([(name.to_string(), v)]).into())
                }
                None => from_xml(model, shape, &el, 0),
            }),
            _ => serde_json::from_slice(&msg.body)
                .ok()
                .and_then(|v| from_json(model, shape, &v, 0)),
        };
        if let Some(Value::Object(body)) = body {
            out.extend(body);
        }
    }
    out.into()
}

/// The error code of a failed response, never its message.
pub fn error_code(model: &Model, msg: &Message) -> Option<String> {
    let trim = |s: &str| {
        let s = s.split([':', ';']).next().unwrap_or(s);
        s.rsplit('#').next().unwrap_or(s).to_string()
    };
    if let Some(h) = msg.header("x-amzn-errortype") {
        return Some(trim(h));
    }
    let code = match model.protocol.as_str() {
        "awsQuery" | "restXml" => {
            let root = parse_xml(&msg.body)?;
            let error = root.child("Error").unwrap_or(&root);
            error.child("Code").map(|c| c.text.clone())
        }
        _ => {
            let v: Value = serde_json::from_slice(&msg.body).ok()?;
            let at = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_string);
            // Query-compatible JSON services answer old codes in a header.
            msg.header("x-amzn-query-error")
                .map(str::to_string)
                .or_else(|| at("/__type"))
                .or_else(|| at("/error/code"))
                .or_else(|| at("/error/status"))
                .or_else(|| at("/code"))
                .or_else(|| at("/errorCode"))
                .or_else(|| at("/errors/0/code"))
        }
    };
    code.map(|c| trim(&c))
}

/// The request for a recorded input. `host` still holds its `{label}`s filled by the caller.
pub fn encode_request(model: &Model, name: &str, op: &Op, input: &Value) -> Message {
    let mut msg = Message {
        method: "POST".into(),
        path: "/".into(),
        ..Message::default()
    };
    let shape = op.input.as_deref().unwrap_or("unit");
    let s = model.shape(shape);
    let header = |msg: &mut Message, k: &str, v: &str| {
        msg.headers.push((k.to_ascii_lowercase(), v.to_string()));
    };
    match model.protocol.as_str() {
        p @ ("awsJson1_0" | "awsJson1_1") => {
            let version = p.trim_start_matches("awsJson").replace('_', ".");
            let target = format!(
                "{}.{name}",
                model.target_prefix.as_deref().unwrap_or_default()
            );
            header(&mut msg, "x-amz-target", &target);
            header(
                &mut msg,
                "content-type",
                &format!("application/x-amz-json-{version}"),
            );
            msg.body = to_json(model, shape, input).to_string().into_bytes();
            return msg;
        }
        "awsQuery" => {
            let mut pairs = vec![
                ("Action".to_string(), name.to_string()),
                ("Version".to_string(), model.version.clone()),
            ];
            to_form(model, shape, None, input, "", &mut pairs);
            header(
                &mut msg,
                "content-type",
                "application/x-www-form-urlencoded",
            );
            msg.body = pairs
                .iter()
                .map(|(k, v)| format!("{}={}", encode_segment(k, false), encode_segment(v, false)))
                .collect::<Vec<_>>()
                .join("&")
                .into_bytes();
            return msg;
        }
        _ => {}
    }
    let route = op.routes.iter().find(|r| r.path.is_some());
    let mut path = route
        .and_then(|r| r.path.clone())
        .unwrap_or_else(|| "/".into());
    msg.method = route
        .and_then(|r| r.method.clone())
        .unwrap_or_else(|| "GET".into());
    msg.query = op.literal.clone();
    for k in route.map(|r| r.query.as_slice()).unwrap_or_default() {
        if !msg.query.iter().any(|(q, _)| q == k)
            && !s
                .members
                .iter()
                .any(|(n, m)| m.wire.as_deref().unwrap_or(n) == k && input.get(n).is_some())
            && !k.starts_with("x-amz-")
        {
            msg.query.push((k.clone(), String::new()));
        }
    }
    let Some(input_map) = input.as_object() else {
        msg.path = path;
        return msg;
    };
    let mut body = Map::new();
    for (key, v) in input_map {
        let member = s.members.get(key);
        let location = member.and_then(|m| m.location.as_deref());
        let wire = member.and_then(|m| m.wire.as_deref()).unwrap_or(key);
        for greedy in [false, true] {
            let slot = if greedy {
                format!("{{{key}+}}")
            } else {
                format!("{{{key}}}")
            };
            if path.contains(&slot) {
                path = path.replace(&slot, &encode_segment(&plain(v), greedy));
            }
        }
        match location {
            Some("query") => match v {
                Value::Array(a) => msg
                    .query
                    .extend(a.iter().map(|x| (wire.to_string(), plain(x)))),
                v => msg.query.push((wire.to_string(), plain(v))),
            },
            Some("header") => header(&mut msg, wire, &plain(v)),
            Some("prefix") => {
                for (k, x) in v.as_object().into_iter().flatten() {
                    header(&mut msg, &format!("{wire}{k}"), &plain(x));
                }
            }
            Some("payload") => {
                let target = member.map(|m| m.shape.as_str()).unwrap_or("document");
                let t = model.shape(target);
                msg.body = match t.kind.as_str() {
                    "blob" | "string" => plain(v).into_bytes(),
                    _ if model.protocol == "restXml" => {
                        let tag = member
                            .and_then(|m| m.xml.as_deref())
                            .or(t.xml.as_deref())
                            .unwrap_or(target);
                        let mut out = String::new();
                        to_xml(model, target, v, tag, &mut out);
                        out.into_bytes()
                    }
                    _ => {
                        header(&mut msg, "content-type", "application/json");
                        to_json(model, target, v).to_string().into_bytes()
                    }
                };
            }
            Some(_) => {}
            None if member.is_some() => {
                body.insert(key.clone(), v.clone());
            }
            None => {}
        }
    }
    if !body.is_empty() {
        msg.body = match model.protocol.as_str() {
            "restXml" => {
                let mut out = String::new();
                let tag = s.xml.as_deref().unwrap_or(shape);
                to_xml(model, shape, &body.into(), tag, &mut out);
                out.into_bytes()
            }
            _ => {
                header(&mut msg, "content-type", "application/json");
                to_json(model, shape, &body.into()).to_string().into_bytes()
            }
        };
    }
    msg.path = path;
    msg
}

/// Splits a request target into its decoded path and query.
pub fn split_target(target: &str) -> (String, Vec<(String, String)>) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    (path.to_string(), parse_query(query))
}
