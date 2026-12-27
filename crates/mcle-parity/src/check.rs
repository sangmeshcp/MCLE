//! Sending a recording to an emulator and listing where the answers differ.

use crate::codec::{self, Message};
use crate::fixture::{Entry, Fixture};
use crate::model::{self, Model};
use crate::redact::{byte_count, next_placeholder, time_like};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The identifiers of the emulator being checked, used where a request names one before any
/// response has.
#[derive(Clone, Debug, Default)]
pub struct Seeds {
    pub account: String,
    pub project: String,
    pub subscription: String,
    pub tenancy: String,
    /// The emulator's public base URL.
    pub base_url: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    /// Counted from 1.
    pub entry: usize,
    pub op: String,
    pub path: String,
    pub detail: String,
}

impl std::fmt::Display for Difference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "entry {} {} {}: {}",
            self.entry, self.op, self.path, self.detail
        )
    }
}

pub struct Replay {
    seeds: Seeds,
    bindings: BTreeMap<String, String>,
    cloud: String,
    recorded: time::OffsetDateTime,
    pub differences: Vec<Difference>,
}

/// A request ready to send: the host it was recorded for and the message.
pub struct Send {
    pub host: String,
    pub message: Message,
}

impl Replay {
    pub fn new(fixture: &Fixture, seeds: Seeds) -> Result<Self, String> {
        let recorded = time::OffsetDateTime::parse(
            &fixture.header.recorded,
            &time::format_description::well_known::Rfc3339,
        )
        .map_err(|e| format!("bad `recorded` time: {e}"))?;
        Ok(Self {
            seeds,
            bindings: BTreeMap::new(),
            cloud: fixture.header.cloud.clone(),
            recorded,
            differences: Vec::new(),
        })
    }

    fn default_for(&self, placeholder: &str) -> String {
        let inner = placeholder.trim_start_matches('<').trim_end_matches('>');
        let (kind, n) = inner.split_once(':').unwrap_or((inner, "0"));
        let number: u32 = n.parse().unwrap_or(0);
        if let Some(n) = byte_count(inner) {
            return "x".repeat(n);
        }
        match kind {
            "endpoint" => self.seeds.base_url.clone(),
            "account" => self.seeds.account.clone(),
            "project" => self.seeds.project.clone(),
            "subscription" => self.seeds.subscription.clone(),
            "ocid" if number == 1 => self.seeds.tenancy.clone(),
            "ocid" => format!("ocid1.resource.oc1..parity{number}"),
            "id" => format!("00000000-0000-4000-8000-{number:012}"),
            "ip" => format!("192.0.2.{}", number % 256),
            "email" => format!("user{number}@example.invalid"),
            // Valid as base64 too.
            "secret" => "UGFyaXR5cw==".into(),
            "time" => self
                .recorded
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default(),
            _ => format!("parity{number}"),
        }
    }

    /// Holds the numbered placeholders of a request to the values that are sent for them.
    fn bind(&mut self, v: &Value) {
        match v {
            Value::String(s) => {
                let mut rest = s.as_str();
                while let Some((_, placeholder, after)) = next_placeholder(rest) {
                    let numbered = placeholder.contains(':') && !placeholder.starts_with("<bytes:");
                    if numbered && !self.bindings.contains_key(placeholder) {
                        let value = self.default_for(placeholder);
                        self.bindings.insert(placeholder.to_string(), value);
                    }
                    rest = after;
                }
            }
            Value::Array(a) => a.iter().for_each(|x| self.bind(x)),
            Value::Object(o) => {
                for (k, x) in o {
                    self.bind(&Value::String(k.clone()));
                    self.bind(x);
                }
            }
            _ => {}
        }
    }

    fn text(&self, s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some((before, placeholder, after)) = next_placeholder(rest) {
            out.push_str(before);
            match self.bindings.get(placeholder) {
                Some(v) => out.push_str(v),
                None => out.push_str(&self.default_for(placeholder)),
            }
            rest = after;
        }
        out.push_str(rest);
        out
    }

    fn fill(&self, v: &Value) -> Value {
        match v {
            Value::String(s) if s == "<epoch>" => self.recorded.unix_timestamp().into(),
            Value::String(s) if s == "<epoch-ms>" => (self.recorded.unix_timestamp() * 1000).into(),
            Value::String(s) => self.text(s).into(),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.fill(x)).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| (self.text(k), self.fill(x)))
                    .collect(),
            ),
            v => v.clone(),
        }
    }

    fn model(&self, e: &Entry) -> Result<&'static Model, String> {
        model::find(&self.cloud, &e.service)
            .ok_or_else(|| format!("no model of {}/{}", self.cloud, e.service))
    }

    /// The request of an entry, with placeholders filled from the answers so far.
    pub fn request(&mut self, e: &Entry) -> Result<Send, String> {
        self.bind(&e.request);
        for v in e.host.values().chain(e.headers.values()) {
            self.bind(&Value::String(v.clone()));
        }
        let model = self.model(e)?;
        let op = model
            .ops
            .get(&e.op)
            .ok_or_else(|| format!("no model of {}.{}", e.service, e.op))?;
        let input = self.fill(&e.request);
        let mut message = codec::encode_request(model, &e.op, op, &input);
        let region = e.region.clone().unwrap_or_else(|| "us-east-1".into());
        // The shortest pattern that needs no member.
        let pattern = model
            .hosts
            .iter()
            .find(|h| !h.contains("{Bucket}"))
            .ok_or("the model names no host")?;
        let mut host = pattern.replace("{region}", &region);
        for (label, value) in &e.host {
            host = host.replace(&format!("{{{label}}}"), &self.text(value));
        }
        for (k, v) in &e.headers {
            if !message.headers.iter().any(|(name, _)| name == k) {
                message.headers.push((k.clone(), self.text(v)));
            } else if k == "content-type" {
                for (name, value) in &mut message.headers {
                    if name == k {
                        value.clone_from(v);
                    }
                }
            }
        }
        if let Some(v) = &e.api_version {
            message.query.push(("api-version".into(), v.clone()));
        }
        let authorization = match self.cloud.as_str() {
            "aws" => {
                let date = self.recorded.date();
                format!(
                    "AWS4-HMAC-SHA256 Credential=test/{:04}{:02}{:02}/{region}/{}/aws4_request, \
                     SignedHeaders=host, Signature={}",
                    date.year(),
                    u8::from(date.month()),
                    date.day(),
                    model.signing,
                    "0".repeat(64)
                )
            }
            "oci" => format!(
                "Signature version=\"1\",keyId=\"{}/ocid1.user.oc1..mcle/00:11\",algorithm=\
                 \"rsa-sha256\",headers=\"date (request-target) host\",signature=\"AAAA\"",
                self.seeds.tenancy
            ),
            _ => "Bearer parity".into(),
        };
        message
            .headers
            .push(("authorization".into(), authorization));
        Ok(Send { host, message })
    }

    /// Compares an answer with the entry's, learning the emulator's identifiers from it.
    pub fn compare(&mut self, index: usize, e: &Entry, answer: &Message) -> Result<(), String> {
        let model = self.model(e)?;
        let op = model.ops.get(&e.op).ok_or("unknown operation")?;
        let mut found: Vec<(String, String)> = Vec::new();
        if answer.status != e.status {
            found.push((
                "status".into(),
                format!("recorded {}, got {}", e.status, answer.status),
            ));
        }
        let code = (answer.status >= 300)
            .then(|| codec::error_code(model, answer))
            .flatten();
        if code != e.error {
            let show = |c: &Option<String>| c.clone().unwrap_or_else(|| "none".into());
            found.push((
                "error".into(),
                format!("recorded {}, got {}", show(&e.error), show(&code)),
            ));
        }
        if e.status < 300 && answer.status < 300 {
            let actual = codec::decode_response(model, &e.op, op, answer);
            self.value("response", &e.response, &actual, &mut found);
        }
        self.differences
            .extend(found.into_iter().map(|(path, detail)| Difference {
                entry: index + 1,
                op: format!("{}.{}", e.service, e.op),
                path,
                detail,
            }));
        Ok(())
    }

    fn value(
        &mut self,
        path: &str,
        expected: &Value,
        actual: &Value,
        out: &mut Vec<(String, String)>,
    ) {
        match (expected, actual) {
            (Value::String(s), a) if s == "<secret>" && !a.is_null() => {}
            (Value::String(s), Value::Number(n))
                if s == "<epoch>" && n.as_f64().is_some_and(|n| n.abs() < 1e11)
                    || s == "<epoch-ms>" && n.as_f64().is_some_and(|n| n.abs() >= 1e11) => {}
            (Value::String(s), Value::String(a)) if s == "<time>" && time_like(a) => {}
            (Value::String(s), a) if matches!(s.as_str(), "<time>" | "<epoch>" | "<epoch-ms>") => {
                out.push((path.into(), format!("recorded `{s}`, got {a}")));
            }
            (Value::String(s), Value::String(a)) => {
                if !matches(s, a, &mut self.bindings) {
                    out.push((path.into(), format!("recorded `{s}`, got `{a}`")));
                }
            }
            (Value::String(s), Value::Number(a)) if next_placeholder(s).is_some() => {
                if !matches(s, &a.to_string(), &mut self.bindings) {
                    out.push((path.into(), format!("recorded `{s}`, got {a}")));
                }
            }
            (Value::Array(e), Value::Array(a)) => {
                if e.len() != a.len() {
                    out.push((
                        path.into(),
                        format!("recorded {} items, got {}", e.len(), a.len()),
                    ));
                }
                for (i, (e, a)) in e.iter().zip(a).enumerate() {
                    self.value(&format!("{path}[{i}]"), e, a, out);
                }
            }
            (Value::Object(e), Value::Object(a)) => self.object(path, e, a, out),
            (e, a) if e == a => {}
            (e, a) => out.push((path.into(), format!("recorded {e}, got {a}"))),
        }
    }

    fn object(
        &mut self,
        path: &str,
        expected: &Map<String, Value>,
        actual: &Map<String, Value>,
        out: &mut Vec<(String, String)>,
    ) {
        let mut left: BTreeMap<&str, &Value> =
            actual.iter().map(|(k, v)| (k.as_str(), v)).collect();
        for (k, e) in expected {
            let name = self.text(k);
            let direct = left.contains_key(name.as_str())
                && (next_placeholder(k).is_none() || matches(k, &name, &mut self.bindings));
            let direct = direct.then(|| left.remove(name.as_str())).flatten();
            let found = direct.or_else(|| {
                // A key that is itself a placeholder binds to the one key that fits.
                let fits = left
                    .keys()
                    .copied()
                    .find(|a| next_placeholder(k).is_some() && matches(k, a, &mut self.bindings))?;
                left.remove(fits)
            });
            match found {
                Some(a) => self.value(&format!("{path}.{k}"), e, a, out),
                None => out.push((format!("{path}.{k}"), "recorded, missing".into())),
            }
        }
        for k in left.keys() {
            out.push((format!("{path}.{k}"), "not recorded, present".into()));
        }
    }

    /// Applies the fixture's allowances; returns the differences that remain, and a line for
    /// each allowance that nothing needed.
    pub fn finish(mut self, fixture: &Fixture) -> (Vec<Difference>, Vec<String>) {
        let mut unused = Vec::new();
        for (i, e) in fixture.entries.iter().enumerate() {
            for allow in &e.allow {
                let before = self.differences.len();
                self.differences
                    .retain(|d| d.entry != i + 1 || !path_is(&allow.path, &d.path));
                if before == self.differences.len() {
                    unused.push(format!(
                        "entry {} {}.{}: allowance `{}` is not used",
                        i + 1,
                        e.service,
                        e.op,
                        allow.path
                    ));
                }
                if allow.why.trim().is_empty() {
                    unused.push(format!(
                        "entry {}: allowance `{}` gives no reason",
                        i + 1,
                        allow.path
                    ));
                }
            }
        }
        (self.differences, unused)
    }
}

fn path_is(pattern: &str, path: &str) -> bool {
    let mut parts = pattern.split("[*]");
    let Some(first) = parts.next() else {
        return false;
    };
    let Some(mut rest) = path.strip_prefix(first) else {
        return false;
    };
    for part in parts {
        let Some(after) = rest
            .strip_prefix('[')
            .and_then(|r| r.split_once(']'))
            .and_then(|(_, r)| r.strip_prefix(part))
        else {
            return false;
        };
        rest = after;
    }
    rest.is_empty()
}

/// Whether `actual` is `expected` with each placeholder standing for one consistent value.
fn matches(expected: &str, actual: &str, bindings: &mut BTreeMap<String, String>) -> bool {
    let Some((before, placeholder, after)) = next_placeholder(expected) else {
        return expected == actual;
    };
    let Some(actual) = actual.strip_prefix(before) else {
        return false;
    };
    if placeholder == "<secret>" || placeholder == "<time>" {
        return ends(actual).any(|i| matches(after, &actual[i..], bindings));
    }
    if let Some(n) = byte_count(placeholder.trim_matches(['<', '>'])) {
        return actual
            .get(n..)
            .is_some_and(|rest| matches(after, rest, bindings));
    }
    if placeholder == "<endpoint>" {
        let Some(rest) = actual
            .strip_prefix("http://")
            .or_else(|| actual.strip_prefix("https://"))
        else {
            return false;
        };
        let end = rest.find('/').unwrap_or(rest.len());
        return matches(after, &rest[end..], bindings);
    }
    if let Some(bound) = bindings.get(placeholder).cloned() {
        return actual
            .strip_prefix(&bound)
            .is_some_and(|rest| matches(after, rest, bindings));
    }
    for i in ends(actual).filter(|i| *i > 0) {
        let mut trial = bindings.clone();
        trial.insert(placeholder.to_string(), actual[..i].to_string());
        if matches(after, &actual[i..], &mut trial) {
            *bindings = trial;
            return true;
        }
    }
    false
}

fn ends(s: &str) -> impl Iterator<Item = usize> + '_ {
    s.char_indices().map(|(i, _)| i).chain([s.len()])
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_bind_once() {
        let mut b = BTreeMap::new();
        let arn = "arn:aws:sqs:us-east-1:<account:1>:q";
        assert!(matches(arn, "arn:aws:sqs:us-east-1:000000000000:q", &mut b));
        assert!(matches(
            "<endpoint>/<account:1>/q",
            "http://localhost:1/000000000000/q",
            &mut b
        ));
        assert!(!matches("<account:1>", "111111111111", &mut b));
        assert!(!matches(
            arn,
            "arn:aws:sqs:us-east-1:000000000000:other",
            &mut b
        ));
        assert!(path_is("response.Items[*].Id", "response.Items[3].Id"));
        assert!(!path_is("response.Items", "response.Items[0]"));
    }

    fn replay(entries: &str) -> (Fixture, Replay) {
        let header = r#"{"mcle_parity":1,"cloud":"aws","recorded":"2026-01-02T03:04:05Z"}"#;
        let fixture = Fixture::parse(&format!("{header}\n{entries}")).unwrap();
        let replay = Replay::new(&fixture, Seeds::default()).unwrap();
        (fixture, replay)
    }

    fn answer(body: &str, headers: &[(&str, &str)]) -> Message {
        Message {
            status: 200,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
            ..Message::default()
        }
    }

    #[test]
    fn what_was_sent_is_what_must_come_back() {
        let (f, mut r) = replay(
            r#"{"service":"sqs","op":"ListQueueTags","request":{"QueueUrl":"<email:1>"},"status":200,"response":{"Tags":{"<email:1>":"<value:1>","<value:1>":"<value:1>"}}}"#,
        );
        r.request(&f.entries[0]).unwrap();
        let good = r#"{"Tags":{"user1@example.invalid":"x","x":"x"}}"#;
        r.compare(0, &f.entries[0], &answer(good, &[])).unwrap();
        assert_eq!(r.differences, []);

        for bad in [
            r#"{"Tags":{"other@example.invalid":"x","x":"x"}}"#,
            r#"{"Tags":{"user1@example.invalid":"parity1","parity1":"different"}}"#,
        ] {
            let mut r = Replay::new(&f, Seeds::default()).unwrap();
            r.request(&f.entries[0]).unwrap();
            r.compare(0, &f.entries[0], &answer(bad, &[])).unwrap();
            assert!(!r.differences.is_empty(), "{bad}");
        }
    }

    #[test]
    fn bodies_times_and_bare_documents() {
        let (f, mut r) = replay(concat!(
            r#"{"service":"s3","op":"PutObject","request":{"Bucket":"b","Key":"k","Body":"<bytes:5>"},"status":200,"response":{}}"#,
            "\n",
            r#"{"service":"s3","op":"GetObject","request":{"Bucket":"b","Key":"k"},"status":200,"response":{"Body":"<bytes:5>","LastModified":"<time>"}}"#,
            "\n",
            r#"{"service":"s3","op":"GetBucketLocation","request":{"Bucket":"b"},"status":200,"response":{"LocationConstraint":"eu-west-1"}}"#,
            "\n",
            r#"{"service":"s3","op":"PutBucketLifecycleConfiguration","request":{"Bucket":"b","LifecycleConfiguration":{"Rules":[]}},"status":200,"response":{}}"#,
        ));
        assert_eq!(r.request(&f.entries[0]).unwrap().message.body.len(), 5);
        let get = |r: &mut Replay, body: &str, time: &str| {
            r.differences.clear();
            let a = answer(body, &[("last-modified", time)]);
            r.compare(1, &f.entries[1], &a).unwrap();
            r.differences.len()
        };
        assert_eq!(get(&mut r, "xxxxx", "Fri, 02 Jan 2026 03:04:05 GMT"), 0);
        assert_eq!(get(&mut r, "xxxx", "Fri, 02 Jan 2026 03:04:05 GMT"), 1);
        assert_eq!(get(&mut r, "xxxxx", "not-a-date"), 1);

        for (region, differences) in [("eu-west-1", 0), ("us-west-2", 1)] {
            r.differences.clear();
            let xml = format!("<LocationConstraint>{region}</LocationConstraint>");
            r.compare(2, &f.entries[2], &answer(&xml, &[])).unwrap();
            assert_eq!(r.differences.len(), differences, "{region}");
        }
        let body = r.request(&f.entries[3]).unwrap().message.body;
        assert!(body.starts_with(b"<LifecycleConfiguration"));
    }
}
