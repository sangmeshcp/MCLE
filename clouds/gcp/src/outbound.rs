//! Requests MCLE makes on the user's behalf (gateway backends, job targets). Google APIs and
//! function URLs are served inside MCLE; only loopback leaves the process.

use crate::tokens;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mcle_sdk::invoke::{CallTarget, InternalCall};
use mcle_sdk::{
    Body, CloudError, CloudId, Host, OpInput, OpOutput, Principal, ResourceId, SandboxId, Scope,
    DEPTH_HEADER,
};
use serde_json::{json, Value};
use std::time::Duration;

const MAX_RESPONSE: usize = 32 << 20;

pub struct Outbound {
    pub method: String,
    pub url: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    /// The service account the call is made as; empty for an unauthenticated call.
    pub account: String,
    pub project: String,
    pub region: String,
    pub origin: ResourceId,
    pub timeout: Duration,
    /// From [`next_depth`], so that a target calling itself is stopped.
    pub depth: u8,
}

/// The depth of a call made while serving `input`.
pub fn next_depth(input: &OpInput) -> u8 {
    input
        .header(DEPTH_HEADER)
        .and_then(|d| d.parse::<u8>().ok())
        .unwrap_or(0)
        .saturating_add(1)
}

/// The authority and path of an absolute http(s) URL.
pub fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let at = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(at);
    (!authority.is_empty() && !authority.contains('@')).then_some((authority, path))
}

pub fn is_loopback(authority: &str) -> bool {
    let host = authority
        .rsplit_once(':')
        .filter(|(_, p)| !p.contains(']'))
        .map_or(authority, |(h, _)| h);
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn unreachable(message: String) -> CloudError {
    let mut e = CloudError::internal(message);
    e.http_status = 503;
    e
}

pub async fn send(
    host: &Host,
    sandbox: &SandboxId,
    mut o: Outbound,
) -> Result<OpOutput, CloudError> {
    let refused = || {
        unreachable(format!(
            "MCLE: {} is not reachable; only Google APIs, Cloud Run, Cloud Functions and loopback http are",
            o.url
        ))
    };
    let (authority, path) = split_url(&o.url).ok_or_else(refused)?;
    let (path, inline) = path.split_once('?').unwrap_or((path, ""));
    let mut query = mcle_sdk::util::parse_query(inline);
    query.append(&mut o.query);
    let path = if path.is_empty() { "/" } else { path };
    // The gateway routes by the host header, so a forwarded one must not reach it.
    o.headers
        .retain(|(k, _)| !k.eq_ignore_ascii_case(DEPTH_HEADER) && !k.eq_ignore_ascii_case("host"));
    let name = authority.split(':').next().unwrap_or(authority);
    let function = if name.ends_with(".a.run.app") || name.ends_with(".cloudfunctions.net") {
        Some("cloudfunctions")
    } else if name.ends_with(".run.app") {
        Some("run")
    } else {
        None
    };
    let target = if let Some(service) = function {
        let method = o.method.to_ascii_lowercase();
        let rest = path.trim_start_matches('/').to_string();
        o.headers.push(("host".into(), authority.to_string()));
        CallTarget::Op {
            service: service.into(),
            op: if rest.is_empty() {
                format!("invoke.{method}Root")
            } else {
                format!("invoke.{method}")
            },
            path_params: vec![("path".into(), rest)],
        }
    } else if let Some(label) = name.strip_suffix(".googleapis.com") {
        CallTarget::Rest {
            method: o.method.clone(),
            path: match label {
                "www" => path.to_string(),
                _ => format!("/_gcp/{label}{path}"),
            },
        }
    } else if o.url.starts_with("http://") && is_loopback(authority) {
        let mut url = format!("http://{authority}{path}");
        for (i, (k, v)) in query.iter().enumerate() {
            let encode = mcle_sdk::util::percent_encode;
            url.push(if i == 0 { '?' } else { '&' });
            url.push_str(&format!("{}={}", encode(k), encode(v)));
        }
        return http(&o.method, &url, &o.headers, o.body, o.timeout)
            .await
            .map_err(|e| unreachable(format!("upstream connect error: {e}")));
    } else {
        return Err(refused());
    };
    let call = InternalCall {
        cloud: CloudId::GCP,
        target,
        sandbox: sandbox.clone(),
        principal: Principal {
            cloud: Some(CloudId::GCP),
            kind: match o.account.is_empty() {
                true => "anonymous".into(),
                false => "serviceAccount".into(),
            },
            id: match o.account.is_empty() {
                true => "allUsers".into(),
                false => tokens::member(&o.account),
            },
            claims: json!({ "email": o.account }),
            account: Some(o.project.clone()),
            region: Some(o.region.clone()),
            ..Default::default()
        },
        scope: Scope::Gcp {
            project: o.project,
            location: o.region,
        },
        query,
        headers: o.headers,
        body: serde_json::from_slice(&o.body).unwrap_or(Value::Null),
        raw: o.body,
        origin: o.origin,
        depth: o.depth,
    };
    let invoker = host.invoker()?;
    tokio::time::timeout(o.timeout, invoker.call(call))
        .await
        .map_err(|_| {
            let mut e = CloudError::internal("upstream request timeout");
            e.http_status = 504;
            e
        })?
}

/// A plain HTTP exchange with a server on this machine.
pub async fn http(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Bytes,
    timeout: Duration,
) -> Result<OpOutput, String> {
    let mut request = hyper::Request::builder().method(method).uri(url);
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("host") && !k.eq_ignore_ascii_case("content-length") {
            request = request.header(k, v);
        }
    }
    let request = request.body(Full::new(body)).map_err(|e| e.to_string())?;
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let exchange = async {
        let response = client.request(request).await.map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .filter(|(k, _)| {
                !["connection", "content-length", "transfer-encoding"].contains(&k.as_str())
            })
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect();
        let data = Limited::new(response.into_body(), MAX_RESPONSE)
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        let content_type = headers
            .iter()
            .find(|(k, _)| k == "content-type")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let mut out = OpOutput::empty(status);
        out.headers = headers;
        out.body = Body::Bytes { content_type, data };
        Ok(out)
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| "the request timed out".to_string())?
}
