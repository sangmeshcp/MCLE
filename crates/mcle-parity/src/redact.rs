//! Turns exchanges into recording entries. Allow-list: a value is written only if something
//! says that it is safe; everything else is dropped, replaced by a placeholder or `<secret>`.

use crate::codec;
use crate::fixture::{Entry, Fixture, Header, VERSION};
use crate::message::Exchange;
use crate::model::{self, is_region, Model, Shape};
use crate::scan::Taint;
use mcle_sdk::route::RouteRequest;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};

const SECRET: &str = "<secret>";
/// Larger request payloads are not kept.
const MAX_PAYLOAD: usize = 4096;

pub const KINDS: &[&str] = &[
    "account",
    "project",
    "subscription",
    "id",
    "ocid",
    "ip",
    "email",
    "value",
    "name",
];

/// The length in `bytes:<n>`, which stands for a body that is not text.
pub fn byte_count(inner: &str) -> Option<usize> {
    let n = inner.strip_prefix("bytes:")?.parse().ok()?;
    (n <= crate::message::MAX_BODY).then_some(n)
}

/// The text before the first placeholder in `s`, the placeholder, and the rest.
pub fn next_placeholder(s: &str) -> Option<(&str, &str, &str)> {
    let mut from = 0;
    while let Some(open) = s[from..].find('<').map(|i| i + from) {
        if let Some(close) = s[open..].find('>').map(|i| i + open) {
            let inner = &s[open + 1..close];
            let numbered = inner.split_once(':').is_some_and(|(kind, n)| {
                KINDS.contains(&kind) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
            });
            if numbered
                || byte_count(inner).is_some()
                || matches!(inner, "endpoint" | "secret" | "time" | "epoch" | "epoch-ms")
            {
                return Some((&s[..open], &s[open..=close], &s[close + 1..]));
            }
        }
        from = open + 1;
    }
    None
}

/// What a recording of `cloud` became.
#[derive(Debug)]
pub struct Recording {
    pub fixture: Fixture,
    pub taint: Taint,
    /// Calls that no model describes; nothing of them is kept.
    pub skipped: u32,
}

struct Call<'a> {
    model: &'static Model,
    op: &'static str,
    exchange: &'a Exchange,
    request: Value,
    response: Value,
    host: BTreeMap<String, String>,
}

/// Which operation an exchange is, and its members, still unredacted.
fn understand<'a>(cloud: &str, exchange: &'a Exchange) -> Option<Call<'a>> {
    let model = model::for_host(cloud, &exchange.host)?;
    let labels = model.match_host(&exchange.host)?;
    let request = &exchange.request;
    let mut path = request.path.clone();
    if let Some(bucket) = labels.get("Bucket") {
        path = format!("/{bucket}{path}");
    }
    let form = match model.protocol.as_str() {
        "awsQuery" => codec::form_pairs(&request.body),
        _ => Vec::new(),
    };
    let mut query_keys: Vec<&str> = request.query.iter().map(|(k, _)| k.as_str()).collect();
    query_keys.extend(
        request
            .headers
            .iter()
            .filter(|(k, _)| k.starts_with("x-amz-copy-source"))
            .map(|(k, _)| k.as_str()),
    );
    let route = RouteRequest {
        method: &request.method,
        path: &path,
        query_keys,
        target: request.header("x-amz-target"),
        action: form
            .iter()
            .chain(&request.query)
            .find(|(k, _)| k == "Action")
            .map(|(_, v)| v.as_str()),
        service_hint: None,
    };
    let (name, params) = model.route(&route)?;
    let (name, op) = model.ops.get_key_value(name)?;
    let shape = model.shape(op.input.as_deref().unwrap_or("unit"));
    let mut all: Vec<(String, String)> = params;
    let mut host = BTreeMap::new();
    for (k, v) in &labels {
        if shape.members.contains_key(k) {
            all.push((k.clone(), v.clone()));
        } else if k != "region" {
            host.insert(k.clone(), v.clone());
        }
    }
    let decoded = codec::decode_request(model, op, request, &all);
    let response = match exchange.response.status {
        200..=299 => codec::decode_response(model, name, op, &exchange.response),
        _ => Fixture::empty_object(),
    };
    Some(Call {
        model,
        op: name,
        exchange,
        request: decoded,
        response,
        host,
    })
}

fn flat(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Names that hold secrets whether or not the spec says so.
fn secret_name(name: &str) -> bool {
    let n = flat(name);
    const PARTS: &[&str] = &[
        "pwd",
        "password",
        "passwd",
        "passphrase",
        "secretstring",
        "secretbinary",
        "secretvalue",
        "secretaccesskey",
        "secretkey",
        "accesskey",
        "accountkey",
        "primarykey",
        "secondarykey",
        "apikey",
        "privatekey",
        "clientsecret",
        "credential",
        "authorization",
        "cookie",
        "signature",
        "connectionstring",
        "customerkey",
        "sastoken",
        "stringseed",
        "tokencode",
        "authenticationcode",
    ];
    const HARMLESS: &[&str] = &[
        "nexttoken",
        "continuationtoken",
        "nextcontinuationtoken",
        "paginationtoken",
        "pagetoken",
        "nextpagetoken",
        "skiptoken",
        "clientrequesttoken",
        "clienttoken",
        "idempotencytoken",
    ];
    PARTS.iter().any(|p| n.contains(p)) || n.ends_with("token") && !HARMLESS.contains(&n.as_str())
}

fn time_name(name: &str) -> bool {
    let n = flat(name);
    ["time", "date", "created", "modified", "expires", "updated"]
        .iter()
        .any(|p| n.contains(p))
}

fn checksum_name(name: &str) -> bool {
    let n = flat(name);
    ["md5", "checksum", "digest", "sha1", "sha256", "crc"]
        .iter()
        .any(|p| n.contains(p))
}

fn epoch(s: &str) -> bool {
    let whole = s.split('.').next().unwrap_or(s);
    s.parse::<f64>().is_ok()
        && whole.parse::<u64>().is_ok_and(|n| match whole.len() {
            10 => (1_400_000_000..4_200_000_000).contains(&n),
            13 => (1_400_000_000_000..4_200_000_000_000).contains(&n),
            _ => false,
        })
}

pub fn time_like(s: &str) -> bool {
    use time::format_description::well_known::{Rfc2822, Rfc3339};
    epoch(s)
        || time::OffsetDateTime::parse(s, &Rfc3339).is_ok()
        || s.ends_with(" GMT")
            && time::OffsetDateTime::parse(&s.replace(" GMT", " +0000"), &Rfc2822).is_ok()
}

/// A word such as `Enabled` or `ACTIVE`, in a member that names a state or a kind.
fn constant(name: &str, s: &str) -> bool {
    let n = flat(name);
    let kind = [
        "status",
        "state",
        "type",
        "class",
        "mode",
        "tier",
        "code",
        "action",
        "effect",
        "kind",
        "algorithm",
        "engine",
        "level",
    ]
    .iter()
    .any(|p| n.ends_with(p));
    kind && s.len() <= 40
        && s.split(['_', '.', '-'])
            .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphabetic()))
}

fn mime(s: &str) -> bool {
    let token = |t: &str| {
        !t.is_empty()
            && t.len() <= 40
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-.+".contains(c))
    };
    let (kind, rest) = s.split_once(';').unwrap_or((s, ""));
    kind.split_once('/')
        .is_some_and(|(a, b)| token(a) && token(b))
        && (rest.is_empty() || rest.trim().strip_prefix("charset=").is_some_and(token))
}

fn uuid_at(s: &str) -> bool {
    s.len() >= 36
        && s.bytes().take(36).enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Request,
    Response,
}

#[derive(Clone, Copy)]
struct Cx<'a> {
    direction: Direction,
    name: &'a str,
    payload: bool,
}

#[derive(Default)]
struct Redactor {
    /// Values the scenario sent, whole and by path segment.
    sent: BTreeSet<String>,
    parts: BTreeSet<String>,
    payloads: BTreeSet<String>,
    /// Real value to placeholder, the same one each time.
    known: BTreeMap<String, String>,
    counters: BTreeMap<&'static str, u32>,
    vocabulary: BTreeSet<String>,
    taint: Taint,
}

impl Redactor {
    fn new(taint: Taint) -> Self {
        let mut vocabulary: BTreeSet<String> = [
            "",
            "arn",
            "aws",
            "aws-cn",
            "aws-us-gov",
            "crn",
            "v1",
            "v1beta1",
            "v2",
            "bluemix",
            "public",
            "projects",
            "locations",
            "global",
            "subscriptions",
            "resourceGroups",
            "providers",
            "secrets",
            "versions",
            "keys",
            "certificates",
            "deletedsecrets",
            "latest",
            "queue",
            "topic",
            "topics",
            "user",
            "users",
            "role",
            "roles",
            "policy",
            "group",
            "groups",
            "instance-profile",
            "root",
            "https",
            "http",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        for m in model::all().unwrap_or_default() {
            vocabulary.insert(m.service.clone());
            vocabulary.insert(m.signing.clone());
        }
        Self {
            vocabulary,
            taint,
            ..Self::default()
        }
    }

    fn placeholder(&mut self, kind: &'static str, real: &str) -> String {
        if let Some(p) = self.known.get(real) {
            return p.clone();
        }
        let n = self.counters.entry(kind).or_default();
        *n += 1;
        let p = format!("<{kind}:{n}>");
        self.known.insert(real.to_string(), p.clone());
        p
    }

    /// `s` with account, project and principal identifiers, addresses and generated names
    /// replaced.
    fn identify(&mut self, s: &str) -> String {
        if let Some(rest) = s.strip_prefix("https://") {
            let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
            let host = authority.split(':').next().unwrap_or(authority);
            if model::all()
                .unwrap_or_default()
                .iter()
                .any(|m| m.match_host(host).is_some())
            {
                let path = path.split('?').next().unwrap_or(path);
                return format!("<endpoint>{}", self.identify(path));
            }
        }
        if s.contains(':') && s.parse::<Ipv6Addr>().is_ok() {
            return self.placeholder("ip", s);
        }
        let mut out = String::new();
        let mut i = 0;
        let mut previous = None::<char>;
        while i < s.len() {
            let rest = &s[i..];
            let Some(c) = rest.chars().next() else { break };
            let boundary = previous.is_none_or(|p| !p.is_ascii_alphanumeric());
            if boundary && c.is_ascii_alphanumeric() {
                if uuid_at(rest) {
                    out.push_str(&self.placeholder("id", &rest[..36]));
                    i += 36;
                    previous = Some('-');
                    continue;
                }
                if rest.starts_with("ocid1.") {
                    let end = rest
                        .find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c)))
                        .unwrap_or(rest.len());
                    out.push_str(&self.placeholder("ocid", &rest[..end]));
                    i += end;
                    previous = Some('>');
                    continue;
                }
                let dotted = rest
                    .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                    .unwrap_or(rest.len());
                let address = rest[..dotted].trim_end_matches('.');
                if address.parse::<Ipv4Addr>().is_ok() {
                    out.push_str(&self.placeholder("ip", address));
                    i += address.len();
                    previous = Some('>');
                    continue;
                }
                let end = rest
                    .find(|c: char| !c.is_ascii_alphanumeric())
                    .unwrap_or(rest.len());
                let run = &rest[..end];
                out.push_str(&self.run(run));
                i += end;
                previous = run.chars().last();
                continue;
            }
            out.push(c);
            previous = Some(c);
            i += c.len_utf8();
        }
        let out = self.email(&out);
        let out = self.after(&out, "projects/", "project");
        self.after(&out, "subscriptions/", "subscription")
    }

    /// One unbroken run of letters and digits.
    fn run(&mut self, run: &str) -> String {
        let upper = run
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        let digits = run.bytes().all(|b| b.is_ascii_digit());
        if upper && run.len() >= 20 && (run.starts_with("AKIA") || run.starts_with("ASIA")) {
            self.taint.add(run);
            return SECRET.into();
        }
        if digits && run.len() == 12 {
            return self.placeholder("account", run);
        }
        let principal = [
            "AIDA", "AROA", "AGPA", "ANPA", "AIPA", "ANVA", "ASCA", "APKA",
        ];
        if upper && run.len() >= 16 && principal.iter().any(|p| run.starts_with(p)) {
            return self.placeholder("id", run);
        }
        let hex = run.bytes().all(|b| b.is_ascii_hexdigit());
        if hex && run.len() >= 24 && run.bytes().any(|b| b.is_ascii_digit()) {
            return self.placeholder("id", run);
        }
        run.to_string()
    }

    fn email(&mut self, s: &str) -> String {
        let part = |c: char| c.is_ascii_alphanumeric() || "._+-".contains(c);
        let mut out = s.to_string();
        let mut from = 0;
        while let Some(at) = out[from..].find('@').map(|i| i + from) {
            let start = out[..at]
                .char_indices()
                .rfind(|(_, c)| !part(*c))
                .map_or(0, |(i, c)| i + c.len_utf8());
            let end = out[at + 1..]
                .find(|c| !part(c))
                .map_or(out.len(), |i| at + 1 + i);
            if start < at && out[at + 1..end].contains('.') {
                let p = self.placeholder("email", &out[start..end]);
                out.replace_range(start..end, &p);
                from = start + p.len();
            } else {
                from = at + 1;
            }
        }
        out
    }

    /// Replaces the path segment after each `prefix`.
    fn after(&mut self, s: &str, prefix: &str, kind: &'static str) -> String {
        let mut out = s.to_string();
        let mut from = 0;
        while let Some(at) = out[from..].find(prefix).map(|i| i + from) {
            let start = at + prefix.len();
            let end = out[start..]
                .find(['/', ':', '?', '"'])
                .map_or(out.len(), |i| start + i);
            let segment = &out[start..end];
            if !segment.is_empty() && !segment.starts_with('<') && segment != "_" {
                let p = self.placeholder(kind, segment);
                out.replace_range(start..end, &p);
            }
            from = start;
        }
        out
    }

    fn sent_value(&mut self, s: &str) {
        self.sent.insert(s.to_string());
        self.parts.extend(s.split(['/', ':']).map(str::to_string));
    }

    fn request_string(&mut self, name: &str, s: &str) -> String {
        if self.taint.contains(s) {
            return SECRET.into();
        }
        if let Some(p) = self.known.get(s) {
            return p.clone();
        }
        self.sent_value(s);
        let n = flat(name);
        let kind = match n.as_str() {
            "projectsid" | "project" | "projectid" => Some("project"),
            "subscriptionid" => Some("subscription"),
            "accountid" => Some("account"),
            _ => None,
        };
        match kind {
            Some(kind) if !s.is_empty() && !s.contains('/') => self.placeholder(kind, s),
            _ => self.identify(s),
        }
    }

    fn response_string(&mut self, name: &str, shape: Option<&Shape>, s: &str) -> String {
        if s.is_empty() {
            return String::new();
        }
        if self.taint.contains(s) {
            return SECRET.into();
        }
        if let Some(p) = self.known.get(s) {
            return p.clone();
        }
        if self.sent.contains(s) {
            return self.identify(s);
        }
        if shape.is_some_and(|sh| sh.values.iter().any(|v| v.as_str() == Some(s))) {
            return s.to_string();
        }
        // A checksum of a secret lets anyone test guesses at it.
        if checksum_name(name) {
            return self.placeholder("value", s);
        }
        if time_like(s) {
            return "<time>".into();
        }
        let short_number = s.len() <= 11 && s.bytes().all(|b| b.is_ascii_digit());
        if short_number
            || matches!(s, "true" | "false")
            || is_region(s)
            || constant(name, s)
            || flat(name).ends_with("contenttype") && mime(s)
        {
            return s.to_string();
        }
        let identified = self.identify(s);
        let mut rest = identified.as_str();
        let mut literal = String::new();
        let mut replaced = false;
        while let Some((before, _, after)) = next_placeholder(rest) {
            literal.push_str(before);
            replaced = true;
            rest = after;
        }
        literal.push_str(rest);
        if replaced && literal.bytes().all(|b| !b.is_ascii_alphanumeric()) {
            return identified;
        }
        let composite = ["arn:", "crn:", "<endpoint>", "projects/", "/", "https://"]
            .iter()
            .any(|p| identified.starts_with(p));
        if composite && !identified.contains(char::is_whitespace) {
            return self.composite(&identified);
        }
        let kind = match flat(name).contains("name") {
            true => "name",
            false => "value",
        };
        self.placeholder(kind, s)
    }

    /// An ARN, resource name or URL: each segment has to be safe on its own.
    fn composite(&mut self, s: &str) -> String {
        let s = s.split('?').next().unwrap_or(s);
        let mut out = String::new();
        let mut rest = s;
        loop {
            // Separators inside a placeholder are part of it.
            let mut end = rest.len();
            let mut at = 0;
            while at < rest.len() {
                if let Some(("", p, _)) = next_placeholder(&rest[at..]) {
                    at += p.len();
                    continue;
                }
                let Some(c) = rest[at..].chars().next() else {
                    break;
                };
                if c == ':' || c == '/' {
                    end = at;
                    break;
                }
                at += c.len_utf8();
            }
            let segment = &rest[..end];
            let safe = segment.contains('<')
                && next_placeholder(segment).is_some_and(|p| p.0.is_empty() && p.2.is_empty())
                || self.vocabulary.contains(segment)
                || self.parts.contains(segment)
                || is_region(segment)
                || segment.len() <= 11 && segment.bytes().all(|b| b.is_ascii_digit());
            match safe {
                true => out.push_str(segment),
                false => {
                    let p = self.placeholder("value", segment);
                    out.push_str(&p);
                }
            }
            if end == rest.len() {
                return out;
            }
            out.push_str(&rest[end..end + 1]);
            rest = &rest[end + 1..];
        }
    }

    /// A free-form value: kept when the scenario sent it, and small enough to read.
    fn payload(&mut self, direction: Direction, s: &str) -> String {
        if self.taint.contains(s) {
            return SECRET.into();
        }
        match direction {
            Direction::Request if s.len() <= MAX_PAYLOAD => {
                self.payloads.insert(s.to_string());
                self.sent_value(s);
                self.identify(s)
            }
            Direction::Response if self.payloads.contains(s) => self.identify(s),
            _ => SECRET.into(),
        }
    }

    fn scalar(&mut self, shape: &Shape, v: &Value, cx: Cx<'_>) -> Value {
        match v {
            Value::Bool(_) => return v.clone(),
            Value::Null => return Value::Null,
            _ => {}
        }
        let ms = |n: &serde_json::Number| n.as_f64().is_some_and(|n| n.abs() >= 1e11);
        let time = |n| if ms(n) { "<epoch-ms>" } else { "<epoch>" };
        if shape.kind == "timestamp" {
            return match v {
                Value::Number(n) => time(n).into(),
                _ => "<time>".into(),
            };
        }
        if let Value::Number(n) = v {
            let text = n.to_string();
            return if self.taint.contains(&text) {
                SECRET.into()
            } else if checksum_name(cx.name) {
                self.placeholder("value", &text).into()
            } else if time_name(cx.name) && epoch(&text) {
                time(n).into()
            } else if n.as_u64().is_some() && text.len() >= 12 {
                self.placeholder("account", &text).into()
            } else {
                v.clone()
            };
        }
        let Value::String(s) = v else {
            return Value::Null;
        };
        let enumerated = shape.values.iter().any(|x| x.as_str() == Some(s));
        if enumerated && !self.taint.contains(s) {
            return v.clone();
        }
        if secret_name(cx.name) {
            return SECRET.into();
        }
        if cx.payload {
            return self.payload(cx.direction, s).into();
        }
        match cx.direction {
            Direction::Request => self.request_string(cx.name, s).into(),
            Direction::Response => self.response_string(cx.name, Some(shape), s).into(),
        }
    }

    /// A document of no declared shape is free-form as a whole.
    fn document(&mut self, v: &Value, cx: Cx<'_>) -> Value {
        match v {
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| {
                        let key = self.key(cx.direction, None, k);
                        let cx = Cx { name: k, ..cx };
                        let value = match secret_name(k) && !x.is_boolean() {
                            true => SECRET.into(),
                            false => self.document(x, cx),
                        };
                        (key, value)
                    })
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.document(x, cx)).collect()),
            v => {
                let shape = Shape::default();
                let cx = Cx {
                    payload: true,
                    ..cx
                };
                self.scalar(&shape, v, cx)
            }
        }
    }

    fn key(&mut self, direction: Direction, shape: Option<&Shape>, k: &str) -> String {
        if self.taint.contains(k) {
            return SECRET.into();
        }
        match direction {
            Direction::Request => {
                self.sent_value(k);
                self.identify(k)
            }
            Direction::Response => {
                if shape.is_some_and(|s| s.values.iter().any(|v| v.as_str() == Some(k))) {
                    k.to_string()
                } else if self.sent.contains(k) {
                    self.identify(k)
                } else {
                    match self.known.get(k) {
                        Some(p) => p.clone(),
                        None => self.placeholder("value", k),
                    }
                }
            }
        }
    }

    fn value(&mut self, model: &Model, shape: &str, v: &Value, cx: Cx<'_>) -> Value {
        let s = model.shape(shape);
        if s.secret {
            return SECRET.into();
        }
        match (s.kind.as_str(), v) {
            ("struct", Value::Object(o)) => {
                // Values the scenario sent are learnt before those that may hold them.
                let mut names: Vec<&String> = o.keys().collect();
                names.sort_by_key(|k| s.members.get(*k).is_some_and(|m| m.payload));
                let mut out = Map::new();
                for name in names {
                    let member = s.members.get(name);
                    let target = member.map_or("string", |m| m.shape.as_str());
                    // A checksum and the name of its algorithm describe the bytes sent,
                    // which a replay makes anew.
                    if cx.direction == Direction::Request
                        && (name.ends_with("ChecksumAlgorithm")
                            || checksum_name(name)
                                && model.shape(target).values.is_empty()
                                && (o[name].is_string() || o[name].is_number()))
                    {
                        continue;
                    }
                    let value = if member.is_some_and(|m| m.secret) {
                        SECRET.into()
                    } else {
                        let cx = Cx {
                            name,
                            payload: member.is_some_and(|m| m.payload),
                            ..cx
                        };
                        self.value(model, target, &o[name], cx)
                    };
                    out.insert(name.clone(), value);
                }
                out.into()
            }
            ("list", Value::Array(a)) => {
                let item = s.member.as_deref().unwrap_or("document");
                Value::Array(a.iter().map(|x| self.value(model, item, x, cx)).collect())
            }
            ("map", Value::Object(o)) => {
                let keys = s.key.as_deref().map(|k| model.shape(k));
                let item = s.value.as_deref().unwrap_or("document");
                let mut out = Map::new();
                for (k, x) in o {
                    let key = self.key(cx.direction, keys, k);
                    let value = if secret_name(k) && !x.is_boolean() {
                        SECRET.into()
                    } else {
                        self.value(model, item, x, Cx { name: k, ..cx })
                    };
                    out.insert(key, value);
                }
                out.into()
            }
            ("document", v) => self.document(v, cx),
            (_, v) => self.scalar(s, v, cx),
        }
    }

    fn entry(&mut self, call: &Call<'_>) -> Entry {
        let model = call.model;
        let Some(op) = model.ops.get(call.op) else {
            return Entry::default();
        };
        let exchange = call.exchange;
        let cx = |direction| Cx {
            direction,
            name: "",
            payload: false,
        };
        let host = call
            .host
            .iter()
            .map(|(k, v)| {
                // An id in a host is replayed as one.
                let kind = match v.len() == 36 && uuid_at(v) {
                    true => "id",
                    false => "name",
                };
                (k.clone(), self.placeholder(kind, v))
            })
            .collect();
        let input = op.input.as_deref().unwrap_or("unit");
        let request = self.value(model, input, &call.request, cx(Direction::Request));
        let output = op.output.as_deref().unwrap_or("unit");
        let response = self.value(model, output, &call.response, cx(Direction::Response));
        let message = &exchange.request;
        let api_version = message
            .query
            .iter()
            .find(|(k, _)| k == "api-version")
            .map(|(_, v)| v.clone())
            .filter(|v| {
                v.len() <= 20
                    && v.starts_with(|c: char| c.is_ascii_digit())
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))
            });
        let mut headers = BTreeMap::new();
        for name in ["content-type", "if-match", "if-none-match"] {
            let member = model.shape(input).members.values().any(|m| {
                m.wire
                    .as_deref()
                    .is_some_and(|w| w.eq_ignore_ascii_case(name))
            });
            let Some(value) = message.header(name).filter(|_| !member) else {
                continue;
            };
            if name != "content-type" {
                headers.insert(name.to_string(), self.request_string(name, value));
            } else if mime(value) {
                headers.insert(name.to_string(), value.to_string());
            }
        }
        let status = exchange.response.status;
        let error = (status >= 300)
            .then(|| codec::error_code(model, &exchange.response))
            .flatten()
            .filter(|c| {
                c.len() <= 80
                    && c.starts_with(|c: char| c.is_ascii_alphabetic())
                    && c.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._".contains(c))
            });
        let region = model
            .match_host(&exchange.host)
            .and_then(|mut l| l.remove("region"))
            .or_else(|| {
                let auth = message.header("authorization")?;
                let scope = auth.split("Credential=").nth(1)?.split(',').next()?;
                scope.split('/').nth(2).map(str::to_string)
            })
            .filter(|r| is_region(r));
        Entry {
            service: model.service.clone(),
            op: call.op.to_string(),
            at: exchange.at_ms,
            region,
            host,
            api_version,
            headers,
            request,
            status,
            error,
            response,
            allow: Vec::new(),
        }
    }
}

/// The secrets among an operation's members.
fn taint_members(model: &Model, shape: &str, v: &Value, secret: bool, taint: &mut Taint) {
    let s = model.shape(shape);
    let secret = secret || s.secret;
    match (s.kind.as_str(), v) {
        ("struct", Value::Object(o)) => {
            for (name, x) in o {
                let member = s.members.get(name);
                let target = member.map_or("string", |m| m.shape.as_str());
                let secret = secret || member.is_some_and(|m| m.secret);
                let named = x.is_string() && secret_name(name);
                let plain = model.shape(target).values.is_empty();
                taint_members(model, target, x, secret || named && plain, taint);
            }
        }
        ("list", Value::Array(a)) => {
            let item = s.member.as_deref().unwrap_or("document");
            for x in a {
                taint_members(model, item, x, secret, taint);
            }
        }
        ("map", Value::Object(o)) => {
            let item = s.value.as_deref().unwrap_or("document");
            for (k, x) in o {
                let named = x.is_string() && secret_name(k);
                taint_members(model, item, x, secret || named, taint);
            }
        }
        (_, Value::Object(o)) => {
            for (k, x) in o {
                let named = x.is_string() && secret_name(k);
                taint_members(model, "document", x, secret || named, taint);
            }
        }
        (_, Value::Array(a)) => {
            for x in a {
                taint_members(model, "document", x, secret, taint);
            }
        }
        (_, Value::String(x)) if secret => taint.add(x),
        (_, Value::Number(x)) if secret => taint.add(&x.to_string()),
        _ => {}
    }
}

/// Asks the client to sign in; it is not the call's outcome.
fn challenge(e: &Exchange) -> bool {
    e.response.status == 401 && e.response.header("www-authenticate").is_some()
}

/// Redacts the calls of one run, in the order they were made.
pub fn record(cloud: &str, recorded: &str, exchanges: &[Exchange]) -> Recording {
    // Calls that are not kept still say what is secret.
    let calls: Vec<Option<Call<'_>>> = exchanges.iter().map(|e| understand(cloud, e)).collect();
    // Every secret is known before anything is written, so that an earlier call cannot
    // carry what a later one shows to be secret.
    let mut taint = Taint::default();
    for e in exchanges {
        taint.add_credentials(e);
    }
    for call in calls.iter().flatten() {
        let Some(op) = call.model.ops.get(call.op) else {
            continue;
        };
        for (shape, value) in [(&op.input, &call.request), (&op.output, &call.response)] {
            let shape = shape.as_deref().unwrap_or("unit");
            taint_members(call.model, shape, value, false, &mut taint);
        }
    }
    let mut redactor = Redactor::new(taint);
    let mut entries = Vec::new();
    let mut skipped = 0;
    for (exchange, call) in exchanges.iter().zip(&calls) {
        match call {
            _ if challenge(exchange) => {}
            Some(c) if !exchange.request.unreadable && !exchange.response.unreadable => {
                entries.push(redactor.entry(c));
            }
            _ => skipped += 1,
        }
    }
    Recording {
        fixture: Fixture {
            header: Header {
                mcle_parity: VERSION,
                cloud: cloud.to_string(),
                recorded: recorded.to_string(),
            },
            entries,
        },
        taint: redactor.taint,
        skipped,
    }
}
