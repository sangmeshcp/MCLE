//! Takes credentials out of the captured copy of a call. The function sees the original bytes.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::Value;

const REDACTED: &str = "redacted";
/// Shorter values are not searched for elsewhere: they would mangle unrelated text.
const SEARCHABLE: usize = 8;

const HEADER_MAPS: &[&str] = &[
    "headers",
    "multivalueheaders",
    "__ce_headers",
    "__ow_headers",
];
const QUERY_MAPS: &[&str] = &[
    "query",
    "querystringparameters",
    "multivaluequerystringparameters",
];
/// Event fields that hold a caller's credential themselves, as authorizer events have.
const CREDENTIALS: &[&str] = &["authorizationtoken", "identitysource", "apikey"];
const URLS: &[&str] = &["url", "path", "rawpath"];
const QUERY_STRINGS: &[&str] = &["rawquerystring", "__ce_query"];

fn credential_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "authorization",
        "cookie",
        "token",
        "secret",
        "api-key",
        "apikey",
    ]
    .iter()
    .any(|p| n.contains(p))
        || [
            "functions-key",
            "subscription-key",
            "access-key",
            "-signature",
            "assertion",
        ]
        .iter()
        .any(|s| n.ends_with(s))
}

fn credential_param(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "signature",
        "token",
        "secret",
        "password",
        "credential",
        "apikey",
        "api-key",
        "api_key",
    ]
    .iter()
    .any(|p| n.contains(p))
        || [
            "sig",
            "code",
            "key",
            "subscription-key",
            "awsaccesskeyid",
            "googleaccessid",
        ]
        .contains(&n.as_str())
}

/// Remembers what it removed, so that an echo of it in a result or log goes too.
#[derive(Default)]
pub(crate) struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    /// An event or response with its credential headers and parameters replaced; anything
    /// that is not JSON, or holds none, comes back byte for byte.
    pub(crate) fn event(&mut self, data: &[u8]) -> Vec<u8> {
        if let Ok(mut v) = serde_json::from_slice::<Value>(data) {
            if self.walk(&mut v) {
                return v.to_string().into_bytes();
            }
        }
        data.to_vec()
    }

    /// `data` without any value removed so far, also looking inside base64 `body` fields.
    pub(crate) fn scrub(&self, data: Vec<u8>) -> Vec<u8> {
        if self.secrets.is_empty() {
            return data;
        }
        let mut data = data;
        if let Ok(mut v) = serde_json::from_slice::<Value>(&data) {
            if self.scrub_bodies(&mut v) {
                data = v.to_string().into_bytes();
            }
        }
        match std::str::from_utf8(&data) {
            Ok(text) => self.scrub_text(text).into_bytes(),
            Err(_) => data,
        }
    }

    pub(crate) fn scrub_text(&self, text: &str) -> String {
        let mut out = text.to_string();
        for s in &self.secrets {
            out = out.replace(s, REDACTED);
        }
        out
    }

    fn scrub_bodies(&self, v: &mut Value) -> bool {
        let Some(Value::String(body)) = v.get_mut("body") else {
            return false;
        };
        let Some(text) = B64
            .decode(body.as_bytes())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
        else {
            return false;
        };
        let clean = self.scrub_text(&text);
        let changed = clean != text;
        if changed {
            *body = B64.encode(clean);
        }
        changed
    }

    fn remember(&mut self, value: &str) {
        // Also the parts: the token after `Bearer`, each cookie's value.
        let parts = value
            .split([' ', ';', ','])
            .map(|p| p.split_once('=').map_or(p, |(_, v)| v));
        for s in std::iter::once(value).chain(parts) {
            if s.len() >= SEARCHABLE && s != REDACTED && !self.secrets.iter().any(|x| x == s) {
                self.secrets.push(s.to_string());
            }
        }
        // Longest first, so a whole value is replaced before a part of it.
        self.secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    }

    fn blank(&mut self, v: &mut Value) -> bool {
        match v {
            Value::String(s) => {
                self.remember(s);
                *s = REDACTED.into();
                true
            }
            Value::Array(a) => a.iter_mut().fold(false, |c, v| self.blank(v) | c),
            Value::Object(o) => o.values_mut().fold(false, |c, v| self.blank(v) | c),
            _ => false,
        }
    }

    fn query(&mut self, v: &mut Value, whole: bool) -> bool {
        match v {
            Value::String(s) => {
                let (head, query) = match s.split_once('?') {
                    Some((h, q)) => (Some(h), q),
                    None if whole => (None, s.as_str()),
                    None => return false,
                };
                let mut changed = false;
                let pairs: Vec<String> = query
                    .split('&')
                    .map(|pair| match pair.split_once('=') {
                        Some((k, val)) if credential_param(k) => {
                            self.remember(val);
                            changed = true;
                            format!("{k}={REDACTED}")
                        }
                        _ => pair.to_string(),
                    })
                    .collect();
                if changed {
                    let query = pairs.join("&");
                    *s = match head {
                        Some(h) => format!("{h}?{query}"),
                        None => query,
                    };
                }
                changed
            }
            Value::Array(a) => a.iter_mut().fold(false, |c, v| self.query(v, whole) | c),
            _ => false,
        }
    }

    fn walk(&mut self, v: &mut Value) -> bool {
        let map = match v {
            Value::Array(a) => return a.iter_mut().fold(false, |c, v| self.walk(v) | c),
            Value::Object(map) => map,
            _ => return false,
        };
        // Code Engine merges query parameters into the top level of its event.
        let merged_query = map.contains_key("__ce_method");
        let mut changed = false;
        for (key, value) in map.iter_mut() {
            let k = key.to_ascii_lowercase();
            changed |= match value {
                Value::Object(headers) if HEADER_MAPS.contains(&k.as_str()) => {
                    headers.iter_mut().fold(false, |c, (name, v)| {
                        c | if credential_header(name) {
                            self.blank(v)
                        } else {
                            // `referer` and `location` can carry a signed URL.
                            self.query(v, false)
                        }
                    })
                }
                Value::Object(params) if QUERY_MAPS.contains(&k.as_str()) => {
                    params.iter_mut().fold(false, |c, (name, v)| {
                        c | (credential_param(name) && self.blank(v))
                    })
                }
                Value::Array(_) if k == "cookies" => self.blank(value),
                _ if CREDENTIALS.contains(&k.as_str()) => self.blank(value),
                Value::String(_) if URLS.contains(&k.as_str()) => self.query(value, false),
                Value::String(_) if QUERY_STRINGS.contains(&k.as_str()) => self.query(value, true),
                _ if merged_query && credential_param(&k) => self.blank(value),
                _ => self.walk(value),
            };
        }
        changed
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_shapes() {
        let mut r = Redactor::default();
        let event = json!({
            "multiValueHeaders": {"AUTHORIZATION": ["Bearer tok-123456789"], "Host": ["h"]},
            "headers": {"X-Functions-Key": "fk-123456789", "referer": "http://a/b?sig=sas-123456789&x=1"},
            "multiValueQueryStringParameters": {"X-Amz-Signature": ["abc-123456789"], "q": ["1"]},
            "cookies": ["sid=cookie-123456789"],
            "authorizationToken": "Bearer auth-123456789",
            "identitySource": ["Bearer idsrc-123456789"],
            "requestContext": {"identity": {"apiKey": "apik-123456789"}},
            "url": "https://h/p?code=code-123456789&n=2",
            "body": {"authorization": "a field of the caller's own"},
        });
        let out: Value = serde_json::from_slice(&r.event(event.to_string().as_bytes())).unwrap();
        let text = out.to_string();
        let hidden = [
            "tok-123456789",
            "fk-123456789",
            "sas-123456789",
            "abc-123456789",
            "cookie-123456789",
            "code-123456789",
            "auth-123456789",
            "idsrc-123456789",
            "apik-123456789",
        ];
        for (i, value) in hidden.iter().enumerate() {
            assert!(!text.contains(value), "value {i} was not redacted");
        }
        assert_eq!(out["url"], "https://h/p?code=redacted&n=2");
        assert_eq!(out["multiValueQueryStringParameters"]["q"], json!(["1"]));
        assert_eq!(out["body"]["authorization"], "a field of the caller's own");

        // Code Engine's shape.
        let ce = json!({"code": "code-abcdefgh", "__ce_method": "GET",
                        "__ce_query": "code=code-abcdefgh", "__ce_headers": {"x-api-key": "k"}});
        let ce = String::from_utf8(r.event(ce.to_string().as_bytes())).unwrap();
        assert!(
            !ce.contains("code-abcdefgh") && !ce.contains(r#""k""#),
            "{ce}"
        );

        // Echoes go too, including inside a base64 body.
        let echo = json!({"status": 200, "body": B64.encode("you sent tok-123456789")});
        let echo: Value = serde_json::from_slice(&r.scrub(echo.to_string().into_bytes())).unwrap();
        assert_eq!(
            B64.decode(echo["body"].as_str().unwrap()).unwrap(),
            b"you sent redacted"
        );
        assert_eq!(r.scrub_text("got Bearer tok-123456789"), "got redacted");

        assert_eq!(r.event(b"{ \"a\": 1 }"), b"{ \"a\": 1 }");
        assert_eq!(r.event(b"not json"), b"not json");
    }
}
