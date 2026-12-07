//! HTTP functions: requests are handed to the shim as JSON and its answer becomes a response.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use mcle_sdk::io::Body;
use mcle_sdk::{OpInput, OpOutput};
use serde_json::{json, Map, Value};

use crate::Outcome;

/// The shim's view of `input`: `route` is the path below the function's own prefix.
pub fn request(input: &OpInput, url: &str, route: &str) -> Bytes {
    let query: Map<String, Value> = input
        .query
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let headers: Map<String, Value> = input
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let route = route.trim_start_matches('/');
    Bytes::from(
        json!({
            "method": input.method,
            "path": format!("/{route}"),
            "route": route,
            "url": url,
            "query": query,
            "headers": headers,
            "body": B64.encode(&input.raw),
        })
        .to_string(),
    )
}

/// The response for an HTTP invocation; a failed function answers 500 as the hosts do.
pub fn response(out: &Outcome) -> OpOutput {
    if out.error.is_some() {
        return OpOutput {
            status: 500,
            headers: vec![("content-type".into(), "text/plain; charset=utf-8".into())],
            body: Body::Bytes {
                content_type: "text/plain; charset=utf-8".into(),
                data: Bytes::from_static(b"Internal Server Error"),
            },
        };
    }
    let v: Value = serde_json::from_slice(&out.payload).unwrap_or(Value::Null);
    let status = v["status"].as_u64().unwrap_or(200) as u16;
    let data = B64
        .decode(v["body"].as_str().unwrap_or_default())
        .unwrap_or_default();
    let mut content_type = "text/html; charset=utf-8".to_string();
    let mut headers = Vec::new();
    if let Some(h) = v["headers"].as_object() {
        for (k, val) in h {
            let val = val
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| val.to_string());
            if k.eq_ignore_ascii_case("content-type") {
                content_type = val;
            } else {
                headers.push((k.clone(), val));
            }
        }
    }
    OpOutput {
        status,
        headers,
        body: Body::Bytes {
            content_type,
            data: Bytes::from(data),
        },
    }
}
