//! What an edge function may change: the read-only and disallowed headers of each event, and
//! the shape of the object a CloudFront Function returns.

use serde_json::{json, Map, Value};

/// The largest object a CloudFront Function may return.
const MAX_RESULT: usize = 40 * 1024;

const DISALLOWED: [&str; 20] = [
    "connection",
    "expect",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "trailer",
    "upgrade",
    "x-accel-buffering",
    "x-accel-charset",
    "x-accel-limit-rate",
    "x-accel-redirect",
    "x-cache",
    "x-forwarded-proto",
    "x-real-ip",
    "x-amzn-auth",
    "x-amzn-cf-billing",
    "x-amzn-cf-id",
    "x-amzn-cf-xff",
    "x-amzn-requestid",
];
const DISALLOWED_PREFIXES: [&str; 3] = ["x-amz-cf-", "x-amzn-", "x-edge-"];

/// Whether no edge function may add the header `name` (lower case).
pub(crate) fn disallowed(name: &str) -> bool {
    DISALLOWED.contains(&name) || DISALLOWED_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Headers a function of `event_type` may read and not change.
pub(crate) fn read_only(event_type: &str) -> &'static [&'static str] {
    match event_type {
        "viewer-request" => &["content-length", "host", "transfer-encoding", "via"],
        "origin-request" => &[
            "accept-encoding",
            "content-length",
            "if-modified-since",
            "if-none-match",
            "if-range",
            "if-unmodified-since",
            "transfer-encoding",
            "via",
        ],
        "origin-response" => &["transfer-encoding", "via"],
        _ => &[
            "content-encoding",
            "content-length",
            "transfer-encoding",
            "warning",
            "via",
        ],
    }
}

/// Compares the header values before and after a function ran; both are `name -> values`.
pub(crate) fn check_headers(
    event_type: &str,
    before: &[(String, String)],
    after: &[(String, String)],
) -> Result<(), String> {
    let of = |list: &[(String, String)], name: &str| -> Vec<String> {
        list.iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .collect()
    };
    for name in read_only(event_type) {
        if of(before, name) != of(after, name) {
            return Err(format!(
                "The function added, changed or removed the read-only header {name}"
            ));
        }
    }
    for (name, _) in after {
        if disallowed(name) && of(before, name) != of(after, name) {
            return Err(format!("The function added the disallowed header {name}"));
        }
    }
    Ok(())
}

/// The header values of a CloudFront Functions headers object.
pub(crate) fn function_headers(headers: &Value) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let Some(map) = headers.as_object() else {
        return if headers.is_null() {
            Ok(out)
        } else {
            Err("headers must be an object".into())
        };
    };
    for (name, entry) in map {
        let name = name.to_ascii_lowercase();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&b))
        {
            return Err(format!("{name:?} is not a valid header name"));
        }
        let value = |v: &Value| -> Result<String, String> {
            v["value"]
                .as_str()
                .filter(|s| !s.contains(['\r', '\n', '\0']))
                .map(String::from)
                .ok_or_else(|| format!("headers[\"{name}\"] needs a string value"))
        };
        match entry["multiValue"].as_array() {
            Some(all) => {
                for v in all {
                    out.push((name.clone(), value(v)?));
                }
            }
            None => out.push((name.clone(), value(entry)?)),
        }
    }
    Ok(out)
}

pub(crate) enum Returned {
    Request(Value),
    Response(Value),
}

/// Checks what a CloudFront Function returned for `event`.
pub(crate) fn check_returned(event: &Value, returned: Value) -> Result<Returned, String> {
    let event_type = event["context"]["eventType"].as_str().unwrap_or_default();
    if !returned.is_object() {
        return Err("The function must return a request or a response object".into());
    }
    if returned.to_string().len() > MAX_RESULT {
        return Err("The object the function returned is larger than 40 KB".into());
    }
    let is_response = returned.get("statusCode").is_some();
    if is_response {
        if !returned["statusCode"]
            .as_u64()
            .is_some_and(|s| (100..600).contains(&s))
        {
            return Err("statusCode must be an integer from 100 to 599".into());
        }
        let before = function_headers(&event["response"]["headers"])?;
        let after = function_headers(&returned["headers"])?;
        let before = if event_type == "viewer-response" {
            before
        } else {
            Vec::new()
        };
        check_headers("viewer-response", &before, &after)?;
        if !returned["statusDescription"].is_null() && !returned["statusDescription"].is_string() {
            return Err("statusDescription must be a string".into());
        }
        let body = &returned["body"];
        let ok = match body {
            Value::Null | Value::String(_) => true,
            Value::Object(o) => {
                o.get("data").is_some_and(Value::is_string)
                    && o.get("encoding")
                        .is_none_or(|e| e == "text" || e == "base64")
            }
            _ => false,
        };
        if !ok {
            return Err("body must be a string or {encoding: text|base64, data}".into());
        }
        check_cookies(&returned["cookies"])?;
        return Ok(Returned::Response(returned));
    }
    if event_type != "viewer-request" {
        return Err("A viewer-response function must return a response".into());
    }
    let sent = &event["request"];
    if returned["method"] != sent["method"] {
        return Err("The function cannot change the request method".into());
    }
    if !returned["uri"]
        .as_str()
        .is_some_and(|u| u.starts_with('/') && !u.contains(['\r', '\n', ' ', '?', '#']))
    {
        return Err("uri must be a string starting with / without a query string".into());
    }
    if returned.get("body").is_some() && returned["body"] != sent["body"] {
        return Err("A CloudFront Function cannot change the request body".into());
    }
    check_headers(
        event_type,
        &function_headers(&sent["headers"])?,
        &function_headers(&returned["headers"])?,
    )?;
    check_querystring(&returned["querystring"])?;
    check_cookies(&returned["cookies"])?;
    Ok(Returned::Request(returned))
}

fn check_querystring(q: &Value) -> Result<(), String> {
    match q {
        Value::Null | Value::String(_) => Ok(()),
        Value::Object(map) => {
            for (name, entry) in map {
                if !entry["value"].is_string() {
                    return Err(format!("querystring[\"{name}\"] needs a string value"));
                }
            }
            Ok(())
        }
        _ => Err("querystring must be an object".into()),
    }
}

fn check_cookies(c: &Value) -> Result<(), String> {
    let Some(map) = c.as_object() else {
        return if c.is_null() {
            Ok(())
        } else {
            Err("cookies must be an object".into())
        };
    };
    for (name, entry) in map {
        if !entry["value"].is_string() {
            return Err(format!("cookies[\"{name}\"] needs a string value"));
        }
    }
    Ok(())
}

/// A headers object as CloudFront Functions get it, without the cookie headers.
pub(crate) fn headers_object(headers: &[(String, String)]) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in headers {
        let k = k.to_ascii_lowercase();
        if k == "cookie" || k == "set-cookie" {
            continue;
        }
        add_value(&mut out, &k, json!({ "value": v }));
    }
    out
}

/// Adds a value under `name`, moving to `multiValue` from the second one.
pub(crate) fn add_value(map: &mut Map<String, Value>, name: &str, entry: Value) {
    match map.get_mut(name) {
        None => {
            map.insert(name.to_string(), entry);
        }
        Some(have) => {
            if !have["multiValue"].is_array() {
                let first = have.clone();
                have["multiValue"] = json!([first]);
            }
            if let Some(all) = have["multiValue"].as_array_mut() {
                all.push(entry);
            }
        }
    }
}
