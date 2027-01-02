#![forbid(unsafe_code)]

pub mod aip;
pub mod cel;
pub mod emulator;
pub mod hash;
pub mod iam;
pub mod identity;
pub mod lists;
pub mod outbound;
pub mod telemetry;
pub mod tokens;
pub mod uploads;
pub mod xml;

pub mod flows;
pub mod verify;

use bytes::Bytes;
use mcle_identity::{bearer, jwt_claims};
use mcle_sdk::crud::CrudResult;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::RequestHead;
use mcle_sdk::traits::DetectionRule;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CloudId, CrudRecord, CrudResource, CrudShaper, CrudTarget,
    CrudVerb, GrpcDescriptors, Host, HttpOverride, LroOperation, LroRenderer, LroState, OpInput,
    OpOutput, Principal, RequestContext, RouteRequest, Scope,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

/// The event bus kind services publish events under for Eventarc triggers: `{"event": …}` with a
/// CloudEvent in structured form.
pub const EVENTARC_KIND: &str = "gcp:eventarc:Event";
pub const DEFAULT_PROJECT: &str = "mcle-project";

/// The vendored protos of `specs/gcp/proto`, compiled by `cargo xtask codegen`.
static GRPC: GrpcDescriptors = GrpcDescriptors {
    file_set: include_bytes!("../gen/descriptors.binpb"),
    // Each service's configuration serves the IAM mixin's `getIamPolicy` as a GET.
    http_overrides: &[HttpOverride {
        method: "google.iam.v1.IAMPolicy/GetIamPolicy",
        verb: "get",
        path: "/v1/{resource=**}:getIamPolicy",
        body: "",
    }],
};

pub struct GcpAdapter {
    host: Host,
}

/// Authorization evaluators this cloud contributes (see `mcle-bundle`).
/// Largest JSON body accepted once decompressed.
const MAX_INFLATED: usize = 64 << 20;

pub fn evaluators(host: &Host) -> Vec<Arc<dyn mcle_sdk::AuthzEvaluator>> {
    vec![Arc::new(iam::GcpEvaluator::new(host))]
}

pub use verify::signature_layer;

pub fn adapter(host: &Host) -> Arc<dyn CloudAdapter> {
    Arc::new(GcpAdapter { host: host.clone() })
}

/// Pins a request to one service: `/_gcp/<service>/<rest>` is routed as `<rest>` on `<service>.googleapis.com`.
pub const MOUNT_PREFIX: &str = "/_gcp/";
/// Set only by `normalize_head`; the gateway answers 404 when the pinned service is not installed.
pub const PINNED_SERVICE_HEADER: &str = "x-mcle-pinned-service";

/// The Firebase Auth emulator serves both Identity Platform hosts as path prefixes, which is what
/// SDKs call when `FIREBASE_AUTH_EMULATOR_HOST` is set.
fn identity_platform(head: &mut RequestHead) {
    const TOOLKIT: &str = "identitytoolkit.googleapis.com";
    let secure = head.host.split(':').next() == Some("securetoken.googleapis.com");
    if let Some(rest) = head.path.strip_prefix("/identitytoolkit.googleapis.com/") {
        head.path = format!("/{rest}");
    } else if let Some(rest) = head.path.strip_prefix("/securetoken.googleapis.com/") {
        head.path = format!("/securetoken/{rest}");
    } else if secure {
        head.path = format!("/securetoken{}", head.path);
    } else if !head.path.starts_with("/emulator/v1/projects/") {
        return;
    }
    head.host = TOOLKIT.into();
}

/// Vertex AI clients default to `v1beta1`, whose publisher model methods have the `v1` shape.
fn publisher_models(mut head: RequestHead) -> RequestHead {
    if let Some(rest) = head.path.strip_prefix("/v1beta1/projects/") {
        if rest.contains("/publishers/") && rest.contains("/models/") {
            head.path = format!("/v1/projects/{rest}");
        }
    }
    head
}

/// Java's HTTP client cannot send `PATCH`, so Google's Java clients send a `POST` naming it.
fn method_override(mut head: RequestHead) -> RequestHead {
    if head.method == "POST" && !opaque_body(&head) {
        let named = head.header("x-http-method-override").unwrap_or_default();
        if let Some(m) = ["PATCH", "PUT", "DELETE"]
            .into_iter()
            .find(|m| named.eq_ignore_ascii_case(m))
        {
            head.method = m.into();
        }
    }
    head
}

fn mount(mut head: RequestHead) -> RequestHead {
    head.headers.retain(|(k, _)| k != PINNED_SERVICE_HEADER);
    identity_platform(&mut head);
    let Some(rest) = head.path.strip_prefix(MOUNT_PREFIX) else {
        return head;
    };
    let (service, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if service.is_empty() || service.contains('.') {
        return head;
    }
    let service = service.to_ascii_lowercase();
    head.path = format!("/{tail}");
    head.host = format!("{service}.googleapis.com");
    head.headers.push((PINNED_SERVICE_HEADER.into(), service));
    head
}

static RULES: &[DetectionRule] = &[
    DetectionRule::PathPrefix(MOUNT_PREFIX),
    DetectionRule::HostContains("googleapis"),
    DetectionRule::HostSuffix(".run.app"),
    DetectionRule::HostSuffix(".cloudfunctions.net"),
    DetectionRule::HostSuffix(".gateway.dev"),
    DetectionRule::Header("x-goog-api-client"),
    DetectionRule::PathPrefix("/v1/projects/"),
    DetectionRule::PathPrefix("/v1/organizations"),
    DetectionRule::PathPrefix("/v2/organizations"),
    DetectionRule::PathPrefix("/v3/organizations"),
    DetectionRule::PathPrefix("/v1/folders"),
    DetectionRule::PathPrefix("/v2/folders"),
    DetectionRule::PathPrefix("/v3/folders"),
    DetectionRule::PathPrefix("/v1beta1/projects/"),
    DetectionRule::PathPrefix("/v2/projects/"),
    DetectionRule::PathPrefix("/v3/projects/"),
    DetectionRule::PathPrefix("/storage/v1/"),
    DetectionRule::PathPrefix("/upload/storage/v1/"),
    DetectionRule::PathPrefix("/download/storage/v1/"),
    DetectionRule::PathPrefix("/dns/v1/projects/"),
    DetectionRule::PathPrefix("/bigquery/v2/projects/"),
    DetectionRule::PathPrefix("/compute/v1/projects/"),
    DetectionRule::PathPrefix("/sql/v1beta4/"),
    DetectionRule::PathPrefix("/v1/operations"),
    DetectionRule::PathPrefix("/v1/services/"),
    DetectionRule::Header("metadata-flavor"),
    DetectionRule::PathPrefix("/computeMetadata/"),
    DetectionRule::PathPrefix("/v1/token"),
    DetectionRule::PathPrefix("/token"),
    DetectionRule::PathPrefix("/tokeninfo"),
    DetectionRule::PathPrefix("/oauth2/v2/tokeninfo"),
    DetectionRule::PathPrefix("/oauth2/v3/certs"),
    DetectionRule::PathPrefix("/identitytoolkit.googleapis.com/"),
    DetectionRule::PathPrefix("/securetoken.googleapis.com/"),
    DetectionRule::PathPrefix("/securetoken/v1/"),
    DetectionRule::PathPrefix("/emulator/v1/projects/"),
    DetectionRule::PathPrefix("/v1/accounts:"),
    DetectionRule::PathPrefix("/service_accounts/v1/jwk/"),
];

pub fn canonical(kind: ErrorKind) -> (u16, &'static str) {
    match kind {
        ErrorKind::InvalidArgument => (400, "INVALID_ARGUMENT"),
        ErrorKind::NotFound => (404, "NOT_FOUND"),
        ErrorKind::AlreadyExists => (409, "ALREADY_EXISTS"),
        ErrorKind::Conflict => (409, "ABORTED"),
        ErrorKind::Unauthenticated => (401, "UNAUTHENTICATED"),
        ErrorKind::AccessDenied => (403, "PERMISSION_DENIED"),
        ErrorKind::Throttled => (429, "RESOURCE_EXHAUSTED"),
        ErrorKind::NotImplemented => (501, "UNIMPLEMENTED"),
        ErrorKind::Internal => (500, "INTERNAL"),
    }
}

/// A numeric id with no leading zero, as Google generates for policies, operations and projects.
pub fn digits(host: &Host, n: usize) -> String {
    let s = host.ids.pick_alphabet(n, b"0123456789");
    format!("{}{}", (s.as_bytes()[0] % 9 + b'1') as char, &s[1..])
}

/// The number of project `id`. Every service must give the same one: clients read it from one
/// API and address the project by it in another.
pub fn project_number(id: &str) -> String {
    format!("{:012}", fnv1a(id) % 1_000_000_000_000)
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(1_469_598_103_934_665_603u64, |h, b| {
        (h ^ b as u64).wrapping_mul(1_099_511_628_211)
    })
}

pub fn ts(t: time::OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn project_from_path(path: &str) -> Option<String> {
    let mut it = path.split('/').filter(|s| !s.is_empty());
    while let Some(s) = it.next() {
        if s == "projects" {
            return it.next().map(str::to_string);
        }
    }
    None
}

fn host_name(head: &RequestHead) -> Option<&str> {
    let host = if head.host.is_empty() {
        head.header("host")?
    } else {
        &head.host
    };
    Some(host.split(':').next().unwrap_or(host))
}

/// The query key the Cloud Run and Cloud Functions catch-all routes require, so that a path
/// nothing else serves stays unrouted unless the request names a function's own host.
const FUNCTION_HOST_ROUTE: &str = "mcle.functionHost";

/// Removes the routing marker a call made inside MCLE carries, before user code sees the query.
pub fn strip_route_marker(input: &mut OpInput) {
    input.query.retain(|(k, _)| k != FUNCTION_HOST_ROUTE);
}

/// Hosts that serve what the user deployed, not a Google API.
fn serves_user_code(host: &str) -> bool {
    [".run.app", ".cloudfunctions.net", ".gateway.dev"]
        .iter()
        .any(|s| host.ends_with(s))
}

/// The API a `<api>.googleapis.com` request is for, matched against services' signing names.
/// Requests whose body is user data: function invocations and source archive uploads.
fn opaque_body(head: &RequestHead) -> bool {
    let host = if head.host.is_empty() {
        head.header("host").unwrap_or_default()
    } else {
        &head.host
    };
    let host = host.split(':').next().unwrap_or(host);
    serves_user_code(host)
        || head
            .path
            .split('?')
            .next()
            .is_some_and(|p| p.ends_with("functions:uploadSource"))
}

/// The metadata of a Cloud Storage upload, which names the object IAM judges it on.
fn upload_metadata(head: &RequestHead, raw: &[u8]) -> Option<Value> {
    if !head.path.starts_with("/upload/storage/v1/") || head.method != "POST" {
        return None;
    }
    let resumable = mcle_sdk::util::parse_query(&head.query)
        .iter()
        .any(|(k, v)| k == "uploadType" && v == "resumable");
    let raw = uploads::decompressed(&head.headers, resumable, raw).ok()?;
    match uploads::multipart(&head.headers, &raw) {
        Some(parts) => serde_json::from_slice(parts.metadata).ok(),
        None if resumable => serde_json::from_slice(&raw).ok(),
        None => None,
    }
}

pub fn api_host(head: &RequestHead) -> Option<&str> {
    let host = host_name(head)?;
    // Function endpoints are served by Cloud Functions.
    if host.ends_with(".a.run.app") || host.ends_with(".cloudfunctions.net") {
        return Some("cloudfunctions");
    }
    // A Cloud Run service's own URL.
    if host.ends_with(".run.app") {
        return Some("run");
    }
    if host.ends_with(".gateway.dev") {
        return Some("apigateway");
    }
    if head.header("metadata-flavor").is_some() || host == "metadata.google.internal" {
        return Some("metadata");
    }
    let name = host.strip_suffix(".googleapis.com")?;
    // `<service>.<region>.rep` and `<service>.mtls` name the service first; other dotted
    // names are not service endpoints (`<bucket>.storage`).
    let label = match name.split_once('.') {
        None => Some(name),
        Some((first, rest)) => (rest == "mtls" || rest.ends_with(".rep")).then_some(first),
    };
    label
        .map(service_label)
        // Terraform and gcloud ask this host who the caller is.
        .map(|h| if h == "openidconnect" { "oauth2" } else { h })
        // Shared front doors name no service.
        .filter(|h| !matches!(*h, "www" | "content" | "private" | "restricted"))
}

/// The service a path means when nothing else in the request names one. Several services serve
/// these paths; the others need their own host or `/_gcp/<service>`.
fn shared_path(method: &str, path: &str) -> Option<&'static str> {
    if let Some(operation) = path.strip_prefix("/v1/operations/") {
        // `:cancel` and `DELETE` are not Resource Manager's.
        return match operation.contains(':') {
            true => Some("servicenetworking"),
            false => (method == "GET").then_some("cloudresourcemanager"),
        };
    }
    let rest = path.strip_prefix("/v1/projects/")?;
    let segments: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
    match segments.as_slice() {
        [_, "locations"] => Some("parametermanager"),
        [_, "locations", location] if !location.contains(':') => Some("parametermanager"),
        [_, "locations", _, "clusters" | "operations"]
        | [_, "locations", _, "clusters" | "operations", _] => Some("container"),
        [_, "locations", _, "jobs"] | [_, "locations", _, "jobs", _] => Some("cloudscheduler"),
        [_, "locations", _, "triggers"] | [_, "locations", _, "triggers", _] => Some("eventarc"),
        [_, "locations", _, "instances"] | [_, "locations", _, "instances", _] => Some("redis"),
        _ => None,
    }
}

/// The service in a `googleapis.com` label, without the `content-` prefix of browser clients
/// or the `<region>-` prefix of regional endpoints (`us-central1-run`).
fn service_label(label: &str) -> &str {
    let label = label.strip_prefix("content-").unwrap_or(label);
    // Vertex AI Search names its multi-region in front: `global-discoveryengine`.
    if let Some(("global" | "us" | "eu", "discoveryengine")) = label.split_once('-') {
        return "discoveryengine";
    }
    let mut parts = label.splitn(3, '-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(_), Some(zone), Some(service)) if zone.ends_with(|c: char| c.is_ascii_digit()) => {
            service
        }
        _ => label,
    }
}

/// The access id of an `Authorization: GOOG4-HMAC-SHA256 Credential=<id>/...` header. The
/// signature is not verified.
fn hmac_access_id(header: &str) -> Option<&str> {
    let rest = header.strip_prefix("GOOG4-HMAC-SHA256 ")?;
    let credential = rest.split("Credential=").nth(1)?;
    credential.split(['/', ',']).next()
}

impl CloudAdapter for GcpAdapter {
    fn cloud(&self) -> CloudId {
        CloudId::GCP
    }

    fn grpc(&self) -> Option<&'static GrpcDescriptors> {
        Some(&GRPC)
    }

    fn detection_rules(&self) -> &'static [DetectionRule] {
        RULES
    }

    fn normalize_head(&self, head: RequestHead) -> RequestHead {
        xml::normalize(method_override(publisher_models(mount(head))))
    }

    fn sandbox_hint(&self, head: &RequestHead, _body: &Value) -> Option<mcle_sdk::SandboxId> {
        // A Firebase API key may be a sandbox's access key; the gateway looks it up.
        mcle_sdk::util::parse_query(&head.query)
            .into_iter()
            .find(|(k, v)| k == "key" && v.starts_with("MCLESBX"))
            .map(|(_, v)| mcle_sdk::SandboxId(v))
    }

    fn route_request<'a>(&self, head: &'a RequestHead, body: &'a Value) -> RouteRequest<'a> {
        let _ = body;
        RouteRequest {
            method: &head.method,
            path: &head.path,
            query_keys: host_name(head)
                .filter(|h| serves_user_code(h))
                .map(|_| FUNCTION_HOST_ROUTE)
                .into_iter()
                .collect(),
            target: None,
            action: None,
            service_hint: api_host(head).or_else(|| shared_path(head.method.as_str(), &head.path)),
        }
    }

    fn request_protocol(&self, head: &RequestHead, manifest_protocol: &str) -> String {
        match head.header(xml::HEADER) {
            Some(_) => xml::PROTOCOL.into(),
            None => manifest_protocol.into(),
        }
    }

    fn parse_body(&self, head: &RequestHead, raw: &Bytes) -> Result<Value, CloudError> {
        if let Some(metadata) = upload_metadata(head, raw) {
            return Ok(metadata);
        }
        if raw.is_empty() || head.path.starts_with("/upload/") || opaque_body(head) {
            return Ok(Value::Null);
        }
        let inflated;
        let raw: &[u8] = if head
            .header("content-encoding")
            .is_some_and(|e| e.eq_ignore_ascii_case("gzip"))
        {
            inflated = mcle_wire_gzip::gunzip(raw, MAX_INFLATED).map_err(|e| {
                CloudError::invalid(format!("The request body could not be decompressed: {e}"))
            })?;
            &inflated
        } else {
            raw
        };
        if head
            .header("content-type")
            .unwrap_or("")
            .starts_with("application/x-www-form-urlencoded")
        {
            let s = String::from_utf8_lossy(raw);
            return Ok(Value::Object(
                mcle_sdk::util::parse_query(&s)
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect(),
            ));
        }
        serde_json::from_slice(raw)
            .map_err(|e| CloudError::invalid(format!("Invalid JSON payload received. {e}")))
    }

    fn principal(&self, head: &RequestHead) -> Principal {
        let tok = head.header("authorization").and_then(bearer);
        if let Some(t) = tok.and_then(|t| tokens::lookup(&self.host, t)) {
            return Principal {
                cloud: Some(CloudId::GCP),
                kind: if t.subject.starts_with("principal://") {
                    "federated".into()
                } else {
                    "serviceAccount".into()
                },
                id: tokens::member(&t.subject),
                claims: serde_json::json!({"email": t.subject, "scope": t.scope}),
                ..Default::default()
            };
        }
        let signed = head.header("authorization").and_then(hmac_access_id);
        let hmac_email = signed.and_then(|id| {
            identity::hmac_keys(&self.host)
                .get(&Default::default(), id)?
                .as_str()
                .map(str::to_string)
        });
        let signer = match head.header("authorization") {
            None => xml::signer(head),
            Some(_) => hmac_email,
        };
        if let Some(email) = signer {
            return Principal {
                cloud: Some(CloudId::GCP),
                kind: "serviceAccount".into(),
                id: tokens::member(&email),
                claims: serde_json::json!({"email": email}),
                ..Default::default()
            };
        }
        let claims = tok.and_then(jwt_claims);
        let id = claims
            .as_ref()
            .and_then(|c| c.get("email").or(c.get("sub")).and_then(Value::as_str))
            .map(|e| format!("serviceAccount:{e}"))
            .unwrap_or_else(|| {
                if tok.is_some() {
                    format!("serviceAccount:default@{DEFAULT_PROJECT}.iam.gserviceaccount.com")
                } else {
                    "allUsers".into()
                }
            });
        Principal {
            cloud: Some(CloudId::GCP),
            kind: if tok.is_some() {
                "serviceAccount".into()
            } else {
                "anonymous".into()
            },
            id,
            claims: claims.unwrap_or(Value::Null),
            ..Default::default()
        }
    }

    fn scope(&self, head: &RequestHead, _p: &Principal, input: &OpInput) -> Scope {
        let project = project_from_path(&head.path)
            .or_else(|| input.query("project").map(str::to_string))
            // `entries.write` and `entries.list` name their project only in the body.
            .or_else(|| {
                let body = &input.body;
                [
                    &body["logName"],
                    &body["resourceNames"][0],
                    &body["entries"][0]["logName"],
                ]
                .iter()
                .find_map(|v| project_from_path(v.as_str()?))
            })
            .unwrap_or_else(|| DEFAULT_PROJECT.into());
        let location = {
            let segs: Vec<&str> = head.path.split('/').collect();
            segs.windows(2)
                .find(|w| w[0] == "locations")
                .map(|w| w[1].to_string())
                .unwrap_or_else(|| "global".into())
        };
        Scope::Gcp { project, location }
    }

    fn api_version(&self, head: &RequestHead) -> Option<String> {
        head.path
            .split('/')
            .find(|s| {
                s.strip_prefix('v')
                    .is_some_and(|r| r.chars().next().is_some_and(|c| c.is_ascii_digit()))
            })
            .map(str::to_string)
    }

    fn request_id_header(&self) -> &'static str {
        "x-mcle-request-id"
    }

    fn render_output(&self, _ctx: &RequestContext, protocol: &str, out: OpOutput) -> OpOutput {
        if protocol == xml::PROTOCOL {
            return xml::render_output(out);
        }
        if matches!(out.body, Body::Json(_)) {
            out.with_header("content-type", "application/json; charset=UTF-8")
        } else {
            out
        }
    }

    fn render_error(&self, _ctx: &RequestContext, protocol: &str, err: &CloudError) -> OpOutput {
        if protocol == xml::PROTOCOL {
            return xml::render_error(err);
        }
        let (_, status) = canonical(err.kind);
        let status = if err.code.is_empty() {
            status
        } else {
            err.code.as_str()
        };
        let mut body =
            json!({"error": {"code": err.http_status, "message": err.message, "status": status}});
        // Details a server MCLE forwarded to sent with its status.
        if let Some(d) = err.details.get("googleRpc") {
            body["error"]["details"] = d.clone();
        }
        if let Some(d) = err.details.get("iamDenied") {
            let s = |k: &str| d[k].as_str().unwrap_or_default();
            body["error"]["message"] = json!(format!(
                "Permission '{}' denied on resource '{}' (or it may not exist).",
                s("action"),
                s("resource")
            ));
            body["error"]["details"] = json!([{
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": "IAM_PERMISSION_DENIED",
                "domain": "iam.googleapis.com",
                "metadata": {"permission": s("action"), "resource": s("resource")}
            }]);
        }
        OpOutput::json_status(err.http_status, body)
            .with_header("content-type", "application/json; charset=UTF-8")
    }

    fn lro_renderer(&self) -> Option<Arc<dyn LroRenderer>> {
        Some(Arc::new(GcpLro))
    }

    fn crud_shaper(&self, protocol: &str) -> Option<Arc<dyn CrudShaper>> {
        (protocol == "gcpRest").then(|| {
            Arc::new(AipShaper {
                host: self.host.clone(),
            }) as Arc<dyn CrudShaper>
        })
    }

    fn env(&self, base_url: &str) -> Vec<(String, String)> {
        let hostport = base_url.split("://").nth(1).unwrap_or(base_url).to_string();
        vec![
            ("GOOGLE_CLOUD_PROJECT".into(), DEFAULT_PROJECT.into()),
            ("CLOUDSDK_CORE_PROJECT".into(), DEFAULT_PROJECT.into()),
            ("STORAGE_EMULATOR_HOST".into(), base_url.into()),
            ("BIGQUERY_EMULATOR_HOST".into(), base_url.into()),
            ("GCE_METADATA_HOST".into(), hostport.clone()),
            ("GCE_METADATA_IP".into(), hostport.clone()),
            ("PUBSUB_EMULATOR_HOST".into(), hostport.clone()),
            ("FIRESTORE_EMULATOR_HOST".into(), hostport.clone()),
            ("DATASTORE_EMULATOR_HOST".into(), hostport.clone()),
            ("BIGTABLE_EMULATOR_HOST".into(), hostport.clone()),
            ("SPANNER_EMULATOR_HOST".into(), hostport.clone()),
            // The Go Storage client in gRPC mode reads this one.
            ("STORAGE_EMULATOR_HOST_GRPC".into(), hostport),
            (
                "CLOUDSDK_API_ENDPOINT_OVERRIDES_SECRETMANAGER".into(),
                format!("{base_url}/"),
            ),
        ]
    }
}

pub struct GcpLro;

pub fn operation_doc(op: &LroOperation) -> Value {
    let mut v = json!({
        "name": format!("operations/{}", op.id),
        "done": op.state.is_terminal(),
        "metadata": {"@type": "type.googleapis.com/google.protobuf.Empty", "createTime": ts(op.created)},
    });
    match (op.state, &op.error) {
        (LroState::Failed, Some(e)) | (LroState::Cancelled, Some(e)) => {
            let (_, s) = canonical(e.kind);
            v["error"] = json!({"code": e.http_status, "message": e.message, "status": s});
        }
        (LroState::Cancelled, None) => {
            v["error"] = json!({"code": 1, "message": "cancelled", "status": "CANCELLED"});
        }
        (LroState::Succeeded, _) => v["response"] = op.result.clone(),
        _ => {}
    }
    v
}

impl LroRenderer for GcpLro {
    fn render(&self, op: &LroOperation, _base_url: &str) -> OpOutput {
        OpOutput::json(operation_doc(op))
    }
}

pub struct AipShaper {
    host: Host,
}

fn fill(t: &str, input: &OpInput) -> Result<String, CloudError> {
    let mut out = String::new();
    let mut rest = t;
    while let Some(o) = rest.find('{') {
        out.push_str(&rest[..o]);
        let c = rest[o..]
            .find('}')
            .map(|c| c + o)
            .ok_or_else(|| CloudError::internal("bad template"))?;
        let k = &rest[o + 1..c];
        out.push_str(
            &input
                .lookup(k)
                .ok_or_else(|| CloudError::invalid(format!("missing `{k}`")))?,
        );
        rest = &rest[c + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

impl AipShaper {
    /// A finished long-running operation, named under the resource's location as Google does.
    fn done_operation(&self, resource: &str, verb: &str, response: Value) -> Value {
        let scope = resource.find("/locations/").map(|i| {
            let start = i + "/locations/".len();
            let end = resource[start..]
                .find('/')
                .map_or(resource.len(), |e| start + e);
            &resource[..end]
        });
        let now = ts(self.host.clock.now());
        let id = format!("operation-{}", self.host.ids.hex(16));
        json!({
            "name": scope.map_or(format!("operations/{id}"), |s| format!("{s}/operations/{id}")),
            "done": true,
            "metadata": {"createTime": now, "endTime": now, "target": resource, "verb": verb},
            "response": response,
        })
    }

    fn view(&self, rec: &CrudRecord, res: &CrudResource) -> Value {
        let mut b = rec.body.clone();
        if let Some(o) = b.as_object_mut() {
            let name = if res.hint("short_name") == Some("true") {
                &rec.name
            } else {
                &rec.id
            };
            o.insert("name".into(), Value::String(name.clone()));
            if let Some(f) = res.hint("create_time") {
                o.insert(f.into(), Value::String(ts(rec.created)));
            }
            if res.hint("etag") == Some("true") {
                o.insert(
                    "etag".into(),
                    Value::String(format!("\"{}\"", rec.generation)),
                );
            }
        }
        b
    }
}

impl CrudShaper for AipShaper {
    fn target(
        &self,
        _ctx: &RequestContext,
        res: &CrudResource,
        verb: CrudVerb,
        input: &OpInput,
    ) -> Result<CrudTarget, CloudError> {
        let parent = fill(res.hint("parent_template").unwrap_or(""), input)?;
        let coll = res.hint("collection").unwrap_or(res.type_name);
        let id = match verb {
            CrudVerb::List => {
                return Ok(CrudTarget {
                    id: String::new(),
                    name: String::new(),
                    parent: format!("{parent}/{coll}/"),
                })
            }
            CrudVerb::Create => {
                let q = res.hint("id_query").unwrap_or("id");
                query(input, q)
                    .or_else(|| input.param(res.hint("id_param").unwrap_or("id")))
                    .or_else(|| {
                        res.hint("id_body")
                            .and_then(|f| input.body[f].as_str())
                            .and_then(|n| n.rsplit('/').next())
                    })
                    .map(str::to_string)
                    .or_else(|| {
                        (res.hint("generate_id") == Some("true")).then(|| digits(&self.host, 19))
                    })
                    .ok_or_else(|| CloudError::invalid(format!("`{q}` is required")))?
            }
            _ => {
                let p = res.hint("id_param").unwrap_or("id");
                input
                    .param(p)
                    .map(str::to_string)
                    .ok_or_else(|| CloudError::invalid(format!("`{p}` is required")))?
            }
        };
        Ok(CrudTarget {
            id: format!("{parent}/{coll}/{id}"),
            name: id,
            parent: format!("{parent}/{coll}/"),
        })
    }

    fn create_body(
        &self,
        _ctx: &RequestContext,
        res: &CrudResource,
        _t: &CrudTarget,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let src = match res.hint("create_wrapper") {
            Some(w) => &input.body[w],
            None => &input.body,
        };
        let mut body = match src {
            Value::Object(o) => {
                let mut o = o.clone();
                o.remove("name");
                o
            }
            _ => Map::new(),
        };
        if let Some(Value::Object(d)) = res
            .hint("defaults")
            .and_then(|d| serde_json::from_str(d).ok())
        {
            for (k, v) in d {
                body.entry(k).or_insert(v);
            }
        }
        Ok(Value::Object(body))
    }

    fn update_body(
        &self,
        _ctx: &RequestContext,
        res: &CrudResource,
        existing: &CrudRecord,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let mut body = existing.body.clone();
        let (src, mask) = match res.hint("update_wrapper") {
            Some(w) => (&input.body[w], input.body["updateMask"].as_str()),
            None => (&input.body, query(input, "updateMask")),
        };
        let mask: Option<Vec<String>> =
            mask.map(|m| m.split(',').map(|s| s.trim().to_string()).collect());
        if let (Some(dst), Some(src)) = (body.as_object_mut(), src.as_object()) {
            match mask {
                Some(fields) => {
                    for f in fields {
                        // Each segment nests one object, and the result is dropped recursively.
                        if f.split('.').nth(MAX_MASK_DEPTH).is_some() {
                            return Err(CloudError::invalid("updateMask path is too deep"));
                        }
                        let path: Vec<String> = f.split('.').map(to_camel).collect();
                        let raw: Vec<&str> = f.split('.').collect();
                        let found = lookup(src, &path).or_else(|| lookup(src, &raw));
                        set_path(dst, &path, found.cloned());
                    }
                }
                None => {
                    for (k, v) in src {
                        if k != "name" {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }
        Ok(body)
    }

    fn render(
        &self,
        _ctx: &RequestContext,
        res: &CrudResource,
        verb: CrudVerb,
        result: CrudResult<'_>,
    ) -> Result<OpOutput, CloudError> {
        let lro = res.hint("lro").is_some_and(|l| {
            let v = match verb {
                CrudVerb::Create => "create",
                CrudVerb::Delete => "delete",
                _ => "update",
            };
            l == "true" || l.split(',').any(|x| x.trim() == v)
        });
        Ok(match result {
            CrudResult::One { record, .. } if lro && verb != CrudVerb::Read => {
                let mut response = self.view(record, res);
                if let (Some(t), Some(o)) = (res.hint("lro_type"), response.as_object_mut()) {
                    o.insert("@type".into(), json!(t));
                }
                let verb = if verb == CrudVerb::Create {
                    "create"
                } else {
                    "update"
                };
                let mut op = self.done_operation(&record.id, verb, response);
                if let Some(t) = res.hint("lro_metadata_type") {
                    op["metadata"]["@type"] = json!(t);
                }
                OpOutput::json(op)
            }
            CrudResult::Deleted(record) if lro => {
                let mut op = self.done_operation(
                    &record.id,
                    "delete",
                    json!({"@type": "type.googleapis.com/google.protobuf.Empty"}),
                );
                if let Some(t) = res.hint("lro_metadata_type") {
                    op["metadata"]["@type"] = json!(t);
                }
                OpOutput::json(op)
            }
            CrudResult::One { record, .. } => OpOutput::json(self.view(record, res)),
            CrudResult::Many(recs) => {
                let items: Vec<Value> = recs.iter().map(|r| self.view(r, res)).collect();
                let n = items.len();
                let mut doc = json!({ res.hint("list_field").unwrap_or("items"): items });
                if res.hint("total_size") == Some("true") {
                    doc["totalSize"] = json!(n);
                }
                OpOutput::json(doc)
            }
            CrudResult::Deleted(_) => OpOutput::json(json!({})),
        })
    }

    fn not_found(&self, res: &CrudResource, t: &CrudTarget) -> CloudError {
        CloudError::not_found(format!(
            "{} [{}] not found.",
            capitalize(res.type_name),
            t.id
        ))
    }

    fn already_exists(&self, res: &CrudResource, t: &CrudTarget) -> CloudError {
        CloudError::already_exists(format!(
            "{} [{}] already exists.",
            capitalize(res.type_name),
            t.id
        ))
    }
}

/// Refuses `validateOnly`, which a service without dry runs must not answer by making the change.
pub fn refuse_dry_run(input: &OpInput) -> Result<(), CloudError> {
    if query(input, "validateOnly") == Some("true") || input.body["validateOnly"] == true {
        return Err(aip::invalid("MCLE does not support validateOnly here."));
    }
    Ok(())
}

/// A query parameter by its camelCase name; Google APIs accept the snake_case spelling too.
pub fn query<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input.query(name).or_else(|| {
        let snake: String = name
            .chars()
            .flat_map(|c| {
                let lower = c.to_ascii_lowercase();
                (c.is_ascii_uppercase().then_some('_').into_iter()).chain(std::iter::once(lower))
            })
            .collect();
        input.query(&snake)
    })
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

const MAX_MASK_DEPTH: usize = 32;

fn lookup<'a, S: AsRef<str>>(obj: &'a Map<String, Value>, path: &[S]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let v = obj.get(first.as_ref())?;
    if rest.is_empty() {
        return Some(v);
    }
    lookup(v.as_object()?, rest)
}

fn set_path(dst: &mut Map<String, Value>, path: &[String], value: Option<Value>) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        match value {
            Some(v) => dst.insert(first.clone(), v),
            None => dst.remove(first),
        };
        return;
    }
    let child = dst
        .entry(first.clone())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(obj) = child.as_object_mut() {
        set_path(obj, rest, value);
    }
}

fn to_camel(s: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for ch in s.chars() {
        if ch == '_' {
            up = true;
        } else if up {
            out.extend(ch.to_uppercase());
            up = false;
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn hosts_name_their_service() {
        let hint = |h: &str| {
            let head = RequestHead {
                host: h.into(),
                ..RequestHead::default()
            };
            api_host(&head).map(str::to_string)
        };
        for (host, service) in [
            ("managedkafka.googleapis.com", "managedkafka"),
            ("oauth2.googleapis.com", "oauth2"),
            ("us-central1-run.googleapis.com", "run"),
            ("content-storage.googleapis.com", "storage"),
            ("global-discoveryengine.googleapis.com", "discoveryengine"),
            ("logging.us-central1.rep.googleapis.com", "logging"),
            ("storage.mtls.googleapis.com", "storage"),
        ] {
            assert_eq!(hint(host).as_deref(), Some(service), "{host}");
        }
        for host in [
            "www.googleapis.com",
            "private.googleapis.com",
            "bucket.storage.googleapis.com",
            "localhost",
        ] {
            assert_eq!(hint(host), None, "{host}");
        }
    }

    #[test]
    fn shared_paths_keep_their_service() {
        for (path, service) in [
            ("/v1/projects/p/locations", Some("parametermanager")),
            ("/v1/projects/p/locations/l", Some("parametermanager")),
            ("/v1/projects/p/locations/l:generateRandomBytes", None),
            ("/v1/projects/p/locations/l/clusters", Some("container")),
            ("/v1/projects/p/locations/l/clusters/c", Some("container")),
            ("/v1/projects/p/locations/l/operations/o", Some("container")),
            ("/v1/projects/p/locations/l/clusters/c/topics", None),
            (
                "/v1/projects/p/locations/l/jobs/j:run",
                Some("cloudscheduler"),
            ),
            ("/v1/projects/p/locations/l/jobs/j/taskGroups/g/tasks", None),
            ("/v1/projects/p/locations/l/triggers", Some("eventarc")),
            ("/v1/projects/p/locations/l/instances/i", Some("redis")),
            ("/v1/operations/o", Some("cloudresourcemanager")),
            ("/v1/operations/o:cancel", Some("servicenetworking")),
        ] {
            assert_eq!(shared_path("GET", path), service, "{path}");
        }
        assert_eq!(shared_path("DELETE", "/v1/operations/o"), None);
    }

    #[test]
    fn helpers() {
        assert_eq!(
            project_from_path("/v1/projects/p1/secrets/x"),
            Some("p1".into())
        );
        assert_eq!(to_camel("expire_time"), "expireTime");
        assert_eq!(canonical(ErrorKind::NotFound), (404, "NOT_FOUND"));
    }
}

#[cfg(test)]
mod mount_tests {
    use super::*;

    fn head(path: &str, headers: Vec<(String, String)>) -> RequestHead {
        RequestHead {
            method: "GET".into(),
            path: path.into(),
            query: String::new(),
            host: "127.0.0.1:4566".into(),
            headers,
        }
    }

    #[test]
    fn prefix_pins_the_service_and_is_stripped() {
        let h = mount(head(
            "/_gcp/container/v1/projects/p/locations/l/operations",
            vec![],
        ));
        assert_eq!(h.path, "/v1/projects/p/locations/l/operations");
        assert_eq!(h.host, "container.googleapis.com");
        assert_eq!(h.header(PINNED_SERVICE_HEADER), Some("container"));
    }

    #[test]
    fn unprefixed_requests_are_unchanged_and_lose_a_forged_pin() {
        let forged = vec![(PINNED_SERVICE_HEADER.to_string(), "container".to_string())];
        let h = mount(head("/v1/operations/op1", forged));
        assert_eq!(h.path, "/v1/operations/op1");
        assert_eq!(h.host, "127.0.0.1:4566");
        assert!(h.header(PINNED_SERVICE_HEADER).is_none());
    }

    #[test]
    fn bare_prefix_has_an_empty_path() {
        assert_eq!(mount(head("/_gcp/container", vec![])).path, "/");
    }
}
