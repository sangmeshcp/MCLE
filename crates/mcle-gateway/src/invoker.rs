//! The [`Invoker`]: the pipeline after detection, parsing and authentication, entered from
//! inside the emulator.

use crate::pipeline::{invoke, route, unrouted_entry, Call};
use crate::server::Gateway;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::RequestHead;
use mcle_sdk::util::percent_encode;
use mcle_sdk::{
    CallTarget, CloudAdapter, CloudError, InternalCall, Invoker, OpId, OpInput, OpOutput,
    RequestContext, RouteMatch, ServiceFacade, DEPTH_HEADER, MAX_CALL_DEPTH,
};
use std::sync::{Arc, Weak};

/// Holds the gateway weakly: the gateway owns the host that owns this.
pub(crate) struct GatewayInvoker(Weak<Gateway>);

impl GatewayInvoker {
    pub fn new(gateway: &Arc<Gateway>) -> Self {
        GatewayInvoker(Arc::downgrade(gateway))
    }
}

#[async_trait::async_trait]
impl Invoker for GatewayInvoker {
    async fn call(&self, call: InternalCall) -> Result<OpOutput, CloudError> {
        let gw = self
            .0
            .upgrade()
            .ok_or_else(|| CloudError::internal("MCLE: the gateway has stopped"))?;
        dispatch(&gw, call).await
    }
}

/// The method, path and query a client would use for an operation, from its REST route.
/// Operations named by a header or an `Action` are `POST /`.
fn wire_shape(
    svc: &dyn ServiceFacade,
    op: OpId,
    params: &[(String, String)],
) -> (String, String, Vec<(String, String)>) {
    let rest = svc.routes().routes.iter().find_map(|r| match r.matcher {
        RouteMatch::Rest {
            method,
            path,
            query,
        } if r.op == op => Some((method, path, query)),
        _ => None,
    });
    let Some((method, template, query)) = rest else {
        return ("POST".into(), "/".into(), Vec::new());
    };
    let mut path = template.to_string();
    for (name, value) in params {
        let encode = |v: &str| percent_encode(v);
        path = path.replace(&format!("{{{name}}}"), &encode(value));
        let greedy = value.split('/').map(encode).collect::<Vec<_>>().join("/");
        path = path.replace(&format!("{{{name}+}}"), &greedy);
    }
    let query = query
        .iter()
        .map(|k| (k.to_string(), String::new()))
        .collect();
    (method.into(), path, query)
}

async fn dispatch(gw: &Gateway, call: InternalCall) -> Result<OpOutput, CloudError> {
    let started = std::time::Instant::now();
    if call.depth > MAX_CALL_DEPTH {
        return Err(CloudError::invalid(format!(
            "MCLE: internal calls are nested more than {MAX_CALL_DEPTH} deep"
        ))
        .with_code("LimitExceeded"));
    }
    let adapter: Arc<dyn CloudAdapter> = gw
        .plugins
        .adapters
        .iter()
        .find(|a| a.cloud() == call.cloud)
        .cloned()
        .ok_or_else(|| {
            CloudError::new(
                ErrorKind::NotImplemented,
                format!("MCLE: the {} adapter is not enabled", call.cloud),
            )
        })?;
    let mut headers = call.headers;
    headers.retain(|(k, _)| k != DEPTH_HEADER);
    headers.push((DEPTH_HEADER.into(), call.depth.to_string()));
    let base = gw.public_base(false);
    let authority = base.split_once("://").map_or(base.as_str(), |(_, a)| a);
    if !headers.iter().any(|(k, _)| k == "host") {
        headers.push(("host".into(), authority.to_string()));
    }
    let raw = match call.raw.is_empty() && !call.body.is_null() {
        true => call.body.to_string().into(),
        false => call.raw,
    };

    let (method, path, mut query) = match &call.target {
        CallTarget::Op { .. } => (String::new(), String::new(), Vec::new()),
        CallTarget::Rest { method, path } => {
            (method.to_ascii_uppercase(), path.clone(), Vec::new())
        }
    };
    query.extend(call.query);
    let head = RequestHead {
        method,
        path,
        query: query
            .iter()
            .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
            .collect::<Vec<_>>()
            .join("&"),
        // A call that names its host is routed by it, as a client's request is.
        host: {
            let named = headers.iter().find(|(k, _)| k == "host");
            let named = named.map_or(authority, |(_, v)| v.as_str());
            named.rsplit_once(':').map_or(named, |(h, _)| h).to_string()
        },
        headers,
    };

    // What the call names, for the record of a call nothing handles.
    let (label, hint);
    let found = match &call.target {
        CallTarget::Op {
            service,
            op,
            path_params,
        } => {
            (label, hint) = (op.clone(), service.clone());
            gw.plugins
                .services
                .iter()
                .find(|s| s.manifest().cloud == call.cloud && s.manifest().name == service)
                .and_then(|s| {
                    let i = s.ops().iter().position(|m| m.name == op)?;
                    let id = OpId(u16::try_from(i).ok()?);
                    Some((s.clone(), id, path_params.clone(), None))
                })
        }
        CallTarget::Rest { method, path } => {
            let head = adapter.normalize_head(head.clone());
            let routed = route(gw, &*adapter, &head, &call.body, &query)
                .map_err(|m| CloudError::new(ErrorKind::NotImplemented, m))?;
            label = format!("{method} {path}");
            hint = routed
                .hint
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| "<unknown>".into());
            routed
                .best
                .map(|(s, hit)| (s, hit.op, hit.params, Some(head)))
        }
    };
    let ctx = |service: &str, op: &str, scope, protocol: String, api_version| RequestContext {
        request_id: gw.host.ids.uuid().to_string(),
        sandbox: call.sandbox.clone(),
        cloud: call.cloud.clone(),
        service: service.to_string(),
        op: op.to_string(),
        principal: call.principal.clone(),
        scope,
        public_base_url: base.clone(),
        protocol,
        api_version,
    };
    let via = Some(call.origin.to_string());

    let Some((svc, op, path_params, routed_head)) = found else {
        let err = CloudError::new(
            ErrorKind::NotImplemented,
            format!("MCLE: no service in this build handles {label} (service={hint}); fidelity L0"),
        );
        let ctx = ctx(&hint, &label, call.scope.clone(), String::new(), None);
        let mut entry = unrouted_entry(&ctx, hint, label, err.http_status);
        entry.via = via;
        gw.record(entry, &call.principal.id, None, started);
        return Err(err);
    };
    let rest = routed_head.is_some();
    let head = match routed_head {
        Some(h) => h,
        None => {
            let (method, path, route_query) = wire_shape(&*svc, op, &path_params);
            query.splice(0..0, route_query);
            RequestHead {
                method,
                path,
                ..head
            }
        }
    };
    let input = OpInput {
        method: head.method.clone(),
        path: head.path.clone(),
        query,
        path_params,
        headers: head.headers.clone(),
        body: call.body.clone(),
        raw,
    };
    let manifest = svc.manifest();
    let scope = match rest {
        true => adapter.scope(&head, &call.principal, &input),
        false => call.scope.clone(),
    };
    let ctx = ctx(
        manifest.name,
        svc.op_meta(op).name,
        scope,
        adapter.request_protocol(&head, manifest.protocol),
        adapter.api_version(&head),
    );
    invoke(
        gw,
        Call {
            ctx: &ctx,
            service: &svc,
            op,
            input,
            source_ip: "127.0.0.1".into(),
            via,
            upgrade: None,
        },
        started,
    )
    .await
}
