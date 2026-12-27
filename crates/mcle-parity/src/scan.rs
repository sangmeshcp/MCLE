//! The last look before a recording is written: known secret values, key formats and strings
//! too random to be anything a person chose.

use crate::codec::encode_segment;
use crate::fixture::{Entry, Fixture};
use crate::message::Exchange;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde_json::Value;
use std::collections::BTreeSet;

/// Values that were secret somewhere in a recording: none may appear anywhere in it.
#[derive(Debug, Default)]
pub struct Taint {
    values: BTreeSet<String>,
}

/// Cookies as short as `1` or `on` say nothing.
const COOKIE: usize = 4;

/// Shorter secrets are only matched as whole values: as substrings they would match anything.
const SUBSTRING: usize = 8;

impl Taint {
    pub fn add(&mut self, value: &str) {
        if value.is_empty() || value == "<secret>" {
            return;
        }
        self.values.insert(value.to_string());
        if value.len() >= SUBSTRING {
            self.values.insert(encode_segment(value, false));
            for engine in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
                self.values.insert(engine.encode(value));
                if let Ok(Ok(plain)) = engine.decode(value).map(String::from_utf8) {
                    if plain.len() >= SUBSTRING {
                        self.values.insert(plain);
                    }
                }
            }
        }
    }

    pub fn contains(&self, s: &str) -> bool {
        let mut text = s.to_string();
        // A URL within a URL is encoded twice.
        for _ in 0..3 {
            if self.holds(&text) {
                return true;
            }
            let decoded = percent_decode(&text);
            if decoded == text {
                return false;
            }
            text = decoded;
        }
        self.holds(&text)
    }

    fn holds(&self, s: &str) -> bool {
        self.values.contains(s)
            || self
                .values
                .iter()
                .any(|v| v.len() >= SUBSTRING && s.contains(v.as_str()))
    }

    /// The credentials a request and its response carry outside their members.
    pub fn add_credentials(&mut self, exchange: &Exchange) {
        for (name, value) in &exchange.request.headers {
            match name.as_str() {
                "authorization" | "proxy-authorization" => self.add_authorization(value),
                "cookie" => value.split(';').for_each(|c| self.add_cookie(c)),
                "x-amz-security-token"
                | "x-goog-api-key"
                | "x-api-key"
                | "api-key"
                | "ocp-apim-subscription-key"
                | "x-auth-token"
                | "x-goog-iam-authorization-token"
                | "x-ms-authorization-auxiliary" => self.add(value),
                _ => {}
            }
        }
        for (name, value) in &exchange.response.headers {
            if name == "set-cookie" {
                // What follows the first pair are attributes.
                self.add_cookie(value.split(';').next().unwrap_or(value));
            }
        }
        for (name, value) in &exchange.request.query {
            const SECRET: &[&str] = &[
                "x-amz-signature",
                "x-amz-security-token",
                "x-amz-credential",
                "x-goog-signature",
                "x-goog-credential",
                "signature",
                "sig",
                "key",
                "token",
                "access_token",
                "api_key",
                "apikey",
                "code",
            ];
            if SECRET.contains(&name.to_ascii_lowercase().as_str()) {
                self.add(value);
            }
        }
    }

    fn add_cookie(&mut self, pair: &str) {
        if let Some((_, v)) = pair.split_once('=') {
            let v = v.trim().trim_matches('"');
            if v.len() >= COOKIE {
                self.add(v);
            }
        }
    }

    fn add_authorization(&mut self, value: &str) {
        let (scheme, rest) = value.split_once(' ').unwrap_or(("", value));
        if scheme.starts_with("AWS4-") || scheme.eq_ignore_ascii_case("signature") {
            for part in rest.split([',', ' ']) {
                let Some((name, v)) = part.split_once('=') else {
                    continue;
                };
                let v = v.trim_matches('"');
                match name.trim() {
                    "Credential" => self.add(v.split('/').next().unwrap_or(v)),
                    "Signature" | "signature" => self.add(v),
                    _ => {}
                }
            }
        } else {
            self.add(rest.trim());
            let user = STANDARD.decode(rest.trim()).map(String::from_utf8);
            if let (true, Ok(Ok(user))) = (scheme.eq_ignore_ascii_case("basic"), user) {
                self.add(user.split_once(':').map_or(&user, |(_, password)| password));
            }
        }
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |i: usize| b.get(i).and_then(|c| char::from(*c).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push(u8::try_from(high * 16 + low).unwrap_or(b'%'));
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn entropy(s: &str) -> f64 {
    let mut seen = [0u32; 256];
    for b in s.bytes() {
        seen[usize::from(b)] += 1;
    }
    let n = s.len() as f64;
    seen.iter()
        .filter(|c| **c > 0)
        .map(|c| {
            let p = f64::from(*c) / n;
            -p * p.log2()
        })
        .sum()
}

fn mixed(s: &str) -> u32 {
    u32::from(s.bytes().any(|b| b.is_ascii_uppercase()))
        + u32::from(s.bytes().any(|b| b.is_ascii_lowercase()))
        + u32::from(s.bytes().any(|b| b.is_ascii_digit()))
}

const PREFIXES: &[(&str, usize)] = &[
    ("AKIA", 16),
    ("ASIA", 16),
    ("AIza", 30),
    ("ya29.", 10),
    ("ghp_", 20),
    ("github_pat_", 20),
    ("glpat-", 16),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("sk-", 20),
    ("eyJ", 20),
    ("ocid1.credential.", 1),
];

const MARKERS: &[&str] = &[
    "-----BEGIN",
    "AccountKey=",
    "SharedAccessKey=",
    "SharedAccessSignature",
    "X-Amz-Signature",
    "X-Amz-Security-Token",
    "X-Goog-Signature",
    "AWS4-HMAC-SHA256",
    "Bearer ",
    "Basic ",
    "password=",
    "Password=",
    "pwd=",
    "secret=",
    "client_secret",
    "&sig=",
    "?sig=",
    "://",
];

/// Why `s` must not be written, if it must not.
fn finding(s: &str) -> Option<&'static str> {
    for marker in MARKERS {
        // A URL may only hold credentials before its host.
        if *marker == "://" {
            let authority = s
                .split("://")
                .skip(1)
                .map(|r| r.split(['/', '?', '#']).next().unwrap_or(r));
            if authority
                .clone()
                .any(|a| a.contains('@') && a.contains(':'))
            {
                return Some("a URL with a password");
            }
        } else if s.contains(marker) {
            return Some("a key or credential format");
        }
    }
    let word = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    for part in s.split(|c| !word(c)) {
        for (prefix, rest) in PREFIXES {
            if part
                .strip_prefix(prefix)
                .is_some_and(|r| r.len() >= *rest && r.chars().any(|c| c.is_ascii_digit()))
            {
                return Some("a key or token format");
            }
        }
    }
    // Base64 keys keep `+` and `/`; other tokens are unbroken runs.
    let base64 = |c: char| c.is_ascii_alphanumeric() || "+/".contains(c);
    if s.split(|c| !base64(c))
        .any(|p| p.len() >= 32 && mixed(p) == 3 && entropy(p) >= 4.0)
    {
        return Some("a high-entropy string");
    }
    let random = s.split(|c: char| !c.is_ascii_alphanumeric()).any(|p| {
        let digits = p.bytes().filter(u8::is_ascii_digit).count();
        let letters = p.len() - digits;
        p.len() >= 20 && mixed(p) >= 2 && digits >= 3 && letters >= 3 && entropy(p) >= 3.5
    });
    let symbols = s.split([' ', '"', ',', ':', '/']).any(|p| {
        p.len() >= 24
            && mixed(p) == 3
            && p.bytes().any(|b| b"~!@#$%^&*+=".contains(&b))
            && entropy(p) >= 4.2
    });
    (random || symbols).then_some("a high-entropy string")
}

/// Placeholders are ours, and break up what surrounds them.
fn without_placeholders(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, ph, after)) = crate::redact::next_placeholder(rest) {
        out.push_str(before);
        out.push(' ');
        let _ = ph;
        rest = after;
    }
    out.push_str(rest);
    out
}

fn walk(v: &Value, path: &mut String, taint: &Taint) -> Result<(), String> {
    match v {
        Value::String(s) => string(s, path, taint),
        Value::Number(n) => match taint.contains(&n.to_string()) {
            true => Err(refusal(path, "a value that is secret elsewhere")),
            false => Ok(()),
        },
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                let len = path.len();
                path.push_str(&format!("[{i}]"));
                walk(x, path, taint)?;
                path.truncate(len);
            }
            Ok(())
        }
        Value::Object(o) => {
            for (k, x) in o {
                let len = path.len();
                // A key may itself be the secret, so it is not named until it has passed.
                string(k, &format!("{path}.{{key}}"), taint)?;
                path.push('.');
                path.push_str(k);
                walk(x, path, taint)?;
                path.truncate(len);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn refusal(path: &str, why: &str) -> String {
    format!("refusing to write the recording: `{path}` holds {why}")
}

fn string(s: &str, path: &str, taint: &Taint) -> Result<(), String> {
    if taint.contains(s) {
        return Err(refusal(path, "a value that is secret elsewhere"));
    }
    match finding(&without_placeholders(s)) {
        Some(why) => Err(refusal(path, why)),
        None => Ok(()),
    }
}

pub fn check(fixture: &Fixture, taint: &Taint) -> Result<(), String> {
    for (i, e) in fixture.entries.iter().enumerate() {
        let Entry { service, op, .. } = e;
        let doc = serde_json::to_value(e).map_err(|e| e.to_string())?;
        let mut path = format!("entry {} ({service} {op})", i + 1);
        walk(&doc, &mut path, taint)?;
    }
    let header = serde_json::to_value(&fixture.header).map_err(|e| e.to_string())?;
    walk(&header, &mut "header".to_string(), taint)
}

#[cfg(test)]
mod tests {
    use super::finding;

    #[test]
    fn finds_keys_and_passes_names() {
        for (i, secret) in [
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "-----BEGIN PRIVATE KEY-----",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NSJ9.abc",
            "postgres://u:hunter2@db/x",
            "key is d8Kq2Lm9Zx4Vb7Nc1Pw6Ty3R",
            "password=hunter2",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(finding(secret).is_some(), "missed number {i}");
        }
        for plain in [
            "parity-run1-queue",
            "ApproximateNumberOfMessagesNotVisible",
            "arn:aws:sqs:us-east-1:<account:1>:parity-run1-queue",
            "arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole",
            "{\"Version\":\"2012-10-17\",\"Statement\":[]}",
            "application/x-amz-json-1.0",
            "https://example.com/a/b",
        ] {
            assert_eq!(finding(plain), None, "refused {plain}");
        }
    }
}
