//! Internal calls (RFC 0012) go through the same checks and records as client requests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use bytes::Bytes;
use mcle_core::coverage::CoverageEntry;
use mcle_core::faults::{FaultError, FaultRule};
use mcle_core::CoreOptions;
use mcle_gateway::{Gateway, GatewayConfig, Plugins};
use mcle_sdk::io::RequestHead;
use mcle_sdk::traits::DetectionRule;
use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CallTarget, CloudAdapter, CloudError, CloudId, Decision,
    FidelityLevel, Host, IamAction, IamMode, Idempotency, InternalCall, LroBehavior, OpId, OpInput,
    OpMeta, OpOutput, Plane, PolicySet, Principal, RequestContext, ResourceExtractor, ResourceId,
    Route, RouteMatch, RouteTable, SandboxId, Scope, ServiceFacade, ServiceManifest, Tier,
    DEPTH_HEADER,
};
use serde_json::{json, Value};
use std::sync::Arc;

const CLOUD: CloudId = CloudId::AWS;

struct Adapter;

impl CloudAdapter for Adapter {
    fn cloud(&self) -> CloudId {
        CLOUD
    }
    fn detection_rules(&self) -> &'static [DetectionRule] {
        &[]
    }
    fn is_fallback(&self) -> bool {
        true
    }
    fn principal(&self, _: &RequestHead) -> Principal {
        Principal::anonymous()
    }
    fn scope(&self, _: &RequestHead, _: &Principal, input: &OpInput) -> Scope {
        Scope::Ext {
            cloud: CLOUD,
            parts: vec![input.param("name").unwrap_or("none").to_string()],
        }
    }
    fn request_id_header(&self) -> &'static str {
        "x-request-id"
    }
    fn render_error(&self, _: &RequestContext, _: &str, e: &CloudError) -> OpOutput {
        OpOutput::json_status(e.http_status, json!({"message": e.message}))
    }
    fn env(&self, _: &str) -> Vec<(String, String)> {
        Vec::new()
    }
}

struct DenyNobody;

impl AuthzEvaluator for DenyNobody {
    fn cloud(&self) -> CloudId {
        CLOUD
    }
    fn evaluate(&self, r: &AuthzRequest, _: &PolicySet) -> Decision {
        if r.principal.id == "nobody" {
            Decision::Deny {
                reason: "implicit".into(),
                matched: vec![],
            }
        } else {
            Decision::Allow { matched: vec![] }
        }
    }
}

/// `PUT /things/{name}` stores the body; `recurse` calls itself until the depth limit.
struct Things(Host);

static MANIFEST: ServiceManifest = ServiceManifest {
    cloud: CLOUD,
    name: "things",
    display: "Things",
    tier: Tier::T2,
    signing_name: "things",
    protocol: "restJson1",
    engines: &[],
};
static OPS: [OpMeta; 2] = [
    op("PutThing", ResourceExtractor::PathParam("name")),
    op("Recurse", ResourceExtractor::Scope),
];
static ROUTES: RouteTable = RouteTable {
    case_insensitive: false,
    routes: &[Route {
        op: OpId(0),
        matcher: RouteMatch::Rest {
            method: "PUT",
            path: "/things/{name}",
            query: &[],
        },
    }],
};

const fn op(name: &'static str, resource: ResourceExtractor) -> OpMeta {
    OpMeta {
        name,
        iam_action: IamAction("things:Do"),
        resource,
        level: FidelityLevel::L2,
        lro: LroBehavior::None,
        emits: &[],
        idempotency: Idempotency::None,
        plane: Plane::Control,
        crud: None,
        permissions: &[],
    }
}

fn call(sandbox: &str, principal: &str, target: CallTarget, depth: u8) -> InternalCall {
    InternalCall {
        cloud: CLOUD,
        target,
        sandbox: SandboxId(sandbox.into()),
        principal: Principal {
            id: principal.into(),
            kind: "user".into(),
            ..Default::default()
        },
        scope: Scope::Ext {
            cloud: CLOUD,
            parts: vec!["from-caller".into()],
        },
        query: vec![],
        headers: vec![(DEPTH_HEADER.into(), "0".into())],
        body: json!({"v": 1}),
        raw: Bytes::new(),
        origin: ResourceId::parse("arn:aws:cloudformation:r:1:stack/s/1").unwrap(),
        depth,
    }
}

fn put(name: &str) -> CallTarget {
    CallTarget::Op {
        service: "things".into(),
        op: "PutThing".into(),
        path_params: vec![("name".into(), name.into())],
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Things {
    fn manifest(&self) -> &'static ServiceManifest {
        &MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &OPS
    }
    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let depth: Option<u8> = input.header(DEPTH_HEADER).and_then(|v| v.parse().ok());
        if op == OpId(1) {
            let next = depth.unwrap_or(0) + 1;
            return self
                .0
                .invoker()?
                .call(call(
                    &ctx.sandbox.0,
                    "me",
                    CallTarget::Op {
                        service: "things".into(),
                        op: "Recurse".into(),
                        path_params: vec![],
                    },
                    next,
                ))
                .await;
        }
        let name = input.param("name").unwrap_or_default();
        self.0
            .state
            .put("things", &ctx.sandbox, name, input.body.clone());
        Ok(OpOutput::json(json!({
            "depth": depth,
            "path": input.path,
            "raw": String::from_utf8_lossy(&input.raw),
            "scope": ctx.scope.to_string(),
        })))
    }
}

fn gateway(iam: IamMode) -> (Host, Arc<Gateway>) {
    let host = mcle_core::build_host(&CoreOptions::default()).unwrap();
    let gw = Gateway::new(
        host.clone(),
        Plugins {
            adapters: vec![Arc::new(Adapter)],
            services: vec![Arc::new(Things(host.clone()))],
            evaluators: vec![Arc::new(DenyNobody)],
            layers: vec![],
        },
        GatewayConfig {
            iam,
            ..Default::default()
        },
    );
    (host, gw)
}

fn json_body(o: &OpOutput) -> Value {
    match &o.body {
        mcle_sdk::Body::Json(v) => v.clone(),
        other => panic!("not JSON: {other:?}"),
    }
}

fn entries(gw: &Gateway, sandbox: &str) -> Vec<CoverageEntry> {
    gw.coverage().entries(Some(sandbox))
}

#[tokio::test]
async fn an_internal_call_is_checked_recorded_and_sandboxed() {
    let (host, gw) = gateway(IamMode::Enforce);
    let invoker = host.invoker().unwrap();

    let out = invoker.call(call("a", "me", put("x y"), 1)).await.unwrap();
    assert_eq!(
        json_body(&out),
        json!({"depth": 1, "path": "/things/x%20y", "raw": "{\"v\":1}", "scope": "aws/from-caller"})
    );
    assert!(host
        .state
        .get("things", &SandboxId("a".into()), "x y")
        .is_some());
    assert!(host
        .state
        .get("things", &SandboxId::default(), "x y")
        .is_none());

    let denied = invoker
        .call(call("a", "nobody", put("y"), 1))
        .await
        .unwrap_err();
    assert_eq!(denied.http_status, 403);
    assert!(host
        .state
        .get("things", &SandboxId("a".into()), "y")
        .is_none());

    gw.faults().set(vec![FaultRule {
        service: Some("things".into()),
        op: Some("PutThing".into()),
        error: Some(FaultError {
            code: "Boom".into(),
            status: 503,
            message: "boom".into(),
        }),
        times: Some(1),
        ..Default::default()
    }]);
    let faulted = invoker
        .call(call("a", "me", put("z"), 1))
        .await
        .unwrap_err();
    assert_eq!((faulted.code.as_str(), faulted.http_status), ("Boom", 503));

    let seen = entries(&gw, "a");
    assert_eq!(seen.len(), 3);
    assert!(seen
        .iter()
        .all(|e| e.via.as_deref() == Some("arn:aws:cloudformation:r:1:stack/s/1")));
    assert_eq!(seen[1].iam, "deny");
    assert!(seen[2].fault.is_some());
    assert!(entries(&gw, "default").is_empty());
}

#[tokio::test]
async fn rest_calls_route_like_a_client_and_unknown_ones_are_recorded_gaps() {
    let (host, gw) = gateway(IamMode::Audit);
    let invoker = host.invoker().unwrap();
    let rest = |path: &str| CallTarget::Rest {
        method: "PUT".into(),
        path: path.into(),
    };
    let out = invoker
        .call(call("a", "me", rest("/things/n"), 1))
        .await
        .unwrap();
    // The scope is the adapter's, from the path, not the caller's.
    assert_eq!(json_body(&out)["scope"], "aws/n");

    for target in [
        rest("/nothing/n"),
        CallTarget::Op {
            service: "things".into(),
            op: "Missing".into(),
            path_params: vec![],
        },
    ] {
        let e = invoker.call(call("a", "me", target, 1)).await.unwrap_err();
        assert_eq!(e.http_status, 501);
    }
    let levels: Vec<FidelityLevel> = entries(&gw, "a").iter().map(|e| e.level).collect();
    assert_eq!(
        levels,
        [FidelityLevel::L2, FidelityLevel::L0, FidelityLevel::L0]
    );
}

#[tokio::test]
async fn nesting_is_limited_and_clients_cannot_set_the_depth() {
    let (host, gw) = gateway(IamMode::Audit);
    let recurse = CallTarget::Op {
        service: "things".into(),
        op: "Recurse".into(),
        path_params: vec![],
    };
    let e = host
        .invoker()
        .unwrap()
        .call(call("a", "me", recurse, 1))
        .await
        .unwrap_err();
    assert_eq!(e.code, "LimitExceeded");
    assert_eq!(entries(&gw, "a").len(), 16);

    let running = gw.serve(([127, 0, 0, 1], 0).into()).await.unwrap();
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http::<http_body_util::Full<Bytes>>();
    let request = http::Request::builder()
        .method("PUT")
        .uri(format!("http://127.0.0.1:{}/things/n", running.addr.port()))
        .header(DEPTH_HEADER, "9")
        .body(http_body_util::Full::new(Bytes::from_static(b"{}")))
        .unwrap();
    let response = client.request(request).await.unwrap();
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["depth"], Value::Null);
    running.shutdown().await;
}
