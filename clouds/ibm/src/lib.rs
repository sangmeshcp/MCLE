#![forbid(unsafe_code)]

use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use mcle_identity::{bearer, jwt_claims};
use mcle_sdk::crud::CrudResult;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::RequestHead;
use mcle_sdk::route::RouteRequest;
use mcle_sdk::traits::DetectionRule;
use mcle_sdk::{
    CloudAdapter, CloudError, CloudId, CrudRecord, CrudResource, CrudShaper, CrudTarget, CrudVerb,
    Host, OpInput, OpOutput, Principal, RequestContext, Scope,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

pub mod access;
pub mod catalog;
pub mod cbr;
pub mod databases;
pub mod hash;
pub mod records;
mod target;
pub use target::CLUSTER_KIND;
pub mod tokens;
pub mod verify;
pub mod xml;

pub const DEFAULT_ACCOUNT: &str = "6d636c65000000000000000000000000";
pub const DEFAULT_RESOURCE_GROUP: &str = "mcledefaultresourcegroup00000";
pub const DEFAULT_REGION: &str = "us-south";

pub struct IbmAdapter {
    host: Host,
}

/// Authorization evaluators this cloud contributes (see `mcle-bundle`).
pub fn evaluators(host: &Host) -> Vec<Arc<dyn mcle_sdk::AuthzEvaluator>> {
    vec![Arc::new(access::IbmEvaluator::new(host))]
}

pub use verify::signature_layer;

pub fn adapter(host: &Host) -> Arc<dyn CloudAdapter> {
    Arc::new(IbmAdapter { host: host.clone() })
}

static RULES: &[DetectionRule] = &[
    DetectionRule::HostContains("cloud.ibm"),
    DetectionRule::HostContains("bluemix"),
    DetectionRule::HostContains("appdomain.cloud"),
    DetectionRule::HostContains("icr.io"),
    DetectionRule::HostContains(".cloudant.com"),
    DetectionRule::PathPrefix("/v2/resource_instances"),
    DetectionRule::PathPrefix("/admin/topics"),
    DetectionRule::PathPrefix("/v2/topics/"),
    DetectionRule::PathPrefix("/v5/ibm/"),
    DetectionRule::PathPrefix("/v2/resource_keys"),
    DetectionRule::PathPrefix("/v1/serviceids"),
    DetectionRule::PathPrefix("/v1/apikeys"),
    DetectionRule::PathPrefix("/v1/profiles"),
    DetectionRule::PathPrefix("/v2/groups"),
    DetectionRule::PathPrefix("/v1/policies"),
    DetectionRule::PathPrefix("/v1/zones"),
    DetectionRule::PathPrefix("/apprapp/"),
    DetectionRule::PathPrefix("/v1/rules"),
    DetectionRule::PathPrefix("/v1/account_settings/"),
    DetectionRule::PathPrefix("/identity/"),
    DetectionRule::PathPrefix("/instance_identity/"),
    DetectionRule::PathPrefix("/logs/v1/"),
    DetectionRule::PathPrefix("/v1/query"),
    DetectionRule::PathPrefix("/prometheus/"),
    DetectionRule::PathPrefix("/ml/v1/"),
    DetectionRule::PathPrefix("/v2/spaces/"),
    DetectionRule::PathPrefix("/global/v2/"),
    DetectionRule::PathPrefix("/global/v1/clusters"),
];

/// `PUT /{db}/{doc_id}/{attachment}`.
fn is_attachment_put(head: &RequestHead) -> bool {
    let seg: Vec<&str> = head.path.split('/').filter(|s| !s.is_empty()).collect();
    head.method.as_str() == "PUT"
        && seg.len() >= 3
        && !seg[0].starts_with('_')
        && !seg[1].starts_with('_')
}

/// The service a request's host names, e.g. `kms` for `us-south.kms.cloud.ibm.com` and
/// `secrets-manager` for `<instance>.us-south.secrets-manager.appdomain.cloud`: the first label
/// that is not a region, an instance id or a qualifier such as `api` or `private`.
pub fn api_host(head: &RequestHead) -> Option<&str> {
    let host = if head.host.is_empty() {
        head.header("host")?
    } else {
        &head.host
    };
    let host = host.split(':').next().unwrap_or(host);
    if host.ends_with(".icr.io") || host == "icr.io" {
        return Some("icr");
    }
    if host.ends_with(".codeengine.appdomain.cloud") {
        return Some("codeengine");
    }
    if host.ends_with(".cloudantnosqldb.appdomain.cloud") || host.ends_with(".cloudant.com") {
        return Some("cloudantnosqldb");
    }
    // The first label is the instance.
    if host.ends_with(".eventstreams.cloud.ibm.com") {
        return Some("eventstreams");
    }
    let host = host
        .strip_suffix(".cloud.ibm.com")
        .or_else(|| host.strip_suffix(".appdomain.cloud"))?;
    if host.ends_with("cloud-object-storage") {
        return Some(if host.starts_with("config.") {
            "cos-config"
        } else {
            "cos"
        });
    }
    let label = host.split('.').find(|l| {
        // `tags.` is Global Tagging's host prefix, `ingest`/`ingress` are those of the
        // Monitoring and Logs ingestion endpoints (`prws` of Monitoring's remote write).
        !matches!(
            *l,
            "api" | "private" | "direct" | "public" | "tags" | "ingest" | "ingress" | "prws"
        ) && !is_region(l)
            && !(l.len() == 36 && l.matches('-').count() == 4)
    });
    // watsonx clients look their space or project up on the data platform's host.
    match label {
        Some("dataplatform" | "dai") => Some("ml"),
        l => l,
    }
}

/// The API key of an Event Streams request, which takes one in place of a token: as the
/// password of the user `token`, as the bearer token or in `X-Auth-Token`.
fn eventstreams_key(head: &RequestHead) -> Option<String> {
    if api_host(head) != Some("eventstreams")
        && !head.path.starts_with("/admin/topics")
        && !head.path.starts_with("/v2/topics/")
    {
        return None;
    }
    let key = match head.header("authorization") {
        None => head.header("x-auth-token")?.to_string(),
        Some(a) => match bearer(a) {
            Some(token) => token.to_string(),
            None => {
                let (scheme, pair) = a.split_once(' ')?;
                let pair = STANDARD
                    .decode(pair.trim())
                    .ok()
                    .filter(|_| scheme.eq_ignore_ascii_case("basic"))?;
                String::from_utf8(pair).ok()?.strip_prefix("token:")?.into()
            }
        },
    };
    (!key.is_empty()).then_some(key)
}

fn head_is_function(head: &RequestHead) -> bool {
    let host = if head.host.is_empty() {
        head.header("host").unwrap_or("")
    } else {
        &head.host
    };
    host.split(':')
        .next()
        .unwrap_or("")
        .ends_with(".codeengine.appdomain.cloud")
}

pub(crate) fn is_region(label: &str) -> bool {
    let mut parts = label.split('-');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (
            Some("us" | "eu" | "jp" | "au" | "ca" | "br" | "in"),
            Some(_),
            None
        )
    )
}

/// The fields of a `multipart/form-data` body: parts sent as `application/json` are parsed,
/// the rest are kept as text.
fn multipart(content_type: &str, raw: &[u8]) -> Result<Value, CloudError> {
    let boundary = content_type
        .split(';')
        .find_map(|p| p.trim().strip_prefix("boundary="))
        .map(|b| b.trim_matches('"'))
        .ok_or_else(|| CloudError::invalid("multipart body without a boundary"))?;
    let body = String::from_utf8_lossy(raw);
    let mut out = serde_json::Map::new();
    for part in body.split(&format!("--{boundary}")).skip(1) {
        if part.starts_with("--") {
            break;
        }
        let part = part.strip_prefix("\r\n").unwrap_or(part);
        let Some((headers, value)) = part.split_once("\r\n\r\n") else {
            continue;
        };
        let value = value.strip_suffix("\r\n").unwrap_or(value);
        let lower = headers.to_ascii_lowercase();
        let Some(name) = headers
            .split(';')
            .find_map(|h| h.trim().strip_prefix("name="))
            .map(|n| n.split("\r\n").next().unwrap_or(n).trim_matches('"'))
        else {
            continue;
        };
        let v = if lower.contains("content-type: application/json") {
            serde_json::from_str(value)
                .map_err(|e| CloudError::invalid(format!("Invalid JSON in part {name}: {e}")))?
        } else {
            Value::String(value.to_string())
        };
        out.insert(name.to_string(), v);
    }
    Ok(Value::Object(out))
}

pub fn default_code(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::InvalidArgument => "bad_request",
        ErrorKind::NotFound => "not_found",
        ErrorKind::AlreadyExists | ErrorKind::Conflict => "conflict",
        ErrorKind::Unauthenticated => "not_authenticated",
        ErrorKind::AccessDenied => "forbidden",
        ErrorKind::Throttled => "too_many_requests",
        ErrorKind::NotImplemented => "not_implemented",
        ErrorKind::Internal => "internal_error",
    }
}

pub fn ts(t: time::OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

impl CloudAdapter for IbmAdapter {
    fn cloud(&self) -> CloudId {
        CloudId::IBM
    }

    fn detection_rules(&self) -> &'static [DetectionRule] {
        RULES
    }

    fn route_request<'a>(&self, head: &'a RequestHead, _body: &'a Value) -> RouteRequest<'a> {
        RouteRequest {
            method: &head.method,
            path: &head.path,
            query_keys: Vec::new(),
            target: None,
            action: None,
            service_hint: api_host(head),
        }
    }

    fn parse_body(&self, head: &RequestHead, raw: &Bytes) -> Result<Value, CloudError> {
        if head
            .header("content-encoding")
            .is_some_and(|e| e.eq_ignore_ascii_case("gzip"))
            && api_host(head) != Some("cos")
        {
            let plain = mcle_wire_gzip::gunzip(raw, 64 << 20)
                .map_err(|e| CloudError::invalid(format!("Invalid gzip body: {e}")))?;
            let mut head = head.clone();
            head.headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case("content-encoding"));
            return self.parse_body(&head, &Bytes::from(plain));
        }
        if raw.is_empty() || api_host(head) == Some("codeengine") && head_is_function(head) {
            return Ok(Value::Null);
        }
        // Cloudant attachments are opaque whatever their content type.
        if api_host(head) == Some("cloudantnosqldb") && is_attachment_put(head) {
            return Ok(Value::Null);
        }
        // S3 bodies are XML documents or object data, which services read from the raw bytes.
        if api_host(head) == Some("cos") {
            return Ok(xml::parse(raw).unwrap_or(Value::Null));
        }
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
        let ct = head.header("content-type").unwrap_or("");
        // Prometheus remote write: services decode the raw snappy-compressed protobuf.
        if ct.starts_with("application/x-protobuf") {
            return Ok(Value::Null);
        }
        if ct.starts_with("multipart/form-data") {
            return multipart(ct, raw);
        }
        if ct.contains("xml") || raw.first() == Some(&b'<') {
            return xml::parse(raw).map_err(|e| CloudError::invalid(format!("Invalid XML: {e}")));
        }
        serde_json::from_slice(raw).map_err(|e| CloudError::invalid(format!("Invalid JSON: {e}")))
    }

    fn principal(&self, head: &RequestHead) -> Principal {
        let token = head.header("authorization").and_then(bearer);
        let claims = token.and_then(jwt_claims).or_else(|| {
            let key = eventstreams_key(head)?;
            let iam_id =
                access::apikey_owner(&self.host, &key).unwrap_or_else(|| tokens::service_id(&key));
            Some(json!({
                "iam_id": iam_id, "sub_type": "ServiceId", "account": {"bss": DEFAULT_ACCOUNT},
            }))
        });
        match claims {
            Some(c) => Principal {
                cloud: Some(CloudId::IBM),
                id: c
                    .get("iam_id")
                    .or(c.get("sub"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                kind: c
                    .get("sub_type")
                    .and_then(Value::as_str)
                    .unwrap_or("user")
                    .to_string(),
                access_key: None,
                account: c
                    .pointer("/account/bss")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                region: None,
                claims: c,
            },
            None => Principal {
                cloud: Some(CloudId::IBM),
                ..Principal::anonymous()
            },
        }
    }

    fn scope(&self, _head: &RequestHead, p: &Principal, input: &OpInput) -> Scope {
        Scope::Ibm {
            account: p.account.clone().unwrap_or_else(|| DEFAULT_ACCOUNT.into()),
            resource_group: input
                .body_str("resource_group")
                .or(input.query("resource_group_id"))
                .unwrap_or(DEFAULT_RESOURCE_GROUP)
                .to_string(),
            region: input
                .body_str("target")
                .unwrap_or(DEFAULT_REGION)
                .to_string(),
        }
    }

    fn api_version(&self, head: &RequestHead) -> Option<String> {
        mcle_sdk::util::parse_query(&head.query)
            .into_iter()
            .find(|(k, _)| k == "version")
            .map(|(_, v)| v)
    }

    fn request_id_header(&self) -> &'static str {
        "x-request-id"
    }

    fn render_error(&self, ctx: &RequestContext, protocol: &str, err: &CloudError) -> OpOutput {
        let denied = err.details.get("iamDenied").map(|_| {
            if protocol == "ibmS3" {
                CloudError::access_denied("Access Denied").with_code("AccessDenied")
            } else {
                CloudError::access_denied("You are not authorized to perform this action.")
                    .with_code("forbidden")
            }
        });
        let err = denied.as_ref().unwrap_or(err);
        let code = if err.code.is_empty() {
            default_code(err.kind)
        } else {
            err.code.as_str()
        };
        if protocol == "ibmS3" {
            return xml::output(
                err.http_status,
                "Error",
                &json!({"Code": code, "Message": err.message, "RequestId": ctx.request_id}),
            )
            .with_header("x-amz-request-id", ctx.request_id.to_string());
        }
        if ctx.service == "eventstreams" {
            let kafka = err.details["kafka"].as_u64().unwrap_or(0);
            return OpOutput::json_status(
                err.http_status,
                json!({
                    "error_code": u64::from(err.http_status) * 100 + kafka,
                    "message": err.message,
                    "incident_id": ctx.request_id,
                }),
            )
            .with_header("x-global-transaction-id", ctx.request_id.clone());
        }
        OpOutput::json_status(
            err.http_status,
            json!({
                "errors": [{"code": code, "message": err.message, "more_info": "https://github.com/sangmeshcp/MCLE/blob/main/STATUS.md"}],
                "trace": ctx.request_id,
                "status_code": err.http_status,
                "message": err.message,
            }),
        )
    }

    fn crud_shaper(&self, protocol: &str) -> Option<Arc<dyn CrudShaper>> {
        (protocol == "ibmRest").then(|| {
            Arc::new(IbmShaper {
                host: self.host.clone(),
            }) as Arc<dyn CrudShaper>
        })
    }

    fn env(&self, base_url: &str) -> Vec<(String, String)> {
        vec![
            ("IBMCLOUD_API_KEY".into(), "mcle".into()),
            ("IAM_URL".into(), base_url.into()),
            ("RESOURCE_CONTROLLER_URL".into(), base_url.into()),
            ("RESOURCE_CONTROLLER_AUTH_TYPE".into(), "iam".into()),
            ("RESOURCE_CONTROLLER_APIKEY".into(), "mcle".into()),
            ("RESOURCE_CONTROLLER_AUTH_URL".into(), base_url.into()),
            (
                "IBMCLOUD_CS_API_ENDPOINT".into(),
                format!("{base_url}/global"),
            ),
        ]
    }
}

pub struct IbmShaper {
    host: Host,
}

fn guid_of(id: &str) -> String {
    if id.starts_with("crn:") {
        id.split(':').nth(7).unwrap_or(id).to_string()
    } else {
        id.to_string()
    }
}

impl IbmShaper {
    fn view(&self, rec: &CrudRecord) -> Value {
        let mut b = rec.body.clone();
        if let Some(o) = b.as_object_mut() {
            o.insert("created_at".into(), Value::String(ts(rec.created)));
            o.insert("updated_at".into(), Value::String(ts(rec.updated)));
        }
        b
    }
}

impl CrudShaper for IbmShaper {
    fn target(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        verb: CrudVerb,
        input: &OpInput,
    ) -> Result<CrudTarget, CloudError> {
        let account = match &ctx.scope {
            Scope::Ibm { account, .. } => account.clone(),
            _ => DEFAULT_ACCOUNT.into(),
        };
        let parent = format!("{account}/");
        match verb {
            CrudVerb::List => Ok(CrudTarget {
                id: String::new(),
                name: String::new(),
                parent,
            }),
            CrudVerb::Create => {
                let name = input
                    .body_str(res.hint("name_field").unwrap_or("name"))
                    .ok_or_else(|| CloudError::invalid("name is required"))?
                    .to_string();
                let guid = self.host.ids.uuid().to_string();
                Ok(CrudTarget {
                    id: guid,
                    name,
                    parent,
                })
            }
            _ => {
                let raw = input
                    .param(res.hint("id_param").unwrap_or("id"))
                    .ok_or_else(|| CloudError::invalid("id is required"))?;
                Ok(CrudTarget {
                    id: guid_of(raw),
                    name: raw.to_string(),
                    parent,
                })
            }
        }
    }

    fn create_body(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        t: &CrudTarget,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (account, rg, region) = match &ctx.scope {
            Scope::Ibm {
                account,
                resource_group,
                region,
            } => (account.clone(), resource_group.clone(), region.clone()),
            _ => (
                DEFAULT_ACCOUNT.into(),
                DEFAULT_RESOURCE_GROUP.into(),
                DEFAULT_REGION.into(),
            ),
        };
        let svc = res.hint("crn_service").unwrap_or("mcle");
        let crn = format!(
            "crn:v1:bluemix:public:{svc}:{region}:a/{account}:{}:{}:",
            t.id,
            res.hint("crn_type").unwrap_or("")
        );
        let mut body: Map<String, Value> = input.body.as_object().cloned().unwrap_or_default();
        let prefix = res.hint("url_prefix").unwrap_or("/v2/resources");
        for (k, v) in [
            ("id", Value::String(crn.clone())),
            ("guid", Value::String(t.id.clone())),
            ("crn", Value::String(crn.clone())),
            ("url", Value::String(format!("{prefix}/{}", t.id))),
            ("name", Value::String(t.name.clone())),
            ("account_id", Value::String(account.clone())),
            ("resource_group_id", Value::String(rg.clone())),
            ("region_id", Value::String(region.clone())),
            ("state", Value::String("active".into())),
            (
                "type",
                Value::String(res.hint("type_value").unwrap_or("service_instance").into()),
            ),
            ("created_by", Value::String(ctx.principal.id.clone())),
            ("locked", Value::Bool(false)),
            (
                "last_operation",
                json!({"type": "create", "state": "succeeded", "async": false}),
            ),
        ] {
            body.insert(k.into(), v);
        }
        body.remove("resource_group");
        body.remove("target");
        Ok(Value::Object(body))
    }

    fn update_body(
        &self,
        _ctx: &RequestContext,
        _res: &CrudResource,
        existing: &CrudRecord,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let mut body = existing.body.clone();
        if let (Some(dst), Some(src)) = (body.as_object_mut(), input.body.as_object()) {
            for (k, v) in src {
                if !matches!(k.as_str(), "id" | "guid" | "crn" | "url") {
                    dst.insert(k.clone(), v.clone());
                }
            }
            dst.insert(
                "last_operation".into(),
                json!({"type": "update", "state": "succeeded", "async": false}),
            );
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
        Ok(match result {
            CrudResult::One { record, created } => OpOutput::json_status(
                if created && verb == CrudVerb::Create {
                    201
                } else {
                    200
                },
                self.view(record),
            ),
            CrudResult::Many(recs) => {
                let items: Vec<Value> = recs.iter().map(|r| self.view(r)).collect();
                OpOutput::json(
                    json!({"rows_count": items.len(), "next_url": Value::Null, res.hint("list_field").unwrap_or("resources"): items}),
                )
            }
            CrudResult::Deleted(_) => OpOutput::empty(204),
        })
    }

    fn not_found(&self, res: &CrudResource, t: &CrudTarget) -> CloudError {
        CloudError::not_found(format!(
            "The {} with ID {} was not found.",
            res.type_name, t.name
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn host_names_service() {
        let hint = |h: &str| {
            let head = RequestHead {
                host: h.into(),
                ..RequestHead::default()
            };
            api_host(&head).map(str::to_string)
        };
        assert_eq!(hint("us-south.kms.cloud.ibm.com").as_deref(), Some("kms"));
        for (host, service) in [
            (
                "tags.global-search-tagging.cloud.ibm.com",
                "global-search-tagging",
            ),
            (
                "0f5e1c8a-2b3d-4e5f-8a9b-0c1d2e3f4a5b.ingress.us-south.logs.cloud.ibm.com",
                "logs",
            ),
            ("ingest.us-south.monitoring.cloud.ibm.com", "monitoring"),
            (
                "ingest.prws.us-south.monitoring.cloud.ibm.com",
                "monitoring",
            ),
            ("api.metadata.cloud.ibm.com", "metadata"),
        ] {
            assert_eq!(hint(host).as_deref(), Some(service), "{host}");
        }
        assert_eq!(
            hint("s3.private.us-south.cloud-object-storage.appdomain.cloud").as_deref(),
            Some("cos")
        );
        assert_eq!(
            hint("config.cloud-object-storage.cloud.ibm.com").as_deref(),
            Some("cos-config")
        );
        let form = "--b\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nhook\r\n--b\r\n\
            Content-Disposition: form-data; name=\"config\"\r\nContent-Type: application/json\r\n\r\n{\"a\":1}\r\n--b--\r\n";
        let v = multipart("multipart/form-data; boundary=b", form.as_bytes()).unwrap();
        assert_eq!(v, serde_json::json!({"name": "hook", "config": {"a": 1}}));
        assert_eq!(
            hint("api.us-south.codeengine.cloud.ibm.com").as_deref(),
            Some("codeengine")
        );
        assert_eq!(
            hint("0f5e1c8a-2b3d-4e5f-8a9b-0c1d2e3f4a5b.us-south.secrets-manager.appdomain.cloud")
                .as_deref(),
            Some("secrets-manager")
        );
        assert_eq!(hint("iam.cloud.ibm.com").as_deref(), Some("iam"));
        assert_eq!(
            hint("acct-bluemix.cloudantnosqldb.appdomain.cloud").as_deref(),
            Some("cloudantnosqldb")
        );
        assert_eq!(hint("us.icr.io").as_deref(), Some("icr"));
        assert_eq!(hint("127.0.0.1"), None);
    }

    #[test]
    fn crn_guid() {
        assert_eq!(
            guid_of("crn:v1:bluemix:public:svc:us-south:a/acc:1234::"),
            "1234"
        );
        assert_eq!(guid_of("1234"), "1234");
    }
}
