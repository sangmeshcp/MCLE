use crate::permissions;
use crate::server::Gateway;
use bytes::Bytes;
use http::request::Parts;
use http::{HeaderValue, Response, StatusCode};
use http_body_util::Full;
use mcle_core::coverage::CoverageEntry;
use mcle_core::faults::FaultKey;
use mcle_core::sandbox::ACCESS_KEY_PREFIX;
use mcle_sdk::io::RequestHead;
use mcle_sdk::util::parse_query;
use mcle_sdk::{
    AuthzRequest, Body, Check, CloudAdapter, CloudError, FidelityLevel, MessageSink, MessageSource,
    OpInput, OpMeta, OpOutput, Plane, RequestContext, ResourceExtractor, SandboxId, Scope,
    ServiceFacade, Upgrade, DEPTH_HEADER,
};
use std::sync::Arc;

pub(crate) fn head_from_parts(parts: &Parts) -> RequestHead {
    let mut headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_ascii_lowercase(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    // HTTP/2 carries the host as `:authority`; services see it as `host` either way.
    if let Some(authority) = parts.uri.authority() {
        if !headers.iter().any(|(k, _)| k == "host") {
            headers.push(("host".into(), authority.as_str().to_string()));
        }
    }
    let host = parts
        .uri
        .host()
        .map(str::to_string)
        .or_else(|| {
            headers
                .iter()
                .find(|(k, _)| k == "host")
                .map(|(_, v)| v.clone())
        })
        .unwrap_or_default();
    let host = strip_port(&host);
    RequestHead {
        method: parts.method.as_str().to_ascii_uppercase(),
        path: parts.uri.path().to_string(),
        query: parts.uri.query().unwrap_or("").to_string(),
        host,
        headers,
    }
}

fn strip_port(host: &str) -> String {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("").to_string();
    }
    match host.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => h.to_string(),
        _ => host.to_string(),
    }
}

pub(crate) fn to_response(
    out: OpOutput,
    request_id_header: &str,
    request_id: &str,
) -> Response<Full<Bytes>> {
    let mut b = Response::builder()
        .status(StatusCode::from_u16(out.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    let has_ct = out
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    for (k, v) in &out.headers {
        if let Ok(v) = HeaderValue::from_str(v) {
            b = b.header(k.as_str(), v);
        }
    }
    if !request_id_header.is_empty()
        && !out
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(request_id_header))
    {
        b = b.header(request_id_header, request_id);
    }
    let body = match out.body {
        Body::Empty => Bytes::new(),
        Body::Json(v) => {
            if !has_ct {
                b = b.header("content-type", "application/json");
            }
            Bytes::from(v.to_string())
        }
        Body::Text { content_type, data } => {
            if !has_ct {
                b = b.header("content-type", content_type);
            }
            Bytes::from(data)
        }
        Body::Bytes { content_type, data } => {
            if !has_ct {
                b = b.header("content-type", content_type);
            }
            data
        }
    };
    b.body(Full::new(body))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn resource_of(meta: &OpMeta, input: &OpInput, scope: &Scope) -> Option<String> {
    match meta.resource {
        ResourceExtractor::Scope => Some(scope.to_string()),
        ResourceExtractor::PathParam(p) => input.param(p).map(str::to_string),
        ResourceExtractor::QueryParam(p) => input.query(p).map(str::to_string),
        ResourceExtractor::BodyField(p) => input.body_str(p).map(str::to_string),
        ResourceExtractor::Template(t) => {
            let mut out = String::new();
            let mut rest = t;
            while let Some(open) = rest.find('{') {
                out.push_str(&rest[..open]);
                let close = rest[open..].find('}')? + open;
                let key = &rest[open + 1..close];
                let val = match (key, scope) {
                    ("region", Scope::Aws { region, .. }) => Some(region.clone()),
                    ("account", Scope::Aws { account, .. }) => Some(account.clone()),
                    ("project", Scope::Gcp { project, .. }) => Some(project.clone()),
                    ("subscription", Scope::Azure { subscription, .. }) => {
                        Some(subscription.to_string())
                    }
                    ("host", _) => input
                        .header("host")
                        .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase()),
                    _ => input.lookup(key),
                };
                out.push_str(&val.unwrap_or_else(|| "*".into()));
                rest = &rest[close + 1..];
            }
            out.push_str(rest);
            Some(out)
        }
    }
}

/// The caller's address: the first `X-Forwarded-For` hop, else the TCP peer.
pub(crate) fn source_ip(head: &RequestHead, peer: std::net::IpAddr) -> String {
    head.header("x-forwarded-for")
        .and_then(|v| v.split(',').next())
        .map(|v| v.trim().to_string())
        .filter(|v| v.parse::<std::net::IpAddr>().is_ok())
        .unwrap_or_else(|| peer.to_string())
}

pub(crate) fn resolve_sandbox(
    gw: &Gateway,
    head: &RequestHead,
    access_key: Option<&str>,
) -> SandboxId {
    if let Some(h) = head.header("x-mcle-sandbox") {
        return SandboxId(h.to_string());
    }
    if let Some(k) = access_key.filter(|k| k.starts_with(ACCESS_KEY_PREFIX)) {
        if let Some(sb) = gw.sandboxes.by_access_key(k) {
            return sb;
        }
    }
    SandboxId::default()
}

/// A request's outcome before the cloud adapter renders it for a transport.
pub(crate) enum Executed {
    /// No adapter or service claims the request, so there is no cloud to render for.
    Unclaimed(String),
    Done(Box<Done>),
}

pub(crate) struct Done {
    pub adapter: Arc<dyn CloudAdapter>,
    pub ctx: RequestContext,
    pub result: Result<OpOutput, CloudError>,
}

/// A routed operation: what any caller of a service needs to supply, whether the call came
/// over the network or from inside the emulator.
pub(crate) struct Call<'a> {
    pub ctx: &'a RequestContext,
    pub service: &'a Arc<dyn ServiceFacade>,
    pub op: mcle_sdk::OpId,
    pub input: OpInput,
    pub source_ip: String,
    /// Set for internal calls, see [`CoverageEntry::via`].
    pub via: Option<String>,
    /// Where an accepted upgrade goes, when the request asks for one.
    pub upgrade: Option<&'a mut Option<Upgrade>>,
}

pub(crate) async fn handle(
    gw: &Arc<Gateway>,
    head: RequestHead,
    raw: Bytes,
    secure: bool,
    peer: std::net::IpAddr,
) -> Response<Full<Bytes>> {
    match execute(gw, head, raw, secure, peer, None).await {
        Executed::Unclaimed(message) => crate::internal::plain(404, &message),
        Executed::Done(done) => render(*done),
    }
}

/// The adapter's HTTP response for a finished request.
pub(crate) fn render(done: Done) -> Response<Full<Bytes>> {
    let Done {
        adapter,
        ctx,
        result,
    } = done;
    let reset = result.as_ref().is_err_and(is_reset);
    let out = match result {
        Ok(o) => adapter.render_output(&ctx, &ctx.protocol, o),
        Err(e) => adapter.render_error(&ctx, &ctx.protocol, &e),
    };
    let mut response = to_response(out, adapter.request_id_header(), &ctx.request_id);
    if reset {
        response.extensions_mut().insert(ResetConnection);
    }
    response
}

pub(crate) struct Routed {
    pub best: Option<(Arc<dyn ServiceFacade>, mcle_sdk::route::RouteHit)>,
    pub label: Option<String>,
    pub hint: Option<String>,
}

/// The service and operation a request addresses. `Err` names a pinned service nothing
/// installed answers to.
pub(crate) fn route(
    gw: &Gateway,
    adapter: &dyn CloudAdapter,
    head: &RequestHead,
    body: &serde_json::Value,
    query: &[(String, String)],
) -> Result<Routed, String> {
    let mut rreq = adapter.route_request(head, body);
    rreq.query_keys
        .extend(query.iter().map(|(k, _)| k.as_str()));
    let mut best: Option<(Arc<dyn ServiceFacade>, mcle_sdk::route::RouteHit)> = None;
    let cloud_services: Vec<_> = gw
        .plugins
        .services
        .iter()
        .filter(|s| s.manifest().cloud == adapter.cloud())
        .collect();
    let pinned = head.header("x-mcle-pinned-service");
    if let Some(p) = pinned {
        if !cloud_services
            .iter()
            .any(|s| s.manifest().signing_name.eq_ignore_ascii_case(p))
        {
            return Err(format!("MCLE: no service \"{p}\" is installed"));
        }
    }
    // A hint no installed service answers to leaves nothing to route: a neighbour must
    // not answer for it (RFC 0006).
    let hinted = pinned.or(rreq.service_hint);
    for svc in cloud_services
        .into_iter()
        .filter(|s| hinted.is_none_or(|h| s.manifest().signing_name.eq_ignore_ascii_case(h)))
    {
        if let Some(hit) = svc.routes().find(&rreq) {
            if best.as_ref().is_none_or(|(_, b)| hit.score > b.score) {
                best = Some((svc.clone(), hit));
            }
        }
    }
    Ok(Routed {
        best,
        label: rreq.target.or(rreq.action).map(str::to_string),
        hint: rreq.service_hint.map(str::to_string),
    })
}

/// The coverage entry for a call no installed service handles.
pub(crate) fn unrouted_entry(
    ctx: &RequestContext,
    service: String,
    op: String,
    status: u16,
) -> CoverageEntry {
    CoverageEntry {
        request_id: ctx.request_id.clone(),
        sandbox: ctx.sandbox.0.clone(),
        cloud: ctx.cloud.to_string(),
        service,
        op,
        level: FidelityLevel::L0,
        plane: Plane::Data,
        outcome: "NotImplemented".into(),
        status,
        iam: "n/a".into(),
        fault: None,
        via: None,
    }
}

/// Detects the cloud, authenticates and routes a request, then [`invoke`]s it.
pub(crate) async fn execute(
    gw: &Arc<Gateway>,
    head: RequestHead,
    raw: Bytes,
    secure: bool,
    peer: std::net::IpAddr,
    upgrade: Option<&mut Option<Upgrade>>,
) -> Executed {
    match crate::detect::detect(&gw.plugins.adapters, &head) {
        Some(adapter) => execute_for(gw, adapter, head, raw, secure, peer, upgrade).await,
        None => Executed::Unclaimed("MCLE: no enabled cloud adapter matches this request".into()),
    }
}

/// [`execute`] for a request whose cloud is already known.
pub(crate) async fn execute_for(
    gw: &Arc<Gateway>,
    adapter: Arc<dyn CloudAdapter>,
    head: RequestHead,
    raw: Bytes,
    secure: bool,
    peer: std::net::IpAddr,
    upgrade: Option<&mut Option<Upgrade>>,
) -> Executed {
    let started = std::time::Instant::now();
    let request_id = gw.host.ids.uuid().to_string();
    let mut head = head;
    head.headers
        .retain(|(k, _)| k != "x-mcle-pinned-service" && k != DEPTH_HEADER);
    let head = adapter.normalize_head(head);
    let principal = adapter.principal(&head);
    let mut sandbox = resolve_sandbox(gw, &head, principal.access_key.as_deref());
    let parsed = adapter.parse_body(&head, &raw);
    if principal.access_key.is_none() && head.header("x-mcle-sandbox").is_none() {
        let body = parsed.as_ref().ok().unwrap_or(&serde_json::Value::Null);
        if let Some(hinted) = adapter.sandbox_hint(&head, body) {
            // A hint may name the sandbox by its access key.
            sandbox = if hinted.0.starts_with(ACCESS_KEY_PREFIX) {
                gw.sandboxes.by_access_key(&hinted.0).unwrap_or(sandbox)
            } else {
                hinted
            };
        }
    }
    let api_version = adapter.api_version(&head);
    let base_ctx = |service: &str, op: &str, scope: Scope, protocol: &str| RequestContext {
        request_id: request_id.clone(),
        sandbox: sandbox.clone(),
        cloud: adapter.cloud(),
        service: service.to_string(),
        op: op.to_string(),
        principal: principal.clone(),
        scope,
        public_base_url: gw.public_base(secure),
        protocol: protocol.to_string(),
        api_version: api_version.clone(),
    };
    let done = |ctx, result| {
        Executed::Done(Box::new(Done {
            adapter: adapter.clone(),
            ctx,
            result,
        }))
    };
    let body = match parsed {
        Ok(b) => b,
        Err(e) => return done(base_ctx("", "", fallback_scope(&*adapter), ""), Err(e)),
    };
    let query = parse_query(&head.query);
    let Routed { best, label, hint } = match route(gw, &*adapter, &head, &body, &query) {
        Ok(r) => r,
        Err(unclaimed) => return Executed::Unclaimed(unclaimed),
    };
    let route_label = label;
    let input_base = OpInput {
        method: head.method.clone(),
        path: head.path.clone(),
        query,
        path_params: Vec::new(),
        headers: head.headers.clone(),
        body,
        raw,
    };
    let Some((svc, hit)) = best else {
        let scope = adapter.scope(&head, &principal, &input_base);
        let op_name = route_label.clone().unwrap_or_else(|| "<unknown>".into());
        let service = hint
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "<unknown>".into());
        let protocol = adapter.request_protocol(&head, "");
        let ctx = base_ctx(&service, &op_name, scope, &protocol);
        let err = CloudError::new(
            mcle_sdk::error::ErrorKind::NotImplemented,
            format!(
                "MCLE: no service in this build handles {} {} (service={service}, target={:?}); fidelity L0",
                head.method, head.path, route_label
            ),
        );
        let entry = unrouted_entry(&ctx, service, op_name, err.http_status);
        gw.record(entry, &principal.id, None, started);
        return done(ctx, Err(err));
    };
    let meta = svc.op_meta(hit.op);
    let manifest = svc.manifest();
    let protocol = adapter.request_protocol(&head, manifest.protocol);
    let input = OpInput {
        path_params: hit.params,
        ..input_base
    };
    let scope = adapter.scope(&head, &principal, &input);
    let ctx = base_ctx(manifest.name, meta.name, scope, &protocol);
    let call = Call {
        ctx: &ctx,
        service: &svc,
        op: hit.op,
        input,
        source_ip: source_ip(&head, peer),
        via: None,
        upgrade,
    };
    let result = invoke(gw, call, started).await;
    done(ctx, result)
}

/// IAM, faults, layers, dispatch, coverage and the request log for one routed operation.
pub(crate) async fn invoke(
    gw: &Gateway,
    call: Call<'_>,
    started: std::time::Instant,
) -> Result<OpOutput, CloudError> {
    let Call {
        ctx,
        service,
        op,
        input,
        source_ip,
        via,
        upgrade,
    } = call;
    let mut input = input;
    let meta = service.op_meta(op);
    let resource = resource_of(meta, &input, &ctx.scope);
    tracing::debug!(cloud = %ctx.cloud, service = %ctx.service, op = meta.name, sandbox = %ctx.sandbox, "dispatch");

    let (iam, denied) = authorize(gw, ctx, meta, &input, resource.as_deref(), &source_ip);
    let mut fault_label = None;
    let mut injected_error = false;
    let result = match denied {
        Some(e) => Err(e),
        None => {
            let mut injected = None;
            let mut lro_error = None;
            if let Some(f) = check_fault(gw, ctx, meta, resource.as_deref()) {
                fault_label = Some(f.label.clone());
                if f.latency_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(f.latency_ms)).await;
                }
                injected = f.error;
                if f.reset {
                    injected = Some(reset_error());
                }
                if let Some(t) = &f.truncate_page {
                    truncate_page(&mut input, t);
                }
                lro_error = f.lro_error;
            }
            injected_error = injected.is_some();
            match injected {
                Some(e) => Err(e),
                None => {
                    let run =
                        run_layers_and_dispatch(gw, ctx, meta, &**service, op, input, upgrade);
                    match lro_error {
                        Some(e) => {
                            let (result, used) = mcle_core::lro::failing(e, run).await;
                            if !used && result.is_ok() {
                                tracing::warn!(
                                    op = meta.name,
                                    "lro_error: the call started no long-running operation"
                                );
                            }
                            result
                        }
                        None => run.await,
                    }
                }
            }
        }
    };
    let stubbed = result
        .as_ref()
        .is_ok_and(|o| o.headers.iter().any(|(k, _)| k == STUB_HEADER));
    record(
        gw,
        Recorded {
            ctx,
            meta,
            resource: resource.as_deref(),
            iam,
            fault: fault_label,
            injected_error,
            stubbed,
            via,
        },
        match &result {
            Ok(o) => Ok(o.status),
            Err(e) => Err(e),
        },
        started,
    );
    result
}

/// The IAM decision for one operation on one resource: the coverage label, and the error to
/// answer with when the call is blocked.
pub(crate) fn authorize(
    gw: &Gateway,
    ctx: &RequestContext,
    meta: &'static OpMeta,
    input: &OpInput,
    resource: Option<&str>,
    source_ip: &str,
) -> (String, Option<CloudError>) {
    if meta.iam_action.0.is_empty() || meta.iam_action.0.starts_with("none:") {
        return ("n/a".into(), None);
    }
    let owner = input.header(crate::OWNER_HEADER);
    if owner.is_some() && owner == gw.owner_key.get().map(String::as_str) {
        return ("off".into(), None);
    }
    let request = |action: &str, resource: Option<String>, extra: &[(&str, &str)]| {
        let mut context: std::collections::BTreeMap<String, String> = [
            ("mcle:sandbox".to_string(), ctx.sandbox.0.clone()),
            ("mcle:service".to_string(), ctx.service.clone()),
            ("mcle:source-ip".to_string(), source_ip.to_string()),
        ]
        .into_iter()
        .collect();
        context.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        AuthzRequest {
            cloud: ctx.cloud.clone(),
            principal: ctx.principal.clone(),
            action: action.to_string(),
            resource,
            scope: ctx.scope.clone(),
            context,
        }
    };
    let own = || {
        request(
            meta.iam_action.0,
            resource.map(str::to_string),
            Default::default(),
        )
    };
    let (outcome, refused) = if meta.permissions.is_empty() {
        let own = own();
        (gw.iam.authorize(&ctx.request_id, own.clone()), own)
    } else {
        match permissions::needed(meta.permissions, input, &ctx.scope) {
            Ok(needed) => {
                let mut requests: Vec<AuthzRequest> = needed
                    .iter()
                    .map(|n| {
                        let p = n.permission;
                        let context: Vec<(&str, &str)> =
                            n.context.iter().map(|(k, v)| (*k, v.as_str())).collect();
                        let mut r = request(p.action.0, n.resource.clone(), &context);
                        if p.check == Check::DenyOnly {
                            r.context.insert("mcle:deny-only".into(), "true".into());
                        }
                        r
                    })
                    .collect();
                // Checks that only a deny can fail prove nothing by themselves.
                if needed.iter().all(|n| n.permission.check == Check::DenyOnly) {
                    requests.insert(0, own());
                }
                let (outcome, at) = gw.iam.authorize_all(&ctx.request_id, requests.clone());
                (outcome, requests.swap_remove(at))
            }
            Err(permissions::TooMany) => {
                let own = own();
                let reason = format!(
                    "the request names more than {} resources",
                    permissions::MAX_RESOURCES
                );
                (gw.iam.refuse(&ctx.request_id, own.clone(), reason), own)
            }
        }
    };
    if !outcome.blocked {
        return (outcome.label, None);
    }
    let reason = match &outcome.decision {
        mcle_sdk::Decision::Deny { reason, .. } => reason.clone(),
        _ => String::new(),
    };
    let (action, resource) = (&refused.action, refused.resource.as_deref().unwrap_or("*"));
    let error = CloudError::access_denied(format!(
        "User: {} is not authorized to perform: {action} on resource: {resource}",
        ctx.principal.id,
    ))
    .with_details(serde_json::json!({"iamDenied": {
        "principal": ctx.principal.id,
        "action": action,
        "resource": resource,
        "reason": reason,
        "requestId": ctx.request_id,
    }}));
    (outcome.label, Some(error))
}

/// The declared checks of a request, to hold a stream to what it opened with.
fn checks_of(
    meta: &'static OpMeta,
    input: &OpInput,
    scope: &Scope,
) -> Option<Vec<permissions::Needed>> {
    permissions::needed(meta.permissions, input, scope).ok()
}

/// The detail that marks an error as "drop the connection" for the listener.
const RESET: &str = "mcleReset";

/// On a response the listener must not send.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResetConnection;

pub(crate) fn is_reset(e: &CloudError) -> bool {
    e.details.get(RESET).is_some()
}

fn reset_error() -> CloudError {
    CloudError::new(
        mcle_sdk::error::ErrorKind::Internal,
        "MCLE injected connection reset",
    )
    .with_code("ConnectionReset")
    .with_details(serde_json::json!({ RESET: true }))
}

fn truncate_page(input: &mut OpInput, t: &mcle_core::faults::TruncatePage) {
    let asked = |v: &str| v.parse::<u32>().ok().filter(|n| *n <= t.size);
    match input.query.iter_mut().find(|(k, _)| *k == t.param) {
        Some((_, v)) if asked(v).is_some() => {}
        Some((_, v)) => *v = t.size.to_string(),
        None => input.query.push((t.param.clone(), t.size.to_string())),
    }
    let form = input
        .header("content-type")
        .is_some_and(|c| c.starts_with("application/x-www-form-urlencoded"));
    if let Some(body) = input.body.as_object_mut() {
        let smaller = body.get(&t.param).is_some_and(|v| {
            v.as_u64().is_some_and(|n| n <= u64::from(t.size))
                || v.as_str().and_then(asked).is_some()
        });
        if !smaller {
            let size = match form {
                true => t.size.to_string().into(),
                false => t.size.into(),
            };
            body.insert(t.param.clone(), size);
        }
    }
}

pub(crate) fn check_fault(
    gw: &Gateway,
    ctx: &RequestContext,
    meta: &'static OpMeta,
    resource: Option<&str>,
) -> Option<mcle_core::faults::FaultAction> {
    gw.faults.check(FaultKey {
        cloud: ctx.cloud.as_str(),
        service: &ctx.service,
        op: meta.name,
        resource: resource.unwrap_or(""),
        principal: &ctx.principal.id,
    })
}

pub(crate) struct Recorded<'a> {
    pub ctx: &'a RequestContext,
    pub meta: &'static OpMeta,
    pub resource: Option<&'a str>,
    pub iam: String,
    pub fault: Option<String>,
    pub injected_error: bool,
    pub stubbed: bool,
    pub via: Option<String>,
}

/// A facade sets this on an answer that MCLE made up, such as a model reply (RFC 0014).
const STUB_HEADER: &str = "x-mcle-stub";

/// Adds one call to coverage and the request log. `result` is the success status or the error.
pub(crate) fn record(
    gw: &Gateway,
    r: Recorded<'_>,
    result: Result<u16, &CloudError>,
    started: std::time::Instant,
) {
    let (status, outcome_label) = match result {
        Ok(status) if r.stubbed => (status, "ok (stub)".to_string()),
        Ok(status) => (status, "ok".to_string()),
        Err(e) => (
            e.http_status,
            if e.code.is_empty() {
                format!("{:?}", e.kind)
            } else {
                e.code.clone()
            },
        ),
    };
    // A call that was refused as not implemented is a gap even on an L1 or L2 operation;
    // an injected fault of the same kind is not.
    let unimplemented = !r.injected_error
        && matches!(result, Err(e) if e.kind == mcle_sdk::error::ErrorKind::NotImplemented);
    let entry = CoverageEntry {
        request_id: r.ctx.request_id.clone(),
        sandbox: r.ctx.sandbox.0.clone(),
        cloud: r.ctx.cloud.to_string(),
        service: r.ctx.service.clone(),
        op: r.meta.name.to_string(),
        level: if unimplemented {
            FidelityLevel::L0
        } else {
            r.meta.level
        },
        plane: r.meta.plane,
        outcome: outcome_label,
        status,
        iam: r.iam,
        fault: r.fault,
        via: r.via,
    };
    let logged = r
        .resource
        .filter(|_| !crate::requests::extracts_secret(&r.meta.resource));
    gw.record(entry, &r.ctx.principal.id, logged, started);
}

/// A stream about to open: its context still to be built from the first message.
pub(crate) struct StreamCall {
    pub adapter: Arc<dyn CloudAdapter>,
    pub service: Arc<dyn ServiceFacade>,
    pub op: mcle_sdk::OpId,
    /// Metadata of the call.
    pub head: RequestHead,
    pub request_id: String,
    pub secure: bool,
    pub peer: std::net::IpAddr,
}

/// Outbound messages pass the fault rules before they reach the wire.
struct FaultedSink<'a> {
    gw: &'a Gateway,
    ctx: &'a RequestContext,
    meta: &'static OpMeta,
    resource: Option<&'a str>,
    inner: &'a mut dyn MessageSink,
    fault: &'a mut Option<String>,
    injected_error: &'a mut bool,
}

#[async_trait::async_trait]
impl MessageSink for FaultedSink<'_> {
    async fn send(&mut self, message: serde_json::Value) -> Result<(), CloudError> {
        if let Some(f) = check_fault(self.gw, self.ctx, self.meta, self.resource) {
            *self.fault = Some(f.label.clone());
            if f.latency_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(f.latency_ms)).await;
            }
            if let Some(e) = f.error {
                *self.injected_error = true;
                return Err(e);
            }
        }
        self.inner.send(message).await
    }
}

/// Messages that must keep naming what the stream was authorized for.
struct PinnedSource<'a> {
    meta: &'static OpMeta,
    scope: &'a Scope,
    resource: Option<&'a str>,
    headers: &'a [(String, String)],
    /// The declared checks the opening message passed.
    checked: Option<Vec<permissions::Needed>>,
    first: Option<serde_json::Value>,
    inner: &'a mut dyn MessageSource,
}

fn message_resource(meta: &OpMeta, body: &serde_json::Value, scope: &Scope) -> Option<String> {
    let input = OpInput {
        body: body.clone(),
        ..OpInput::default()
    };
    resource_of(meta, &input, scope).filter(|r| !r.is_empty())
}

#[async_trait::async_trait]
impl MessageSource for PinnedSource<'_> {
    async fn recv(&mut self) -> Option<Result<serde_json::Value, CloudError>> {
        if let Some(first) = self.first.take() {
            return Some(Ok(first));
        }
        let message = match self.inner.recv().await? {
            Ok(m) => m,
            Err(e) => return Some(Err(e)),
        };
        if let Some(checked) = &self.checked {
            let input = OpInput {
                body: message.clone(),
                headers: self.headers.to_vec(),
                ..OpInput::default()
            };
            let new = checks_of(self.meta, &input, self.scope)
                .is_none_or(|needed| needed.iter().any(|n| !checked.contains(n)));
            if new {
                return Some(Err(CloudError::invalid(
                    "a stream cannot come to need another permission",
                )));
            }
        }
        match message_resource(self.meta, &message, self.scope) {
            Some(named) if self.resource.is_some_and(|r| r != named) => {
                Some(Err(CloudError::invalid(format!(
                    "a stream cannot move to another resource ({named})"
                ))))
            }
            _ => Some(Ok(message)),
        }
    }
}

/// How a stream ended, for the adapter to render.
pub(crate) struct StreamEnd {
    pub ctx: RequestContext,
    pub result: Result<(), CloudError>,
}

/// The `iam_action` of a stream op that judges nothing itself, because its facade makes each
/// call through the `Invoker`, which applies IAM, faults, layers, coverage and the log. Its
/// `ctx.op` is the gRPC method, so that one op can stand for several of them.
const DELEGATED: &str = "none:delegated";

/// A delegating stream records only what no inner call can: that it is not implemented.
async fn delegate(
    gw: &Gateway,
    mut ctx: RequestContext,
    service: &Arc<dyn ServiceFacade>,
    op: mcle_sdk::OpId,
    method: &str,
    (input, output): (&mut dyn MessageSource, &mut dyn MessageSink),
    stopped: impl std::future::Future<Output = Result<(), CloudError>> + Send,
) -> StreamEnd {
    let started = std::time::Instant::now();
    ctx.op = method.to_string();
    let result = tokio::select! {
        r = service.dispatch_stream(&ctx, op, input, output) => r,
        r = stopped => r,
    };
    if let Err(e) = &result {
        if e.kind == mcle_sdk::error::ErrorKind::NotImplemented {
            let (grpc_service, name) = method.rsplit_once('/').unwrap_or(("<unknown>", method));
            let entry = unrouted_entry(&ctx, grpc_service.into(), name.into(), e.http_status);
            gw.record(entry, &ctx.principal.id, None, started);
        }
    }
    StreamEnd { ctx, result }
}

/// IAM, faults, layers, dispatch, coverage and the request log for one stream. `stopped`
/// resolves when the stream has to end from outside: `Ok` if the client went away.
pub(crate) async fn stream(
    gw: &Gateway,
    call: StreamCall,
    input: &mut dyn MessageSource,
    output: &mut dyn MessageSink,
    stopped: impl std::future::Future<Output = Result<(), CloudError>> + Send,
) -> StreamEnd {
    let started = std::time::Instant::now();
    let StreamCall {
        adapter,
        service,
        op,
        mut head,
        request_id,
        secure,
        peer,
    } = call;
    head.headers.retain(|(k, _)| k != DEPTH_HEADER);
    let meta = service.op_meta(op);
    let principal = adapter.principal(&head);
    let sandbox = resolve_sandbox(gw, &head, principal.access_key.as_deref());
    let mut ctx = RequestContext {
        request_id,
        sandbox,
        cloud: adapter.cloud(),
        service: service.manifest().name.to_string(),
        op: meta.name.to_string(),
        principal,
        scope: fallback_scope(&*adapter),
        public_base_url: gw.public_base(secure),
        protocol: "grpc".into(),
        api_version: None,
    };
    let mut stopped = std::pin::pin!(stopped);
    if meta.iam_action.0 == DELEGATED {
        let method = head.path.trim_start_matches('/');
        return delegate(gw, ctx, &service, op, method, (input, output), stopped).await;
    }
    let first = tokio::select! {
        m = input.recv() => m,
        r = &mut stopped => r.err().map(Err),
    };
    let first = match first {
        Some(Ok(m)) => m,
        // A stream that closes without naming a resource did nothing to record.
        None => {
            return StreamEnd {
                ctx,
                result: Ok(()),
            }
        }
        Some(Err(e)) => {
            return StreamEnd {
                ctx,
                result: Err(e),
            }
        }
    };
    let body = OpInput {
        body: first.clone(),
        headers: head.headers.clone(),
        ..OpInput::default()
    };
    // Scope is read from the resource's name, as a REST path would carry it.
    head.path = format!(
        "/{}",
        message_resource(meta, &first, &ctx.scope).unwrap_or_default()
    );
    ctx.scope = adapter.scope(&head, &ctx.principal, &body);
    let resource = message_resource(meta, &first, &ctx.scope);
    let ip = source_ip(&head, peer);
    let opening = OpInput {
        path_params: Vec::new(),
        ..body.clone()
    };
    let (iam, denied) = authorize(gw, &ctx, meta, &opening, resource.as_deref(), &ip);
    let mut fault = None;
    let mut injected_error = false;
    let result = 'run: {
        if let Some(e) = denied {
            break 'run Err(e);
        }
        if let Some(f) = check_fault(gw, &ctx, meta, resource.as_deref()) {
            fault = Some(f.label.clone());
            if f.latency_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(f.latency_ms)).await;
            }
            if let Some(e) = f.error {
                injected_error = true;
                break 'run Err(e);
            }
        }
        for l in &gw.plugins.layers {
            if let Err(e) = l.before(&ctx, meta, &body).await {
                break 'run Err(e);
            }
        }
        let scope = ctx.scope.clone();
        let mut source = PinnedSource {
            meta,
            scope: &scope,
            resource: resource.as_deref(),
            headers: &opening.headers,
            checked: match meta.permissions.is_empty() {
                true => None,
                false => checks_of(meta, &opening, &scope),
            },
            first: Some(first),
            inner: input,
        };
        let mut sink = FaultedSink {
            gw,
            ctx: &ctx,
            meta,
            resource: resource.as_deref(),
            inner: output,
            fault: &mut fault,
            injected_error: &mut injected_error,
        };
        let r = tokio::select! {
            r = service.dispatch_stream(&ctx, op, &mut source, &mut sink) => r,
            r = &mut stopped => r,
        };
        let after = r.clone().map(|()| OpOutput::empty(200));
        for l in &gw.plugins.layers {
            l.after(&ctx, meta, &after).await;
        }
        r
    };
    record(
        gw,
        Recorded {
            ctx: &ctx,
            meta,
            resource: resource.as_deref(),
            iam,
            fault,
            injected_error,
            stubbed: false,
            via: None,
        },
        result.as_ref().map(|()| 200),
        started,
    );
    StreamEnd { ctx, result }
}

async fn run_layers_and_dispatch(
    gw: &Gateway,
    ctx: &RequestContext,
    meta: &'static OpMeta,
    svc: &dyn ServiceFacade,
    op: mcle_sdk::OpId,
    input: OpInput,
    upgrade: Option<&mut Option<Upgrade>>,
) -> Result<OpOutput, CloudError> {
    for l in &gw.plugins.layers {
        l.before(ctx, meta, &input).await?;
    }
    let r = match upgrade {
        None => svc.dispatch(ctx, op, input).await,
        Some(accepted) => match crate::upgrade::check_handshake(&input.headers) {
            Ok(()) => svc.upgrade(ctx, op, input).await.map(|u| {
                *accepted = Some(u);
                OpOutput::empty(101)
            }),
            Err(e) => Err(e),
        },
    };
    for l in &gw.plugins.layers {
        l.after(ctx, meta, &r).await;
    }
    r
}

pub(crate) fn fallback_scope(adapter: &dyn CloudAdapter) -> Scope {
    Scope::Ext {
        cloud: adapter.cloud(),
        parts: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authority_becomes_host_header() {
        let (parts, _) = http::Request::builder()
            .version(http::Version::HTTP_2)
            .uri("https://kv1.vault.azure.net/secrets/a")
            .body(())
            .unwrap_or_default()
            .into_parts();
        let head = head_from_parts(&parts);
        assert_eq!(head.header("host"), Some("kv1.vault.azure.net"));
        assert_eq!(head.host, "kv1.vault.azure.net");
    }
}
