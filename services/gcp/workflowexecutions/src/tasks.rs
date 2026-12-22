//! `http.*` calls and `googleapis` connectors, made as the workflow's service account.
//! Google APIs and functions are served inside MCLE; only loopback leaves the process.

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mcle_cloud_gcp::flows::{http_error, CONNECTORS};
use mcle_engine_workflow::{TaskCtx, TaskPoll, TaskRunner, WorkflowError};
use mcle_sdk::{
    Body, CallTarget, CloudError, CloudId, Host, InternalCall, OpOutput, Principal, ResourceId,
    Scope,
};
use serde_json::{json, Map, Value};
use std::time::Duration;

const MAX_RESPONSE: usize = 2 * 1024 * 1024;

pub struct Runner {
    pub host: Host,
}

struct Request {
    method: String,
    url: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Bytes,
    authenticated: bool,
    timeout: Duration,
}

struct Response {
    code: u16,
    headers: Map<String, Value>,
    body: Value,
}

fn tagged(tag: &str, message: impl Into<String>) -> WorkflowError {
    let message = message.into();
    WorkflowError {
        value: json!({ "message": message, "tags": [tag] }),
        ..WorkflowError::new(tag, message)
    }
}

fn scalar(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

fn pairs(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), scalar(v)))
        .collect()
}

/// An `http.*` call's arguments.
fn http_request(method: &str, args: &Value) -> Result<Request, WorkflowError> {
    let method = match method {
        "request" => args["method"]
            .as_str()
            .ok_or_else(|| tagged("ValueError", "http.request needs a method"))?,
        m => m,
    };
    let url = args["url"]
        .as_str()
        .ok_or_else(|| tagged("ValueError", "the url must be a string"))?;
    let mut headers = pairs(&args["headers"]);
    let body = match &args["body"] {
        Value::Null => Bytes::new(),
        Value::String(s) => Bytes::from(s.clone()),
        v => {
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                headers.push(("content-type".into(), "application/json".into()));
            }
            Bytes::from(v.to_string())
        }
    };
    let timeout = args["timeout"].as_f64().unwrap_or(300.0).clamp(0.0, 1800.0);
    Ok(Request {
        method: method.to_ascii_uppercase(),
        url: url.to_string(),
        query: pairs(&args["query"]),
        headers,
        body,
        authenticated: !args["auth"].is_null(),
        timeout: Duration::from_secs_f64(timeout),
    })
}

/// A connector's arguments: path parameters, `body`, and the rest as query parameters.
fn connector_request(name: &str, args: &Value) -> Result<Request, WorkflowError> {
    let (_, method, api, template) = CONNECTORS
        .iter()
        .find(|c| c.0 == name)
        .ok_or_else(|| tagged("ValueError", "unknown connector"))?;
    let mut rest = args.as_object().cloned().unwrap_or_default();
    rest.remove("connector_params");
    let body = rest.remove("body").unwrap_or(Value::Null);
    let mut path = String::new();
    for (i, piece) in template.split(['{', '}']).enumerate() {
        if i % 2 == 0 {
            path.push_str(piece);
            continue;
        }
        let (name, greedy) = piece
            .strip_prefix('+')
            .map_or((piece, false), |n| (n, true));
        let value = rest
            .remove(name)
            .map(|v| scalar(&v))
            .ok_or_else(|| tagged("ValueError", format!("the argument {name:?} is required")))?;
        let encode = mcle_sdk::util::percent_encode;
        match greedy {
            true => path.push_str(&value.split('/').map(encode).collect::<Vec<_>>().join("/")),
            false => path.push_str(&encode(&value)),
        }
    }
    Ok(Request {
        method: (*method).into(),
        url: format!("https://{api}.googleapis.com{path}"),
        query: rest.iter().map(|(k, v)| (k.clone(), scalar(v))).collect(),
        headers: vec![("content-type".into(), "application/json".into())],
        body: match body {
            Value::Null => Bytes::new(),
            v => Bytes::from(v.to_string()),
        },
        authenticated: true,
        timeout: Duration::from_secs(300),
    })
}

fn parsed(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into_owned()))
}

fn response_of(out: OpOutput) -> Response {
    let body = match out.body {
        Body::Json(v) => v,
        Body::Bytes { data, .. } => parsed(&data),
        Body::Text { data, .. } => parsed(data.as_bytes()),
        Body::Empty => Value::Null,
    };
    Response {
        code: out.status,
        headers: out
            .headers
            .into_iter()
            .map(|(k, v)| (k, json!(v)))
            .collect(),
        body,
    }
}

/// The error body a Google API sends.
fn error_body(e: &CloudError) -> Value {
    let (code, status) = mcle_cloud_gcp::canonical(e.kind);
    let message = match e.details.get("iamDenied") {
        Some(d) => format!(
            "Permission '{}' denied on resource '{}'.",
            d["action"].as_str().unwrap_or_default(),
            d["resource"].as_str().unwrap_or_default()
        ),
        None => e.message.clone(),
    };
    json!({ "error": { "code": code, "message": message, "status": status } })
}

/// `(host, port, path and query)` of an http or https URL.
fn split_url(url: &str) -> Option<(&str, Option<u16>, &str)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let at = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(at);
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => (h, Some(p.parse().ok()?)),
        _ => (authority, None),
    };
    Some((host, port, path))
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

impl Runner {
    async fn internal(
        &self,
        x: &TaskCtx,
        target: CallTarget,
        r: Request,
        query: Vec<(String, String)>,
    ) -> Result<Response, WorkflowError> {
        let segment = |i| x.exec.id.split('/').nth(i).unwrap_or_default().to_string();
        let principal = Principal {
            cloud: Some(CloudId::GCP),
            kind: "serviceAccount".into(),
            id: format!("serviceAccount:{}", x.exec.role),
            access_key: None,
            account: Some(segment(1)),
            region: Some(segment(3)),
            claims: json!({ "email": x.exec.role }),
        };
        let body = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        let call = InternalCall {
            cloud: CloudId::GCP,
            target,
            sandbox: x.sandbox.clone(),
            principal,
            scope: Scope::Gcp {
                project: segment(1),
                location: segment(3),
            },
            query,
            headers: r.headers,
            body,
            raw: r.body,
            origin: ResourceId::GcpName {
                service: Some("workflowexecutions".into()),
                path: x.exec.id.clone(),
            },
            depth: x.exec.depth.saturating_add(1),
        };
        let invoker = self
            .host
            .invoker()
            .map_err(|e| tagged("SystemError", e.message))?;
        Ok(match invoker.call(call).await {
            Ok(out) => response_of(out),
            Err(e) => Response {
                code: e.http_status,
                headers: Map::new(),
                body: error_body(&e),
            },
        })
    }

    /// Sends the request where it may go: a Google API or function inside MCLE, or loopback.
    async fn send(&self, x: &TaskCtx, mut r: Request) -> Result<Response, WorkflowError> {
        let url = r.url.clone();
        let refused = || {
            tagged(
                "ConnectionError",
                format!(
                    "MCLE: {url} is not reachable; only Google APIs, functions and loopback are"
                ),
            )
        };
        let (host, port, path) = split_url(&url).ok_or_else(refused)?;
        let (path, inline) = path.split_once('?').unwrap_or((path, ""));
        let mut query: Vec<(String, String)> = inline
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (
                    mcle_sdk::util::percent_decode(k),
                    mcle_sdk::util::percent_decode(v),
                )
            })
            .collect();
        query.extend(r.query.clone());
        let emulator = x.exec.meta["base"].as_str().and_then(split_url);
        let local_port = emulator.and_then(|e| e.1);
        let mut path = if path.is_empty() { "/" } else { path }.to_string();
        if let Some(label) = host.strip_suffix(".googleapis.com") {
            if !r.authenticated {
                let e = CloudError::new(
                    mcle_sdk::error::ErrorKind::Unauthenticated,
                    "Request is missing required authentication credential.",
                );
                return Ok(Response {
                    code: 401,
                    headers: Map::new(),
                    body: error_body(&e),
                });
            }
            if label != "www" {
                path = format!("/_gcp/{label}{path}");
            }
        } else if host.ends_with(".a.run.app") || host.ends_with(".cloudfunctions.net") {
            let method = r.method.to_ascii_lowercase();
            let rest = path.trim_start_matches('/').to_string();
            let op = match rest.is_empty() {
                true => format!("invoke.{method}Root"),
                false => format!("invoke.{method}"),
            };
            r.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("host"));
            r.headers.push(("host".into(), host.to_string()));
            let target = CallTarget::Op {
                service: "cloudfunctions".into(),
                op,
                path_params: vec![("path".into(), rest)],
            };
            return self.internal(x, target, r, query).await;
        } else if !is_loopback(host) {
            return Err(refused());
        } else if port != local_port {
            return loopback(r, &query).await;
        }
        let target = CallTarget::Rest {
            method: r.method.clone(),
            path,
        };
        self.internal(x, target, r, query).await
    }

    async fn run(&self, x: &TaskCtx, task: &Value, args: Value) -> Result<Value, WorkflowError> {
        if task["family"] == "connector" {
            let r = connector_request(task["name"].as_str().unwrap_or_default(), &args)?;
            let out = self.send(x, r).await?;
            return match out.code {
                200..=299 => Ok(out.body),
                code => Err(http_error(code, out.body, "HttpError")),
            };
        }
        let r = http_request(task["method"].as_str().unwrap_or_default(), &args)?;
        let out = self.send(x, r).await?;
        if out.code >= 400 {
            return Err(http_error(out.code, out.body, "HttpError"));
        }
        Ok(json!({ "code": out.code, "headers": out.headers, "body": out.body }))
    }
}

/// A plain HTTP request to a server on this machine.
async fn loopback(r: Request, query: &[(String, String)]) -> Result<Response, WorkflowError> {
    let failed = |e: String| tagged("ConnectionError", e);
    if r.url.starts_with("https://") {
        return Err(failed("MCLE: loopback calls must use http".into()));
    }
    let mut url = r.url.split('?').next().unwrap_or_default().to_string();
    for (i, (k, v)) in query.iter().enumerate() {
        let encode = mcle_sdk::util::percent_encode;
        url.push(if i == 0 { '?' } else { '&' });
        url.push_str(&format!("{}={}", encode(k), encode(v)));
    }
    let mut request = hyper::Request::builder().method(r.method.as_str()).uri(url);
    for (k, v) in &r.headers {
        request = request.header(k, v);
    }
    let request = request
        .body(Full::new(r.body))
        .map_err(|e| failed(e.to_string()))?;
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let exchange = async {
        let response = client
            .request(request)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let code = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(k, v)| {
                let v = String::from_utf8_lossy(v.as_bytes()).into_owned();
                (k.to_string(), Value::String(v))
            })
            .collect();
        let body = Limited::new(response.into_body(), MAX_RESPONSE)
            .collect()
            .await
            .map_err(|e| tagged("ResourceLimitError", e.to_string()))?
            .to_bytes();
        Ok(Response {
            code,
            headers,
            body: parsed(&body),
        })
    };
    tokio::time::timeout(r.timeout, exchange)
        .await
        .map_err(|_| tagged("TimeoutError", "the request timed out"))?
}

#[async_trait::async_trait]
impl TaskRunner for Runner {
    async fn start(&self, x: &TaskCtx, task: &Value, input: Value) -> TaskPoll {
        TaskPoll::Done(self.run(x, task, input).await)
    }

    async fn poll(&self, x: &TaskCtx, task: &Value, state: Value) -> TaskPoll {
        TaskPoll::Done(self.run(x, task, state).await)
    }
}
