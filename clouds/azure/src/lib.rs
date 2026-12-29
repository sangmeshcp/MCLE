#![forbid(unsafe_code)]

pub mod abac;
pub mod account_keys;
pub mod apps;
mod builtin_roles;
pub mod dns;
pub mod global_names;
pub mod monitor;
pub mod principal_ids;
pub mod rbac;
pub mod records;
pub mod sas;
pub mod shaper;
pub mod storage_keys;
pub mod storage_props;
pub mod tokens;
pub mod verify;

use bytes::Bytes;
use mcle_identity::{bearer, jwt_claims};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::RequestHead;
use mcle_sdk::route::RouteRequest;
use mcle_sdk::traits::DetectionRule;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CloudId, Host, LroOperation, LroRenderer, LroState, OpInput,
    OpOutput, Principal, RequestContext, Scope,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

pub const DEFAULT_TENANT: &str = "00000000-0000-0000-0000-000000000001";
pub const DEFAULT_SUBSCRIPTION: &str = "00000000-0000-0000-0000-000000000000";

/// Data-plane host suffixes and the `signing_name` of the services behind them.
const DATA_PLANES: &[(&str, &str)] = &[
    (".vault.azure.net", "vault"),
    (".blob.core.windows.net", "blob"),
    (".queue.core.windows.net", "queue"),
    (".table.core.windows.net", "tables"),
    (".table.cosmos.azure.com", "tables"),
    (".documents.azure.com", "cosmosdata"),
    (".eventgrid.azure.net", "eventgrid"),
    (".azconfig.io", "appconfig"),
    (".azurewebsites.net", "functions"),
    (".azurecontainerapps.io", "containerapps"),
    (".azurecontainer.io", "containerinstance"),
    ("api.loganalytics.io", "loganalyticsdata"),
    (".ingest.monitor.azure.com", "monitoringestion"),
    (".applicationinsights.azure.com", "appinsightsdata"),
    ("dc.services.visualstudio.com", "appinsightsdata"),
    (".communication.azure.com", "emaildata"),
    (".openai.azure.com", "openai"),
];

/// Route keys for a data-plane request: its raw `key=value` query pairs (`comp=metadata`) and
/// the tokens storage specs use to tell apart operations that differ only by a header
/// (`PUT /{container}/{blob}?BlockBlob` is an upload with `x-ms-blob-type: BlockBlob`).
fn route_keys(head: &RequestHead) -> Vec<&str> {
    let mut keys: Vec<&str> = head.query.split('&').filter(|p| p.contains('=')).collect();
    for h in ["x-ms-blob-type", "x-ms-lease-action", "x-ms-page-write"] {
        if let Some(v) = head.header(h) {
            keys.push(v);
        }
    }
    // Get Account Information and Get Page Ranges Diff are told apart by path and parameters.
    if keys.contains(&"restype=account") && head.path.trim_start_matches('/').contains('/') {
        keys.push("blob");
    }
    if keys.iter().any(|k| k.starts_with("prevsnapshot")) {
        keys.push("diff");
    }
    let has = |h: &str| head.header(h).is_some();
    if has("x-ms-copy-source") {
        keys.extend(["fromUrl", "fromURL"]);
        // Copy Blob and Copy Blob From URL send no `comp`; the spec's paths say `comp=copy`.
        if !has("x-ms-blob-type") && !keys.iter().any(|k| k.starts_with("comp=")) {
            keys.push("comp=copy");
        }
    }
    // List Blobs is one request; the spec splits it by whether a delimiter is given.
    if keys.contains(&"comp=list") {
        keys.push(if keys.iter().any(|k| k.starts_with("delimiter=")) {
            "hierarchy"
        } else {
            "flat"
        });
    }
    if has("x-ms-requires-sync") {
        keys.push("sync");
    }
    if has("x-ms-blob-content-length") {
        keys.push("Resize");
    } else if has("x-ms-sequence-number-action") {
        keys.push("UpdateSequenceNumber");
    } else {
        keys.push("SetHTTPHeaders");
    }
    keys
}

/// The data plane a request addresses, from its host (`kv1.vault.azure.net` → `vault`).
pub fn data_plane(head: &RequestHead) -> Option<&'static str> {
    let host = if head.host.is_empty() {
        head.header("host")?
    } else {
        &head.host
    };
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    // Email has its own paths, so that an HMAC signature or a plain host reaches it.
    let email = head.path == "/emails:send" || head.path.starts_with("/emails/operations/");
    // SMS shares the email hosts. Elsewhere `/sms` may be a bucket or a container.
    let sms = (head.path == "/sms" || head.path.starts_with("/sms/"))
        && head.method == "POST"
        && head.query.split('&').any(|p| p.starts_with("api-version="));
    // Otherwise only App Configuration connection strings sign with HMAC.
    let hmac = head
        .header("authorization")
        .is_some_and(|a| a.starts_with("HMAC-SHA256"));
    // Key Vault is the only data plane with dotted API versions (`7.5`), so a vault reached
    // through a plain host is told apart from App Configuration, which also serves `/keys`.
    let dotted_version = head
        .query
        .split('&')
        .filter_map(|p| p.strip_prefix("api-version="))
        .any(|v| {
            let mut parts = v.split('.');
            parts
                .next()
                .is_some_and(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()))
                && parts
                    .next()
                    .is_some_and(|n| n.bytes().next().is_some_and(|b| b.is_ascii_digit()))
        });
    DATA_PLANES
        .iter()
        .find(|(suffix, _)| host.ends_with(suffix))
        .map(|(_, name)| match *name {
            "emaildata" if sms => "smsdata",
            name => name,
        })
        .or(sms.then_some("smsdata"))
        // Reached through a plain host or `*.cognitiveservices.azure.com`.
        .or(head
            .path
            .starts_with("/openai/deployments/")
            .then_some("openai"))
        .or(email.then_some("emaildata"))
        .or(hmac.then_some("appconfig"))
        .or(dotted_version.then_some("vault"))
}

/// Whether a request addresses a resource provider at tenant scope (`/providers/Microsoft.X/…`).
/// A blob client reaching a container `providers` through a plain host sends `x-ms-version`
/// and no `api-version`.
fn tenant_arm(head: &RequestHead, path: &str) -> bool {
    let mut segments = path.trim_start_matches('/').split('/');
    let providers = segments
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("providers"));
    if !providers
        || segments.next().is_some_and(|namespace| {
            !namespace.is_empty()
                && !namespace
                    .get(..10)
                    .is_some_and(|m| m.eq_ignore_ascii_case("microsoft."))
        })
    {
        return false;
    }
    let host = match head.host.is_empty() {
        true => head.header("host").unwrap_or_default(),
        false => &head.host,
    };
    host.to_ascii_lowercase().starts_with("management.")
        || (head.header("x-ms-version").is_none()
            && head.query.split('&').any(|p| p.starts_with("api-version=")))
}

/// The principal kind of a request that carries an account key instead of a token.
pub(crate) const API_KEY: &str = "apiKey";
/// The principal kind of a request the service answers without RBAC because it carries no
/// credential.
pub(crate) const NO_CREDENTIAL: &str = "noCredential";
/// The principal kind of a request signed with a function app's publishing credentials.
pub const PUBLISHING: &str = "publishingCredentials";

pub struct AzureAdapter {
    host: Host,
}

/// Authorization evaluators this cloud contributes (see `mcle-bundle`).
pub fn evaluators(host: &Host) -> Vec<Arc<dyn mcle_sdk::AuthzEvaluator>> {
    vec![Arc::new(rbac::AzureEvaluator::new(host))]
}

pub use verify::signature_layer;

pub fn adapter(host: &Host) -> Arc<dyn CloudAdapter> {
    Arc::new(AzureAdapter { host: host.clone() })
}

static RULES: &[DetectionRule] = &[
    DetectionRule::HostContains("management.azure"),
    DetectionRule::HostContains("login.microsoftonline"),
    DetectionRule::HostContains(".azure."),
    DetectionRule::HostContains(".windows.net"),
    DetectionRule::HostContains(".azconfig.io"),
    // Hosts outside `.azure.` and `.windows.net`: a proxy must not let these through.
    DetectionRule::HostSuffix(".loganalytics.io"),
    DetectionRule::HostSuffix("services.visualstudio.com"),
    DetectionRule::HostSuffix(".azurewebsites.net"),
    DetectionRule::HostSuffix(".azurecontainerapps.io"),
    DetectionRule::HostSuffix(".azurecontainer.io"),
    DetectionRule::Header("x-ms-client-request-id"),
    DetectionRule::Header("x-client-sku"),
    DetectionRule::Header("x-identity-header"),
    DetectionRule::PathPrefix("/metadata/identity/"),
    DetectionRule::PathPrefix("/metadata/endpoints"),
    DetectionRule::PathPrefix("/msi/"),
    DetectionRule::HostContains("graph.microsoft.com"),
    DetectionRule::PathPrefix("/v1.0/"),
    DetectionRule::PathPrefix("/oidc/userinfo"),
    DetectionRule::PathPattern("/*/oauth2/v2.0/authorize"),
    DetectionRule::PathPattern("/*/oauth2/v2.0/devicecode"),
    DetectionRule::PathPattern("/*/devicelogin"),
    DetectionRule::PathPrefix("/common/"),
    DetectionRule::PathPrefix("/organizations/"),
    DetectionRule::PathPrefix("/subscriptions"),
    // Terraform deletes what a template deployment made by joining an id to a trailing `/`.
    DetectionRule::PathPrefix("//subscriptions/"),
    DetectionRule::PathPrefix("/providers/Microsoft."),
    DetectionRule::PathPrefix("//providers/Microsoft."),
    DetectionRule::PathPrefix("/tenants"),
    DetectionRule::PathPrefix("/emails"),
    DetectionRule::PathPrefix("/v2.1/track"),
    DetectionRule::PathPrefix("/v2/track"),
    // Tenant-scoped Entra paths that azure-identity < 1.26 calls without any Azure header.
    DetectionRule::PathPattern("/*/v2.0/.well-known/openid-configuration"),
    DetectionRule::PathPattern("/*/oauth2/v2.0/token"),
    DetectionRule::PathPattern("/*/oauth2/token"),
    DetectionRule::PathPattern("/*/discovery/v2.0/keys"),
    DetectionRule::PathPattern("/*/discovery/keys"),
    DetectionRule::HostSuffix(".openai.azure.com"),
    DetectionRule::PathPattern("/openai/deployments/*/chat/completions"),
    DetectionRule::PathPattern("/openai/deployments/*/embeddings"),
    DetectionRule::PathPattern("/openai/deployments/*/completions"),
    DetectionRule::PathPattern("/openai/deployments/*/images/generations"),
    DetectionRule::PathPattern("/openai/deployments/*/audio/transcriptions"),
    DetectionRule::PathPattern("/openai/deployments/*/audio/translations"),
];

pub fn default_code(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::InvalidArgument => "InvalidRequestContent",
        ErrorKind::NotFound => "ResourceNotFound",
        ErrorKind::AlreadyExists | ErrorKind::Conflict => "Conflict",
        ErrorKind::Unauthenticated => "AuthenticationFailed",
        ErrorKind::AccessDenied => "AuthorizationFailed",
        ErrorKind::Throttled => "TooManyRequests",
        ErrorKind::NotImplemented => "NotImplemented",
        ErrorKind::Internal => "InternalServerError",
    }
}

pub fn path_scope(path: &str) -> (Option<String>, Option<String>) {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut sub = None;
    let mut rg = None;
    for w in segs.windows(2) {
        if w[0].eq_ignore_ascii_case("subscriptions") && sub.is_none() {
            sub = Some(w[1].to_string());
        }
        if w[0].eq_ignore_ascii_case("resourcegroups") && rg.is_none() {
            rg = Some(w[1].to_string());
        }
    }
    (sub, rg)
}

/// ARM's `AuthorizationFailed` for a missing role assignment.
fn iam_denial(err: &CloudError) -> Option<CloudError> {
    let d = err.details.get("iamDenied")?;
    let s = |k: &str| d[k].as_str().unwrap_or_default();
    let client = s("principal");
    let scope = s("resource").replace("//", "/");
    let action = match s("action").strip_prefix("{resourceType}") {
        Some(verb) => format!("{}{verb}", rbac::resource_type(&scope).unwrap_or_default()),
        None => s("action").to_string(),
    };
    if let Some(deny) = s("reason").strip_prefix("deny assignment ") {
        return Some(
            CloudError::access_denied(format!(
                "The client '{client}' with object id '{client}' has permission to perform action '{action}' on scope '{scope}'; however, the access is denied because of the deny assignment {deny}."
            ))
            .with_code("DenyAssignmentAuthorizationFailed"),
        );
    }
    Some(
        CloudError::access_denied(format!(
            "The client '{client}' with object id '{client}' does not have authorization to perform action '{}' over scope '{}' or the scope is invalid. If access was recently granted, please refresh your credentials.",
            action, scope
        ))
        .with_code("AuthorizationFailed"),
    )
}

/// Storage data planes answer an RBAC denial with their XML error.
fn storage_denial(ctx: &RequestContext) -> OpOutput {
    let code = "AuthorizationPermissionMismatch";
    OpOutput {
        status: 403,
        headers: vec![
            ("x-ms-error-code".into(), code.into()),
            ("x-ms-request-id".into(), ctx.request_id.clone()),
        ],
        body: Body::Text {
            content_type: "application/xml".into(),
            data: format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><Error><Code>{code}</Code><Message>This request is not authorized to perform this operation using this permission.\nRequestId:{}</Message></Error>",
                ctx.request_id
            ),
        },
    }
}

fn basic_user(authorization: &str) -> Option<String> {
    let value = authorization.strip_prefix("Basic ")?;
    let raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, value).ok()?;
    let text = String::from_utf8(raw).ok()?;
    text.split_once(':').map(|(id, _)| id.to_string())
}

impl CloudAdapter for AzureAdapter {
    fn cloud(&self) -> CloudId {
        CloudId::AZURE
    }

    fn normalize_head(&self, mut head: RequestHead) -> RequestHead {
        mcle_identity::verify::keep_target(&mut head.headers, &head.path, &head.query);
        head
    }

    fn detection_rules(&self) -> &'static [DetectionRule] {
        RULES
    }

    fn sandbox_hint(&self, head: &RequestHead, body: &Value) -> Option<mcle_sdk::SandboxId> {
        // Calls to the sign-in endpoints carry no credential: the client id of a registered app,
        // or the code of a device sign-in, says which sandbox they belong to.
        let query = mcle_sdk::util::parse_query(&head.query);
        let from_query = query
            .iter()
            .find(|(k, _)| k == "client_id")
            .map(|(_, v)| v.clone());
        let authorization = head.header("authorization").unwrap_or_default();
        let basic = basic_user(authorization);
        let bearer_app = bearer(authorization)
            .and_then(jwt_claims)
            .and_then(|c| c["appid"].as_str().map(str::to_string));
        let user_code = body["user_code"]
            .as_str()
            .map(|c| format!("device:{}", c.trim().to_ascii_uppercase()));
        [
            body["client_id"].as_str().map(str::to_ascii_lowercase),
            from_query.map(|c| c.to_ascii_lowercase()),
            basic,
            bearer_app,
            user_code,
        ]
        .into_iter()
        .flatten()
        .find_map(|id| mcle_engine_directory::sandbox_of(&self.host, &id))
    }

    fn route_request<'a>(&self, head: &'a RequestHead, _body: &'a Value) -> RouteRequest<'a> {
        // Data-plane clients join a base URI ending in `/` with a path starting with one.
        let extra = head.path.len() - head.path.trim_start_matches('/').len();
        let plane = data_plane(head);
        let path = &head.path[extra.saturating_sub(1)..];
        RouteRequest {
            method: &head.method,
            path,
            query_keys: if plane.is_some() {
                route_keys(head)
            } else {
                Vec::new()
            },
            target: None,
            action: None,
            // Control-plane services have no signing name, so `""` keeps a tenant-scope ARM
            // path from a data plane's catch-all routes (a blob in a container `providers`).
            service_hint: plane.or_else(|| tenant_arm(head, path).then_some("")),
        }
    }

    fn parse_body(&self, head: &RequestHead, raw: &Bytes) -> Result<Value, CloudError> {
        if raw.is_empty()
            || matches!(
                data_plane(head),
                Some("blob" | "queue" | "tables" | "cosmosdata" | "functions")
            )
        {
            return Ok(Value::Null);
        }
        let inflated;
        let raw: &[u8] = if head
            .header("content-encoding")
            .is_some_and(|e| e.eq_ignore_ascii_case("gzip"))
        {
            inflated = mcle_wire_gzip::gunzip(raw, 64 << 20).map_err(|e| {
                CloudError::invalid(format!("The request body could not be decompressed: {e}"))
                    .with_code("InvalidRequestContent")
            })?;
            &inflated
        } else {
            raw
        };
        let content_type = head.header("content-type").unwrap_or("");
        // Older Application Insights SDKs send one JSON envelope per line.
        if content_type.starts_with("application/x-json-stream") {
            let s = String::from_utf8_lossy(raw);
            return s
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(serde_json::from_str)
                .collect::<Result<Vec<Value>, _>>()
                .map(Value::Array)
                .map_err(|e| {
                    CloudError::invalid(format!("Invalid JSON line: {e}"))
                        .with_code("InvalidRequestContent")
                });
        }
        if content_type.starts_with("application/x-www-form-urlencoded") {
            let s = String::from_utf8_lossy(raw);
            return Ok(Value::Object(
                mcle_sdk::util::parse_query(&s)
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect(),
            ));
        }
        // A file upload, whose parts the service reads itself.
        if content_type.starts_with("multipart/form-data") {
            return Ok(Value::Null);
        }
        serde_json::from_slice(raw).map_err(|e| {
            CloudError::invalid(format!(
                "The request content was invalid and could not be deserialized: {e}"
            ))
            .with_code("InvalidRequestContent")
        })
    }

    fn principal(&self, head: &RequestHead) -> Principal {
        let claims = head
            .header("authorization")
            .and_then(bearer)
            .and_then(jwt_claims);
        match claims {
            Some(c) => {
                let id = ["oid", "appid", "azp", "sub"]
                    .iter()
                    .find_map(|k| c.get(*k).and_then(Value::as_str))
                    .unwrap_or("unknown")
                    .to_string();
                Principal {
                    cloud: Some(CloudId::AZURE),
                    id,
                    kind: if c.get("appid").is_some() {
                        "servicePrincipal".into()
                    } else {
                        "user".into()
                    },
                    access_key: None,
                    account: c.get("tid").and_then(Value::as_str).map(str::to_string),
                    region: None,
                    claims: c,
                }
            }
            None => {
                let mut p = Principal {
                    cloud: Some(CloudId::AZURE),
                    ..Principal::anonymous()
                };
                // A site's publishing credentials. The service behind them checks the password.
                if let Some(user) = head
                    .header("authorization")
                    .and_then(basic_user)
                    .filter(|u| u.starts_with('$'))
                {
                    p.id = user;
                    p.kind = PUBLISHING.into();
                }
                // No credential at all, where the service does not rest on RBAC: a vault answers
                // with its sign-in challenge, telemetry is accepted by instrumentation key.
                if matches!(data_plane(head), Some("vault" | "appinsightsdata"))
                    && head.header("authorization").is_none()
                {
                    p.kind = NO_CREDENTIAL.into();
                }
                // An account key: role assignments do not apply to it.
                if data_plane(head) == Some("openai") && head.header("api-key").is_some() {
                    p.kind = API_KEY.into();
                }
                p
            }
        }
    }

    fn scope(&self, head: &RequestHead, p: &Principal, _input: &OpInput) -> Scope {
        let (sub, rg) = path_scope(&head.path);
        let parse = |s: Option<&str>, d: &str| {
            s.and_then(|s| Uuid::parse_str(s).ok())
                .unwrap_or_else(|| Uuid::parse_str(d).unwrap_or_default())
        };
        Scope::Azure {
            tenant: parse(p.account.as_deref(), DEFAULT_TENANT),
            subscription: parse(sub.as_deref(), DEFAULT_SUBSCRIPTION),
            resource_group: rg,
            location: None,
        }
    }

    fn api_version(&self, head: &RequestHead) -> Option<String> {
        mcle_sdk::util::parse_query(&head.query)
            .into_iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("api-version"))
            .map(|(_, v)| v)
    }

    fn request_id_header(&self) -> &'static str {
        "x-ms-request-id"
    }

    fn render_output(&self, ctx: &RequestContext, _protocol: &str, out: OpOutput) -> OpOutput {
        out.with_header("x-ms-correlation-request-id", ctx.request_id.clone())
    }

    fn render_error(&self, ctx: &RequestContext, _protocol: &str, err: &CloudError) -> OpOutput {
        if matches!(ctx.service.as_str(), "blob" | "queue")
            && err.details.get("iamDenied").is_some()
        {
            return storage_denial(ctx);
        }
        let denied = iam_denial(err);
        let err = denied.as_ref().unwrap_or(err);
        let code = if err.code.is_empty() {
            default_code(err.kind)
        } else {
            err.code.as_str()
        };
        OpOutput {
            status: err.http_status,
            headers: vec![
                ("x-ms-error-code".into(), code.to_string()),
                ("x-ms-correlation-request-id".into(), ctx.request_id.clone()),
            ],
            body: Body::Json(json!({"error": {"code": code, "message": err.message}})),
        }
    }

    fn lro_renderer(&self) -> Option<Arc<dyn LroRenderer>> {
        Some(Arc::new(AzureLro))
    }

    fn crud_shaper(&self, protocol: &str) -> Option<Arc<dyn mcle_sdk::CrudShaper>> {
        (protocol == "arm").then(|| {
            Arc::new(shaper::AzureShaper {
                host: self.host.clone(),
            }) as Arc<dyn mcle_sdk::CrudShaper>
        })
    }

    fn env(&self, base_url: &str) -> Vec<(String, String)> {
        // Azure credential libraries require HTTPS; MCLE serves TLS on the same port.
        let https = base_url.replacen("http://", "https://", 1);
        vec![
            ("AZURE_RESOURCE_MANAGER_ENDPOINT".into(), https.clone()),
            ("AZURE_AUTHORITY_HOST".into(), https),
            ("AZURE_SUBSCRIPTION_ID".into(), DEFAULT_SUBSCRIPTION.into()),
            ("AZURE_TENANT_ID".into(), DEFAULT_TENANT.into()),
            (
                "AZURE_CLIENT_ID".into(),
                "00000000-0000-0000-0000-0000000000c1".into(),
            ),
            ("AZURE_CLIENT_SECRET".into(), "mcle".into()),
            ("AZURE_OPENAI_ENDPOINT".into(), base_url.into()),
            // Replaces a real key, so that none is sent to the emulator.
            ("AZURE_OPENAI_API_KEY".into(), "mcle".into()),
        ]
    }
}

pub struct AzureLro;

pub fn status_word(s: LroState) -> &'static str {
    match s {
        LroState::Pending | LroState::Running => "InProgress",
        LroState::Succeeded => "Succeeded",
        LroState::Failed => "Failed",
        LroState::Cancelled => "Canceled",
    }
}

pub fn lro_headers(op: &LroOperation, base_url: &str) -> Vec<(String, String)> {
    vec![
        (
            "azure-asyncoperation".into(),
            format!(
                "{base_url}/_mcle/lro/{}?cloud=azure&sandbox={}",
                op.id, op.sandbox
            ),
        ),
        (
            "location".into(),
            format!(
                "{base_url}/_mcle/lro/{}?cloud=azure&kind=location&sandbox={}",
                op.id, op.sandbox
            ),
        ),
        ("retry-after".into(), "0".into()),
    ]
}

impl LroRenderer for AzureLro {
    fn render(&self, op: &LroOperation, _base_url: &str) -> OpOutput {
        let fmt = |t: time::OffsetDateTime| t.format(&Rfc3339).unwrap_or_default();
        let mut body = json!({
            "id": op.id,
            "name": op.id,
            "status": status_word(op.state),
            "startTime": fmt(op.created),
        });
        if op.state.is_terminal() {
            body["endTime"] = Value::String(fmt(op.ready_at));
        }
        if let Some(e) = &op.error {
            body["error"] = json!({"code": if e.code.is_empty() { default_code(e.kind) } else { &e.code }, "message": e.message});
        }
        OpOutput::json(body).with_header("retry-after", "0")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn scope_from_path() {
        let (s, rg) = path_scope("/subscriptions/abc/resourcegroups/RG1/providers/X/y/z");
        assert_eq!(s.as_deref(), Some("abc"));
        assert_eq!(rg.as_deref(), Some("RG1"));
    }

    #[test]
    fn every_data_plane_host_is_detected() {
        for (suffix, service) in DATA_PLANES {
            let host = format!(
                "name{}{suffix}",
                if suffix.starts_with('.') { "" } else { "." }
            );
            let detected = RULES.iter().any(|rule| match rule {
                DetectionRule::HostSuffix(s) => host.ends_with(s),
                DetectionRule::HostContains(s) => host.contains(s),
                _ => false,
            });
            assert!(detected, "{service}: {host}");
        }
    }

    #[test]
    fn principal_from_jwt() {
        let host = mcle_core::build_host(&Default::default()).unwrap();
        let a = AzureAdapter { host };
        let tok = mcle_identity::issue_unsigned_jwt(&json!({"oid": "o-1", "tid": DEFAULT_TENANT}));
        let head = RequestHead {
            headers: vec![("authorization".into(), format!("Bearer {tok}"))],
            ..Default::default()
        };
        let p = a.principal(&head);
        assert_eq!(p.id, "o-1");
        assert_eq!(p.account.as_deref(), Some(DEFAULT_TENANT));
    }

    #[test]
    fn tenant_scope_arm_paths_are_not_data_plane_paths() {
        let head = |host: &str, query: &str, blob: bool| RequestHead {
            query: query.into(),
            headers: [("host".into(), host.into())]
                .into_iter()
                .chain(blob.then(|| ("x-ms-version".into(), "2025-01-05".into())))
                .collect(),
            ..Default::default()
        };
        let path = "/providers/Microsoft.Authorization/roleDefinitions";
        assert!(tenant_arm(&head("management.azure.com", "", false), path));
        assert!(tenant_arm(
            &head("localhost:4700", "api-version=2022-04-01", false),
            path
        ));
        assert!(!tenant_arm(&head("localhost:4700", "", true), path));
        assert!(!tenant_arm(&head("localhost:4700", "", false), path));
        assert!(!tenant_arm(
            &head("management.azure.com", "", false),
            "/providers/photo.png"
        ));
    }

    #[test]
    fn data_plane_from_host() {
        let head = |h: &str| RequestHead {
            headers: vec![("host".into(), h.into())],
            ..Default::default()
        };
        assert_eq!(data_plane(&head("KV1.vault.azure.net:443")), Some("vault"));
        assert_eq!(data_plane(&head("management.azure.com")), None);
        assert_eq!(data_plane(&head("cfg.azconfig.io")), Some("appconfig"));
        let sms = |host: &str, method: &str| {
            data_plane(&RequestHead {
                method: method.into(),
                path: "/sms".into(),
                query: "api-version=2026-01-23".into(),
                ..head(host)
            })
        };
        assert_eq!(sms("c.communication.azure.com", "POST"), Some("smsdata"));
        assert_eq!(sms("localhost:4700", "POST"), Some("smsdata"));
        assert_eq!(sms("a.blob.core.windows.net", "POST"), Some("blob"));
        assert_eq!(sms("localhost:4700", "GET"), None);
        let with_query = |q: &str| RequestHead {
            headers: vec![("host".into(), "localhost:4700".into())],
            query: q.into(),
            ..Default::default()
        };
        assert_eq!(data_plane(&with_query("api-version=7.5")), Some("vault"));
        assert_eq!(
            data_plane(&with_query("maxresults=1&api-version=7.6-preview.1")),
            Some("vault")
        );
        assert_eq!(data_plane(&with_query("api-version=2024-09-01")), None);
    }
}
