//! The HTTP shapes AWS uses when a request becomes a Lambda event and a Lambda result becomes
//! a response, shared by load balancers, function URLs and API Gateway.

use base64::Engine as _;
use bytes::Bytes;
use mcle_sdk::{Body, OpInput, OpOutput};
use serde_json::{json, Map, Value};

pub fn plain(status: u16, content_type: &str, body: &str) -> OpOutput {
    OpOutput {
        status,
        headers: vec![],
        body: Body::Text {
            content_type: content_type.into(),
            data: body.into(),
        },
    }
}

/// The query string rebuilt from decoded pairs.
pub fn query_string(query: &[(String, String)]) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    query
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Pairs as a map, repeated names joined with commas.
pub fn joined(pairs: &[(String, String)], lower: bool) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in pairs {
        let k = if lower {
            k.to_ascii_lowercase()
        } else {
            k.clone()
        };
        match out.get_mut(&k) {
            Some(Value::String(s)) => {
                s.push(',');
                s.push_str(v);
            }
            _ => {
                out.insert(k, json!(v));
            }
        }
    }
    out
}

pub fn lower_headers(input: &OpInput) -> Map<String, Value> {
    joined(&input.headers, true)
}

/// The body as event text and whether it is base64: textual content types that are UTF-8 pass
/// through.
pub fn body_field(raw: &Bytes, headers: &Map<String, Value>) -> (String, bool) {
    let ct = headers
        .get("content-type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let textual = ct.is_empty()
        || ct.starts_with("text/")
        || ct.contains("json")
        || ct.contains("xml")
        || ct.contains("x-www-form-urlencoded")
        || ct.contains("javascript");
    match std::str::from_utf8(raw) {
        Ok(s) if textual => (s.to_string(), false),
        _ => (base64::engine::general_purpose::STANDARD.encode(raw), true),
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Maps a Lambda proxy result (`statusCode`, `headers`, `body`, `isBase64Encoded`) to HTTP.
/// With `loose` (function URLs, payload format 2.0) any other JSON result becomes a 200 JSON
/// body. `None` when the result is not a valid proxy response.
pub fn proxy_response(payload: &[u8], loose: bool) -> Option<OpOutput> {
    let parsed: Option<Value> = serde_json::from_slice(payload).ok();
    let Some(Value::Object(r)) = parsed.clone().filter(|v| v.get("statusCode").is_some()) else {
        return match parsed {
            Some(Value::String(s)) if loose => Some(plain(200, "application/json", &s)),
            Some(other) if loose => Some(OpOutput::json(other)),
            _ => None,
        };
    };
    let status = r["statusCode"]
        .as_u64()
        .or_else(|| r["statusCode"].as_str().and_then(|s| s.parse().ok()))
        .and_then(|s| u16::try_from(s).ok())
        .filter(|s| (100..600).contains(s))?;
    let mut headers: Vec<(String, String)> = vec![];
    let mut content_type = None;
    let mut add = |k: &str, v: String| {
        if k.eq_ignore_ascii_case("content-type") {
            content_type = Some(v);
        } else {
            headers.push((k.to_string(), v));
        }
    };
    if let Some(h) = r.get("headers").and_then(Value::as_object) {
        for (k, v) in h {
            add(k, v.as_str().map_or_else(|| v.to_string(), String::from));
        }
    }
    if let Some(h) = r.get("multiValueHeaders").and_then(Value::as_object) {
        for (k, vs) in h {
            for v in strings(vs) {
                add(k, v);
            }
        }
    }
    for c in strings(r.get("cookies").unwrap_or(&Value::Null)) {
        add("set-cookie", c);
    }
    let text = match r.get("body") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    };
    let data = if r.get("isBase64Encoded") == Some(&json!(true)) {
        base64::engine::general_purpose::STANDARD
            .decode(text.as_bytes())
            .unwrap_or_default()
    } else {
        text.into_bytes()
    };
    let content_type = content_type.unwrap_or_else(|| {
        if loose {
            "application/json".into()
        } else {
            "application/octet-stream".into()
        }
    });
    Some(OpOutput {
        status,
        headers,
        body: if data.is_empty() {
            Body::Empty
        } else {
            Body::Bytes {
                content_type,
                data: Bytes::from(data),
            }
        },
    })
}
