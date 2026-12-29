//! gRPC requests (RFC 0008): a unary call becomes the REST request its descriptor describes and
//! runs through the same pipeline; anything no descriptor serves is answered `UNIMPLEMENTED`.

use crate::pipeline::{Done, Executed, StreamCall};
use crate::server::Gateway;
use bytes::Bytes;
use http::request::Parts;
use http::{HeaderMap, HeaderValue, Response};
use hyper::body::{Frame, Incoming};
use mcle_core::coverage::CoverageEntry;
use mcle_grpc::{Api, Code, Encoding, GrpcBody, MessageReader, Status};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::{Body, RequestHead};
use mcle_sdk::{CloudAdapter, CloudError, FidelityLevel, MessageSink, MessageSource, Plane};
use std::net::IpAddr;
use std::sync::Arc;
use tokio::sync::mpsc;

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
    reset: bool,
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
        if self.reset {
            response
                .extensions_mut()
                .insert(crate::pipeline::ResetConnection);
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
        reset: false,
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
            "MCLE does not implement the gRPC method {method}; if its service has a REST API, use \
             the client's REST transport with this endpoint, and unset the service's \
             *_EMULATOR_HOST variable, which forces gRPC; fidelity L0"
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
        via: None,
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
    let Some((cloud, desc)) = found else {
        return unimplemented(gw, &head, &method).into_response();
    };
    // A method a facade serves itself: one that streams from the client, or one that no
    // `google.api.http` rule can turn into a REST request.
    let served = gw
        .plugins
        .services
        .iter()
        .filter(|s| s.manifest().cloud == cloud.adapter.cloud())
        .find_map(|s| {
            let found = s.stream_ops().iter().find(|o| o.method == method)?;
            Some((s.clone(), found.op))
        });
    if let Some((service, op)) = served {
        let call = StreamCall {
            adapter: cloud.adapter.clone(),
            service,
            op,
            head,
            request_id: gw.host.ids.uuid().to_string(),
            secure,
            peer,
        };
        return streaming(gw, method, call, body).into_response();
    }
    if desc.is_client_streaming() || !desc.has_http_rule() {
        return unimplemented(gw, &head, &method).into_response();
    }
    let call = unary(gw, cloud, desc, head, body, secure, peer);
    call.await.into_response()
}

/// Response frames buffered before the producer waits for the client to read.
const STREAM_BUFFER: usize = 4;

struct Source {
    reader: MessageReader<Incoming>,
    gw: Arc<Gateway>,
    method: String,
}

fn method_of<'a>(gw: &'a Gateway, name: &str) -> Option<(&'a CloudApi, &'a mcle_grpc::Method)> {
    apis(gw).iter().find_map(|c| Some((c, c.api.method(name)?)))
}

fn error_of(status: Status) -> CloudError {
    let (kind, http) = match status.code {
        Code::InvalidArgument => (ErrorKind::InvalidArgument, 400),
        Code::ResourceExhausted => (ErrorKind::Throttled, 429),
        Code::Unimplemented => (ErrorKind::NotImplemented, 501),
        Code::DeadlineExceeded => (ErrorKind::Internal, 504),
        Code::Unavailable => (ErrorKind::Internal, 503),
        _ => (ErrorKind::Internal, 500),
    };
    CloudError::new(kind, status.message)
        .with_code(status.code.name())
        .with_status(http)
}

#[async_trait::async_trait]
impl MessageSource for Source {
    async fn recv(&mut self) -> Option<Result<serde_json::Value, CloudError>> {
        let message = match self.reader.next().await {
            Ok(m) => m?,
            // The client reset the stream: there is nothing more to read.
            Err(e) if e.code == Code::Cancelled => return None,
            Err(e) => return Some(Err(error_of(e))),
        };
        let (_, method) = method_of(&self.gw, &self.method)?;
        Some(method.decode(message).map_err(error_of))
    }
}

struct Sink {
    frames: mpsc::Sender<Frame<Bytes>>,
    gw: Arc<Gateway>,
    method: String,
}

#[async_trait::async_trait]
impl MessageSink for Sink {
    async fn send(&mut self, message: serde_json::Value) -> Result<(), CloudError> {
        let gone = || error_of(Status::new(Code::Cancelled, "the client is gone"));
        let (_, method) = method_of(&self.gw, &self.method).ok_or_else(gone)?;
        let encoded = method.encode(message).map_err(error_of)?;
        self.frames
            .send(GrpcBody::message_frame(&encoded))
            .await
            .map_err(|_| gone())
    }
}

/// Answers at once and runs the stream in a task of its own; its status follows in the trailers.
fn streaming(gw: &Arc<Gateway>, method: String, call: StreamCall, body: Incoming) -> Reply {
    let head = &call.head;
    let encoding = match Encoding::from_header(head.header("grpc-encoding")) {
        Ok(e) => e,
        Err(status) => return failed(None, &status),
    };
    let deadline = head
        .header("grpc-timeout")
        .and_then(mcle_grpc::parse_timeout)
        .and_then(|d| tokio::time::Instant::now().checked_add(d));
    let adapter = call.adapter.clone();
    let request_id = (adapter.request_id_header(), call.request_id.clone());
    let (frames, rx) = mpsc::channel(STREAM_BUFFER);
    let mut source = Source {
        reader: MessageReader::new(body, encoding),
        gw: gw.clone(),
        method: method.clone(),
    };
    let mut sink = Sink {
        frames: frames.clone(),
        gw: gw.clone(),
        method: method.clone(),
    };
    let gw = gw.clone();
    let mut stopping = gw.stopping.subscribe();
    tokio::spawn(async move {
        let watched = frames.clone();
        let stopped = async move {
            let expired = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = watched.closed() => Ok(()),
                _ = stopping.wait_for(|s| *s) => Err(error_of(Status::new(Code::Unavailable, "MCLE is shutting down"))),
                _ = expired => Err(error_of(Status::new(Code::DeadlineExceeded, "the call's deadline passed"))),
            }
        };
        let end = crate::pipeline::stream(&gw, call, &mut source, &mut sink, stopped).await;
        let status = match end.result {
            Ok(()) => Status::new(Code::Ok, ""),
            Err(e) => {
                let rendered = adapter.render_error(&end.ctx, &end.ctx.protocol, &e);
                let envelope = match rendered.body {
                    Body::Json(v) => v,
                    _ => serde_json::Value::Null,
                };
                Status::from_error(&e, &envelope)
            }
        };
        if let Some((cloud, _)) = method_of(&gw, &method) {
            let trailers = cloud.api.status_headers(&status);
            let _ = frames.send(Frame::trailers(trailers)).await;
        }
    });
    Reply {
        reset: false,
        headers: HeaderMap::new(),
        body: GrpcBody::Stream(rx),
        request_id: Some(request_id),
    }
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
        crate::pipeline::execute_for(&gw, adapter, rest, raw, secure, peer, None).await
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
    let encode_all = |v: serde_json::Value| match v {
        // The REST form of a server-streaming method answers the messages as an array.
        serde_json::Value::Array(all) if method.is_server_streaming() => {
            all.into_iter().map(|m| method.encode(m)).collect()
        }
        v => method.encode(v).map(|m| vec![m]),
    };
    let reset = result.as_ref().is_err_and(crate::pipeline::is_reset);
    let response: Result<Vec<Vec<u8>>, Status> = match result {
        Ok(out) if out.status < 400 => match out.body {
            Body::Json(v) => encode_all(v),
            Body::Empty => encode_all(serde_json::Value::Null),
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
        Ok(messages) => Reply {
            reset: false,
            headers: HeaderMap::new(),
            body: GrpcBody::messages(&messages),
            request_id: None,
        },
        Err(status) => failed(api, &status),
    };
    reply.request_id = Some((adapter.request_id_header(), ctx.request_id));
    reply.reset = reset;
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
