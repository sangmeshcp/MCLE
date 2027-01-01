//! The event objects of CloudFront Functions, and what is read back from them.

use super::http::{join_query, query_pairs, Headers, Req, Resp};
use crate::rules::{add_value, headers_object};
use bytes::Bytes;
use serde_json::{json, Map, Value};

fn querystring(query: &str) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in query_pairs(query) {
        add_value(&mut out, k, json!({ "value": v.unwrap_or_default() }));
    }
    out
}

/// The values of an entry of a headers, cookies or query string object.
fn values(entry: &Value) -> Vec<&Value> {
    match entry["multiValue"].as_array() {
        Some(all) => all.iter().collect(),
        None => vec![entry],
    }
}

fn query_of(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    let mut out = Vec::new();
    for (k, entry) in v.as_object().into_iter().flatten() {
        for one in values(entry) {
            let value = one["value"].as_str().unwrap_or_default();
            out.push((k.as_str(), (!value.is_empty()).then_some(value)));
        }
    }
    join_query(&out)
}

fn request_cookies(headers: &Headers) -> Map<String, Value> {
    let mut out = Map::new();
    for line in headers.all("cookie") {
        for pair in line.split(';') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if !k.trim().is_empty() {
                add_value(&mut out, k.trim(), json!({ "value": v.trim() }));
            }
        }
    }
    out
}

fn response_cookies(headers: &Headers) -> Map<String, Value> {
    let mut out = Map::new();
    for line in headers.all("set-cookie") {
        let (pair, attributes) = line.split_once(';').unwrap_or((line, ""));
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        add_value(
            &mut out,
            k.trim(),
            json!({ "value": v.trim(), "attributes": attributes.trim() }),
        );
    }
    out
}

fn set_cookie_lines(cookies: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for (name, entry) in cookies.as_object().into_iter().flatten() {
        for one in values(entry) {
            let mut line = format!("{name}={}", one["value"].as_str().unwrap_or_default());
            if let Some(a) = one["attributes"].as_str().filter(|a| !a.is_empty()) {
                line.push_str("; ");
                line.push_str(a);
            }
            out.push(line);
        }
    }
    out
}

fn header_pairs(headers: &Value) -> Headers {
    Headers::from(crate::rules::function_headers(headers).unwrap_or_default())
}

pub(crate) fn request_object(req: &Req) -> Value {
    json!({
        "method": req.method,
        "uri": req.uri,
        "querystring": querystring(&req.query),
        "headers": headers_object(&req.headers.0),
        "cookies": request_cookies(&req.headers),
    })
}

pub(crate) fn response_object(resp: &Resp) -> Value {
    json!({
        "statusCode": resp.status,
        "statusDescription": resp.reason.clone().unwrap_or_else(|| reason(resp.status).to_string()),
        "headers": headers_object(&resp.headers.0),
        "cookies": response_cookies(&resp.headers),
    })
}

pub(crate) fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// Puts a returned request back into `req`, touching only what the function changed.
pub(crate) fn apply_request(req: &mut Req, before: &Value, after: &Value) {
    req.uri = after["uri"].as_str().unwrap_or(&req.uri).to_string();
    if after["querystring"] != before["querystring"] {
        req.query = query_of(&after["querystring"]);
    }
    let cookie: Vec<String> = req.headers.all("cookie").map(String::from).collect();
    if after["headers"] != before["headers"] {
        req.headers = header_pairs(&after["headers"]);
        for line in &cookie {
            req.headers.push("cookie", line.clone());
        }
    }
    if after["cookies"] != before["cookies"] {
        let mut pairs = Vec::new();
        for (name, entry) in after["cookies"].as_object().into_iter().flatten() {
            for one in values(entry) {
                pairs.push(format!(
                    "{name}={}",
                    one["value"].as_str().unwrap_or_default()
                ));
            }
        }
        req.headers.remove("cookie");
        if !pairs.is_empty() {
            req.headers.push("cookie", pairs.join("; "));
        }
    }
}

fn body_of(body: &Value) -> Option<Bytes> {
    use base64::Engine as _;
    match body {
        Value::String(s) => Some(Bytes::from(s.clone())),
        Value::Object(o) => {
            let data = o.get("data")?.as_str()?;
            if o.get("encoding").is_some_and(|e| e == "base64") {
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .ok()
                    .map(Bytes::from)
            } else {
                Some(Bytes::from(data.to_string()))
            }
        }
        _ => None,
    }
}

/// The response a viewer-request function made itself.
pub(crate) fn generated(returned: &Value) -> Resp {
    let mut resp = Resp::new(returned["statusCode"].as_u64().unwrap_or(200) as u16);
    resp.reason = returned["statusDescription"].as_str().map(String::from);
    resp.headers = header_pairs(&returned["headers"]);
    for line in set_cookie_lines(&returned["cookies"]) {
        resp.headers.push("set-cookie", line);
    }
    resp.body = body_of(&returned["body"]).unwrap_or_default();
    resp
}

/// Puts what a viewer-response function returned into `resp`.
pub(crate) fn apply_response(resp: &mut Resp, before: &Value, after: &Value) {
    resp.status = after["statusCode"].as_u64().unwrap_or(200) as u16;
    resp.reason = after["statusDescription"].as_str().map(String::from);
    let set_cookie: Vec<String> = resp.headers.all("set-cookie").map(String::from).collect();
    if after["headers"] != before["headers"] {
        resp.headers = header_pairs(&after["headers"]);
        for line in &set_cookie {
            resp.headers.push("set-cookie", line.clone());
        }
    }
    if after["cookies"] != before["cookies"] {
        resp.headers.remove("set-cookie");
        for line in set_cookie_lines(&after["cookies"]) {
            resp.headers.push("set-cookie", line);
        }
    }
    if let Some(body) = body_of(&after["body"]) {
        resp.body = body;
    }
}
