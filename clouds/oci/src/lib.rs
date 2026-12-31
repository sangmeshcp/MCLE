#![forbid(unsafe_code)]

use bytes::Bytes;
use mcle_identity::parse_oci_signature;
use mcle_sdk::crud::CrudResult;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::RequestHead;
use mcle_sdk::traits::DetectionRule;
use mcle_sdk::{
    CloudAdapter, CloudError, CloudId, CrudRecord, CrudResource, CrudShaper, CrudTarget, CrudVerb,
    Host, LroOperation, LroRenderer, LroState, OpInput, OpOutput, Principal, RequestContext,
    SandboxId, Scope,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub mod conditions;
pub mod hash;
pub mod identity;
pub mod ocid;
pub mod principals;
pub mod secrets;
pub mod statement;
pub mod verify;

pub const DEFAULT_TENANCY: &str = "ocid1.tenancy.oc1..mcle";
pub const DEFAULT_REGION: &str = "us-ashburn-1";
pub const DEFAULT_NAMESPACE: &str = "mcle";

pub struct OciAdapter {
    host: Host,
}

/// Authorization evaluators this cloud contributes (see `mcle-bundle`).
pub fn evaluators(host: &Host) -> Vec<Arc<dyn mcle_sdk::AuthzEvaluator>> {
    vec![Arc::new(identity::OciEvaluator::new(host))]
}

pub use verify::signature_layer;

pub fn adapter(host: &Host) -> Arc<dyn CloudAdapter> {
    Arc::new(OciAdapter { host: host.clone() })
}

static RULES: &[DetectionRule] = &[
    DetectionRule::HostContains(".oci."),
    DetectionRule::HostContains("oraclecloud"),
    DetectionRule::AuthPrefix("Signature "),
    DetectionRule::Header("opc-client-info"),
    DetectionRule::PathPrefix("/n/"),
    DetectionRule::PathPrefix("/p/mclepar-"),
    DetectionRule::PathPrefix("/20181201/subscriptions/"),
    DetectionRule::PathPrefix("/20160918/"),
    DetectionRule::PathPrefix("/20231130/actions/"),
    DetectionRule::PathPrefix("/opc/"),
    DetectionRule::PathPrefix("/v1/x509"),
];

pub fn default_code(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::InvalidArgument => "InvalidParameter",
        ErrorKind::NotFound => "NotAuthorizedOrNotFound",
        ErrorKind::AlreadyExists | ErrorKind::Conflict => "Conflict",
        ErrorKind::Unauthenticated => "NotAuthenticated",
        ErrorKind::AccessDenied => "NotAuthorizedOrNotFound",
        ErrorKind::Throttled => "TooManyRequests",
        ErrorKind::NotImplemented => "NotImplemented",
        ErrorKind::Internal => "InternalServerError",
    }
}

/// RFC 3339 in UTC with milliseconds, as OCI writes times: `2030-01-01T00:00:00.000Z`.
pub fn ts(t: time::OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.millisecond()
    )
}

/// The one compartment all posted metrics are for. A mixed batch names none, so only a policy
/// on the tenancy allows it.
fn metric_compartment(body: &Value) -> Option<String> {
    let mut all = body["metricData"]
        .as_array()?
        .iter()
        .map(|m| m["compartmentId"].as_str());
    let first = all.next()??;
    all.all(|c| c == Some(first)).then(|| first.to_string())
}

impl CloudAdapter for OciAdapter {
    fn cloud(&self) -> CloudId {
        CloudId::OCI
    }

    fn normalize_head(&self, mut head: RequestHead) -> RequestHead {
        mcle_identity::verify::keep_target(&mut head.headers, &head.path, &head.query);
        head
    }

    fn detection_rules(&self) -> &'static [DetectionRule] {
        RULES
    }

    fn parse_body(&self, head: &RequestHead, raw: &Bytes) -> Result<Value, CloudError> {
        if raw.is_empty()
            || is_object_data(&head.method, &head.path)
            || head.path.contains("/actions/submitRawEmail")
            || head
                .path
                .split('?')
                .next()
                .unwrap_or_default()
                .ends_with("/actions/invoke")
        {
            return Ok(Value::Null);
        }
        serde_json::from_slice(raw).map_err(|e| {
            CloudError::invalid(format!("Malformed JSON: {e}")).with_code("InvalidParameter")
        })
    }

    fn sandbox_hint(&self, head: &RequestHead, _body: &Value) -> Option<SandboxId> {
        let token = head.path.strip_prefix("/p/mclepar-").or_else(|| {
            let query = head.query.split('&');
            query
                .into_iter()
                .find_map(|p| p.strip_prefix("token=mclesub-"))
        });
        token.and_then(token_sandbox)
    }

    fn principal(&self, head: &RequestHead) -> Principal {
        let key = head.header("authorization").and_then(parse_oci_signature);
        let token = key.as_ref().and_then(|k| k.tenancy.strip_prefix("ST$"));
        if let Some((sub, tenancy, ptype)) = token.and_then(principals::from_security_token) {
            return Principal {
                cloud: Some(CloudId::OCI),
                id: sub,
                kind: ptype,
                access_key: None,
                account: Some(tenancy),
                region: None,
                claims: token
                    .and_then(mcle_identity::jwt_claims)
                    .unwrap_or(Value::Null),
            };
        }
        match key {
            Some(k) => Principal {
                cloud: Some(CloudId::OCI),
                id: if k.user.is_empty() {
                    k.tenancy.clone()
                } else {
                    k.user.clone()
                },
                kind: "user".into(),
                access_key: Some(k.fingerprint),
                account: Some(k.tenancy),
                region: None,
                claims: Value::Null,
            },
            None => Principal {
                cloud: Some(CloudId::OCI),
                ..Principal::anonymous()
            },
        }
    }

    fn scope(&self, head: &RequestHead, p: &Principal, input: &OpInput) -> Scope {
        let region = head
            .host
            .split('.')
            .find(|s| s.contains('-') && s.chars().last().is_some_and(|c| c.is_ascii_digit()))
            .unwrap_or(DEFAULT_REGION)
            .to_string();
        let tenancy = p.account.clone().unwrap_or_else(|| DEFAULT_TENANCY.into());
        let compartment = input
            .query("compartmentId")
            .map(str::to_string)
            .or_else(|| input.body_str("compartmentId").map(str::to_string))
            // Email submissions name it on the sender, or in a header for raw messages.
            .or_else(|| {
                input.body["sender"]["compartmentId"]
                    .as_str()
                    .or_else(|| input.header("compartment-id"))
                    .map(str::to_string)
            })
            .or_else(|| metric_compartment(&input.body))
            .unwrap_or_else(|| tenancy.clone());
        Scope::Oci {
            tenancy,
            compartment,
            region,
        }
    }

    fn api_version(&self, head: &RequestHead) -> Option<String> {
        let first = head.path.trim_start_matches('/').split('/').next()?;
        (first.len() == 8 && first.bytes().all(|b| b.is_ascii_digit())).then(|| first.to_string())
    }

    fn request_id_header(&self) -> &'static str {
        "opc-request-id"
    }

    fn render_error(&self, _ctx: &RequestContext, _protocol: &str, err: &CloudError) -> OpOutput {
        // OCI does not reveal whether a resource exists to a caller without access.
        let denied = err.details.get("iamDenied").map(|_| {
            CloudError::access_denied("Authorization failed or requested resource not found.")
                .with_code("NotAuthorizedOrNotFound")
                .with_status(404)
        });
        let err = denied.as_ref().unwrap_or(err);
        let code = if err.code.is_empty() {
            default_code(err.kind)
        } else {
            err.code.as_str()
        };
        OpOutput::json_status(
            err.http_status,
            json!({"code": code, "message": err.message}),
        )
    }

    fn lro_renderer(&self) -> Option<Arc<dyn LroRenderer>> {
        Some(Arc::new(OciLro))
    }

    fn crud_shaper(&self, protocol: &str) -> Option<Arc<dyn CrudShaper>> {
        (protocol == "ociRest").then(|| {
            Arc::new(OciShaper {
                host: self.host.clone(),
            }) as Arc<dyn CrudShaper>
        })
    }

    fn env(&self, base_url: &str) -> Vec<(String, String)> {
        vec![
            ("OCI_SERVICE_ENDPOINT".into(), base_url.into()),
            ("OCI_TENANCY".into(), DEFAULT_TENANCY.into()),
            ("OCI_REGION".into(), DEFAULT_REGION.into()),
            ("OCI_NAMESPACE".into(), DEFAULT_NAMESPACE.into()),
            ("OCI_METADATA_BASE_URL".into(), format!("{base_url}/opc/v2")),
        ]
    }
}

pub struct OciLro;

impl LroRenderer for OciLro {
    fn render(&self, op: &LroOperation, _base: &str) -> OpOutput {
        let status = match op.state {
            LroState::Pending => "ACCEPTED",
            LroState::Running => "IN_PROGRESS",
            LroState::Succeeded => "SUCCEEDED",
            LroState::Failed => "FAILED",
            LroState::Cancelled => "CANCELED",
        };
        OpOutput::json(json!({
            "id": op.id,
            "status": status,
            "percentComplete": if op.state.is_terminal() { 100.0 } else { 0.0 },
            "timeAccepted": ts(op.created),
            "resources": op.resource.iter().map(|r| json!({"identifier": r})).collect::<Vec<_>>(),
        }))
        .with_header("opc-work-request-id", op.id.clone())
    }
}

pub struct OciShaper {
    host: Host,
}

impl OciShaper {
    fn view(&self, rec: &CrudRecord, res: &CrudResource) -> Value {
        let mut b = rec.body.clone();
        if let (Some(o), Some(f)) = (b.as_object_mut(), res.hint("time_field")) {
            o.insert(f.into(), Value::String(ts(rec.created)));
        }
        if let Some(o) = b.as_object_mut() {
            o.insert("etag".into(), Value::String(etag(rec)));
        }
        b
    }
}

fn etag(rec: &CrudRecord) -> String {
    format!("{:x}-{}", rec.created.unix_timestamp(), rec.generation)
}

impl CrudShaper for OciShaper {
    fn target(
        &self,
        _ctx: &RequestContext,
        res: &CrudResource,
        verb: CrudVerb,
        input: &OpInput,
    ) -> Result<CrudTarget, CloudError> {
        let parent = res
            .hint("parent_param")
            .and_then(|p| input.param(p))
            .unwrap_or("")
            .to_string();
        let compartment = input
            .query("compartmentId")
            .or_else(|| input.body_str("compartmentId"))
            .unwrap_or("");
        let name = match verb {
            CrudVerb::List => {
                if compartment.is_empty() {
                    return Err(CloudError::invalid("compartmentId is required")
                        .with_code("MissingParameter"));
                }
                return Ok(CrudTarget {
                    id: String::new(),
                    name: String::new(),
                    parent: format!("{parent}/{compartment}/"),
                });
            }
            CrudVerb::Create => input
                .body_str(res.hint("name_field").unwrap_or("name"))
                .ok_or_else(|| {
                    CloudError::invalid("name is required").with_code("MissingParameter")
                })?
                .to_string(),
            _ => input
                .param(res.hint("name_param").unwrap_or("name"))
                .ok_or_else(|| CloudError::invalid("name is required"))?
                .to_string(),
        };
        Ok(CrudTarget {
            id: format!("{parent}/{name}"),
            name,
            parent: format!("{parent}/{compartment}/"),
        })
    }

    fn create_body(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        t: &CrudTarget,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let mut body: Map<String, Value> = res
            .hint("defaults")
            .and_then(|d| serde_json::from_str::<Value>(d).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if let Some(o) = input.body.as_object() {
            for (k, v) in o {
                body.insert(k.clone(), v.clone());
            }
        }
        if let Some(f) = res.hint("parent_field") {
            let p = t.id.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
            body.insert(f.into(), Value::String(p.into()));
        }
        if let Some(f) = res.hint("created_by_field") {
            body.insert(f.into(), Value::String(ctx.principal.id.clone()));
        }
        if let Some(f) = res.hint("lifecycle_field") {
            body.insert(f.into(), Value::String("ACTIVE".into()));
        }
        let region = match &ctx.scope {
            Scope::Oci { region, .. } => region.clone(),
            _ => DEFAULT_REGION.into(),
        };
        let ty = res.hint("ocid_type").unwrap_or(res.type_name);
        body.insert(
            "id".into(),
            Value::String(format!("ocid1.{ty}.oc1.{region}.{}", self.host.ids.hex(60))),
        );
        for k in ["freeformTags", "definedTags"] {
            body.entry(k).or_insert_with(|| json!({}));
        }
        Ok(Value::Object(body))
    }

    fn render(
        &self,
        _ctx: &RequestContext,
        res: &CrudResource,
        _verb: CrudVerb,
        result: CrudResult<'_>,
    ) -> Result<OpOutput, CloudError> {
        Ok(match result {
            CrudResult::One { record, .. } => {
                OpOutput::json(self.view(record, res)).with_header("etag", etag(record))
            }
            CrudResult::Many(recs) => OpOutput::json(Value::Array(
                recs.iter().map(|r| self.view(r, res)).collect(),
            )),
            CrudResult::Deleted(_) => OpOutput::empty(204),
        })
    }

    fn not_found(&self, res: &CrudResource, t: &CrudTarget) -> CloudError {
        let code = res
            .hint("not_found_code")
            .unwrap_or("NotAuthorizedOrNotFound");
        CloudError::not_found(format!(
            "Either the {} named '{}' does not exist or you are not authorized to access it",
            res.type_name, t.name
        ))
        .with_code(code)
    }

    fn already_exists(&self, res: &CrudResource, t: &CrudTarget) -> CloudError {
        let code = res.hint("exists_code").unwrap_or("Conflict");
        CloudError::already_exists(format!(
            "Either the {} '{}' already exists or you are not authorized to create it",
            res.type_name, t.name
        ))
        .with_code(code)
    }
}

/// The sandbox a token made for an unsigned URL (`<sandbox hex>-<secret>…`) names: a
/// pre-authenticated request's or a subscription confirmation's.
fn token_sandbox(token: &str) -> Option<SandboxId> {
    let hex = token.split('-').next()?;
    let bytes = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok().map(SandboxId)
}

/// Object Storage object and multipart-part paths, whose bodies are object data, not JSON.
/// Object bytes: any body under `/o/`, and upload parts (`PUT /u/{object}`). Other multipart
/// upload requests carry JSON.
fn is_object_data(method: &str, path: &str) -> bool {
    let mut segs = path.trim_start_matches('/').split('/').peekable();
    // A pre-authenticated request's URL has the object's path after its token.
    if segs.next_if_eq(&"p").is_some() {
        segs.next();
    }
    if segs.next() != Some("n") || segs.nth(1) != Some("b") {
        return false;
    }
    match segs.nth(1) {
        Some("o") => true,
        Some("u") => method.eq_ignore_ascii_case("PUT") && segs.next().is_some(),
        _ => false,
    }
}
