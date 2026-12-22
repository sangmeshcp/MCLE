//! gRPC requests (RFC 0008): a unary call becomes the REST request its descriptor describes and
//! runs through the same pipeline; anything no descriptor serves is answered `UNIMPLEMENTED`.

use crate::pipeline::{Done, Executed};
use crate::server::Gateway;
use bytes::Bytes;
use http::request::Parts;
use http::{HeaderMap, HeaderValue, Response};
use hyper::body::Incoming;
use mcle_core::coverage::CoverageEntry;
use mcle_grpc::{Api, Code, Encoding, GrpcBody, MessageReader, Status};
use mcle_sdk::io::{Body, RequestHead};
use mcle_sdk::{CloudAdapter, FidelityLevel, Plane};
use std::net::IpAddr;
use std::sync::Arc;

pub(crate) struct CloudApi {
    pub adapter: Arc<dyn CloudAdapter>,
    pub api: Api,
}

pub(crate) fn is_grpc(parts: &Parts) -> bool {
    !parts.uri.path().starts_with("/_mcle/")
        && parts
            .headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                ct.strip_prefix("application/grpc")
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['+', ';']))
            })
}

fn apis(gw: &Gateway) -> &[CloudApi] {
    gw.grpc.get_or_init(|| {
        gw.plugins
            .adapters
            .iter()
            .filter_map(|a| match Api::load(a.grpc()?) {
                Ok(api) => Some(CloudApi {
                    adapter: a.clone(),
                    api,
                }),
                Err(e) => {
                    tracing::error!(cloud = %a.cloud(), error = %e, "gRPC descriptors");
                    None
                }
            })
            .collect()
    })
}

/// What a response carries besides its body.
struct Reply {
    headers: HeaderMap,
    body: GrpcBody,
    request_id: Option<(&'static str, String)>,
}

impl Reply {
    fn into_response(self) -> Response<GrpcBody> {
        let mut response = Response::new(self.body);
        let headers = response.headers_mut();
        headers.extend(self.headers);
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/grpc"),
        );
        headers.insert(
            "grpc-accept-encoding",
            HeaderValue::from_static("identity,gzip"),
        );
        if let Some((name, id)) = self.request_id {
            if let (Ok(name), Ok(id)) =
                (http::HeaderName::try_from(name), HeaderValue::from_str(&id))
            {
                headers.insert(name, id);
            }
        }
        response
    }
}

/// A trailers-only error.
fn failed(api: Option<&Api>, status: &Status) -> Reply {
    let (headers, body) = match api {
        Some(api) => (api.status_headers(status), GrpcBody::empty()),
        None => mcle_grpc::status_response(status),
    };
    Reply {
        headers,
        body,
        request_id: None,
    }
}

/// Answers a method no service implements, recording it as L0 under its gRPC name.
fn unimplemented(gw: &Gateway, head: &RequestHead, method: &str) -> Reply {
    let started = std::time::Instant::now();
    let status = Status::new(
        Code::Unimplemented,
        format!(
            "MCLE does not implement gRPC ({method}); use the client's REST transport with this \
             endpoint, and unset any *_EMULATOR_HOST variable, which forces gRPC; fidelity L0"
        ),
    );
    let mut reply = failed(None, &status);
    let adapter = apis(gw)
        .iter()
        .find(|c| c.api.method(method).is_some())
        .map(|c| c.adapter.clone())
        .or_else(|| crate::detect::detect(&gw.plugins.adapters, head));
    let Some(adapter) = adapter else {
        return reply;
    };
    let request_id = gw.host.ids.uuid().to_string();
    let principal = adapter.principal(head);
    let sandbox = crate::pipeline::resolve_sandbox(gw, head, principal.access_key.as_deref());
    let (service, op) = method.rsplit_once('/').unwrap_or(("<unknown>", method));
    let entry = CoverageEntry {
        request_id: request_id.clone(),
        sandbox: sandbox.0,
        cloud: adapter.cloud().to_string(),
        service: service.to_string(),
        op: op.to_string(),
        level: FidelityLevel::L0,
        plane: Plane::Data,
        outcome: "NotImplemented".into(),
        status: 200,
        iam: "n/a".into(),
        fault: None,
    };
    gw.record(entry, &principal.id, None, started);
    reply.request_id = Some((adapter.request_id_header(), request_id));
    reply
}

pub(crate) async fn handle(
    gw: &Arc<Gateway>,
    parts: Parts,
    body: Incoming,
    secure: bool,
    peer: IpAddr,
) -> Response<GrpcBody> {
    let head = crate::pipeline::head_from_parts(&parts);
    let method = head.path.trim_start_matches('/').to_string();
    let found = apis(gw)
        .iter()
        .find_map(|c| Some((c, c.api.method(&method)?)));
    let Some((cloud, desc)) = found.filter(|(_, m)| !m.is_streaming() && m.has_http_rule()) else {
        return unimplemented(gw, &head, &method).into_response();
    };
    let call = unary(gw, cloud, desc, head, body, secure, peer);
    call.await.into_response()
}

/// Metadata and routing for the REST request that stands for a call.
fn rest_head(
    gw: &Gateway,
    adapter: &dyn CloudAdapter,
    default_host: Option<&str>,
    grpc: &RequestHead,
    call: &mcle_grpc::RestCall,
) -> RequestHead {
    let mut head = RequestHead {
        method: call.verb.clone(),
        path: call.path.clone(),
        query: call.query.clone(),
        host: grpc.host.clone(),
        headers: grpc
            .headers
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "content-type" | "content-length" | "te" | "host"
                ) && !k.starts_with("grpc-")
            })
            .cloned()
            .collect(),
    };
    head.headers
        .push(("content-type".into(), "application/json".into()));
    // The service's own host names it for routing. A mixin such as `IAMPolicy` declares a
    // host that no service answers to, and is routed by path instead.
    if let Some(host) = default_host {
        let own = RequestHead {
            host: host.to_string(),
            ..head.clone()
        };
        let routable = adapter
            .route_request(&own, &serde_json::Value::Null)
            .service_hint
            .is_some_and(|hint| {
                gw.plugins.services.iter().any(|s| {
                    s.manifest().cloud == adapter.cloud()
                        && s.manifest().signing_name.eq_ignore_ascii_case(hint)
                })
            });
        if routable {
            head.host = own.host;
        }
    }
    head.headers.push(("host".into(), head.host.clone()));
    head
}

async fn unary(
    gw: &Arc<Gateway>,
    cloud: &CloudApi,
    method: &mcle_grpc::Method,
    head: RequestHead,
    body: Incoming,
    secure: bool,
    peer: IpAddr,
) -> Reply {
    let api = Some(&cloud.api);
    let deadline = head
        .header("grpc-timeout")
        .and_then(mcle_grpc::parse_timeout);
    let started = tokio::time::Instant::now();
    let request = async {
        let encoding = Encoding::from_header(head.header("grpc-encoding"))?;
        let mut reader = MessageReader::new(body, encoding);
        let Some(message) = reader.next().await? else {
            return Err(Status::new(Code::Internal, "missing request message"));
        };
        if reader.next().await?.is_some() {
            return Err(Status::new(Code::Internal, "more than one request message"));
        }
        method.transcode(message)
    };
    let call = match within(deadline, started, request).await {
        Ok(Ok(call)) => call,
        Ok(Err(status)) | Err(status) => return failed(api, &status),
    };
    let rest = rest_head(gw, &*cloud.adapter, method.default_host(), &head, &call);
    let raw = call
        .body
        .map_or_else(Bytes::new, |b| Bytes::from(b.to_string()));
    let (gw, adapter) = (gw.clone(), cloud.adapter.clone());
    // A task of its own: a call that outlives its deadline still completes and is recorded.
    let task = tokio::spawn(async move {
        crate::pipeline::execute_for(&gw, adapter, rest, raw, secure, peer).await
    });
    let executed = match within(deadline, started, task).await {
        Ok(Ok(executed)) => executed,
        Ok(Err(e)) => return failed(api, &Status::new(Code::Internal, e.to_string())),
        Err(status) => return failed(api, &status),
    };
    let done = match executed {
        Executed::Done(done) => done,
        Executed::Unclaimed(message) => {
            return failed(api, &Status::new(Code::Unimplemented, message))
        }
    };
    let Done {
        adapter,
        ctx,
        result,
    } = *done;
    let response = match result {
        Ok(out) if out.status < 400 => match out.body {
            Body::Json(v) => method.encode(v),
            Body::Empty => method.encode(serde_json::Value::Null),
            _ => Err(Status::new(Code::Internal, "the response is not JSON")),
        },
        Ok(out) => Err(Status::new(
            Code::Unknown,
            format!("the operation answered HTTP {}", out.status),
        )),
        Err(e) => {
            let rendered = adapter.render_error(&ctx, &ctx.protocol, &e);
            let envelope = match rendered.body {
                Body::Json(v) => v,
                _ => serde_json::Value::Null,
            };
            Err(Status::from_error(&e, &envelope))
        }
    };
    let mut reply = match response {
        Ok(message) => Reply {
            headers: HeaderMap::new(),
            body: GrpcBody::unary(&message),
            request_id: None,
        },
        Err(status) => failed(api, &status),
    };
    reply.request_id = Some((adapter.request_id_header(), ctx.request_id));
    reply
}

/// `future`, unless the call's deadline passes first.
async fn within<F: std::future::Future>(
    deadline: Option<std::time::Duration>,
    started: tokio::time::Instant,
    future: F,
) -> Result<F::Output, Status> {
    let expired = || Status::new(Code::DeadlineExceeded, "the call's deadline passed");
    match deadline.and_then(|d| started.checked_add(d)) {
        Some(at) => tokio::time::timeout_at(at, future)
            .await
            .map_err(|_| expired()),
        None => Ok(future.await),
    }
}
