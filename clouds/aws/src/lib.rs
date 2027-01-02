#![forbid(unsafe_code)]

pub mod amis;
pub mod apigw;
pub mod apigw_domains;
pub mod appconfig;
pub mod appsync;
mod arn;
pub mod authz;
pub mod bedrock;
pub mod cbor;
pub mod cloudfront;
pub mod egress;
pub mod es;
pub mod eventstream;
pub mod federation;
pub mod grants;
pub mod http_event;
pub mod json_schema;
pub mod keys;
pub mod managed;
pub mod mfa;
pub mod openapi;
pub mod orgs;
pub mod outbound;
pub mod partiql;
pub mod permission;
pub mod query;
pub mod sdkops;
pub mod ses;
pub mod sessions;
pub mod shaper;
pub mod streams;
pub mod targets;
pub mod template;
pub mod template_yaml;
pub mod verify;
pub mod websocket;
pub mod workload;
pub mod xml;

pub use mcle_s3::{chunked, md5};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use bytes::Bytes;
use mcle_identity::parse_sigv4;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::RequestHead;
use mcle_sdk::traits::{DetectionRule, RouteRequest};
use mcle_sdk::util::parse_query;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CloudId, CrudShaper, Host, OpInput, OpOutput, Principal,
    RequestContext, SandboxId, Scope,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub use shaper::AwsShaper;

/// Whether `arn` names a region or account other than the request's, so it cannot be a local
/// resource. ARN fields left empty (S3, API Gateway, global services) match any scope.
pub fn foreign_arn(scope: &Scope, arn: &str) -> bool {
    let Scope::Aws { account, region } = scope else {
        return false;
    };
    let mut parts = arn.splitn(6, ':');
    if parts.next() != Some("arn") {
        return false;
    }
    let differs = |part: Option<&str>, own: &str| part.is_some_and(|p| !p.is_empty() && p != own);
    differs(parts.nth(2), region) || differs(parts.next(), account)
}

pub struct AwsAdapter {
    host: Host,
}

/// Authorization evaluators this cloud contributes (see `mcle-bundle`).
pub fn evaluators(host: &Host) -> Vec<Arc<dyn mcle_sdk::AuthzEvaluator>> {
    vec![Arc::new(authz::AwsEvaluator::new(host))]
}

pub use verify::signature_layer;

pub fn adapter(host: &Host) -> Arc<dyn CloudAdapter> {
    Arc::new(AwsAdapter { host: host.clone() })
}

static RULES: &[DetectionRule] = &[
    DetectionRule::HostSuffix(".amazonaws.com"),
    DetectionRule::HostContains(".amazonaws."),
    DetectionRule::HostContains(".execute-api."),
    DetectionRule::AuthPrefix("AWS4-HMAC-SHA256"),
    DetectionRule::Header("x-amz-target"),
    DetectionRule::PathPrefix("/latest/"),
    DetectionRule::PathPrefix(apigw::PREFIX),
    DetectionRule::PathPrefix(es::PREFIX),
    DetectionRule::HostContains(".es.localhost"),
    DetectionRule::PathPrefix(CFN_RESPONSE),
    DetectionRule::HostContains(".cloudfront.net"),
    DetectionRule::HostContains(".cloudfront.localhost"),
    DetectionRule::PathPrefix(cloudfront::PREFIX),
];

const COPY_SOURCE: &str = "x-amz-copy-source";
/// Query keys that have their own `PUT` route on an object.
const OBJECT_SUBRESOURCES: [&str; 6] = [
    "acl",
    "encryption",
    "legal-hold",
    "renameObject",
    "retention",
    "tagging",
];

/// Path of the one-time URLs that custom resource handlers answer CloudFormation on.
const CFN_RESPONSE: &str = "/_aws-cfn-response/";

pub fn default_code(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::InvalidArgument => "ValidationException",
        ErrorKind::NotFound => "ResourceNotFoundException",
        ErrorKind::AlreadyExists => "ResourceExistsException",
        ErrorKind::Conflict => "ConflictException",
        ErrorKind::Unauthenticated => "UnrecognizedClientException",
        ErrorKind::AccessDenied => "AccessDeniedException",
        ErrorKind::Throttled => "ThrottlingException",
        ErrorKind::NotImplemented => "NotImplementedException",
        ErrorKind::Internal => "InternalFailure",
    }
}

/// The error AWS returns when IAM denies a request (`AccessDenied` for query/XML protocols).
fn iam_denial(err: &CloudError, protocol: &str, ctx: &RequestContext) -> Option<CloudError> {
    let d = err.details.get("iamDenied")?;
    let s = |k: &str| d[k].as_str().unwrap_or_default();
    let service = ctx.service.as_str();
    let reason = s("reason");
    let why = if let Some(r) = reason.strip_prefix("explicit deny") {
        format!(" with an explicit deny{r}")
    } else if reason.is_empty() {
        String::new()
    } else {
        format!(" because {reason}")
    };
    let (action, mut resource) = (s("action"), s("resource"));
    // What is no ARN was judged as any role.
    if action == "iam:PassRole" && !resource.starts_with("arn:") {
        resource = "role/*";
    }
    let code = match protocol {
        _ if service == "sns" => "AuthorizationError",
        "awsQuery" | "restXml" | "ec2Query" => "AccessDenied",
        _ => "AccessDeniedException",
    };
    Some(
        CloudError::access_denied(format!(
            "User: {} is not authorized to perform: {} on resource: {}{why}",
            s("principal"),
            action,
            arn::resource_arn(action, &ctx.scope, resource).unwrap_or_else(|| "*".into())
        ))
        .with_code(code)
        // JSON services that keep their query error codes for older clients.
        .with_details(match service {
            "sqs" | "cloudwatch" => json!({"queryError": "AccessDenied"}),
            _ => Value::Null,
        }),
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl CloudAdapter for AwsAdapter {
    fn cloud(&self) -> CloudId {
        CloudId::AWS
    }

    fn detection_rules(&self) -> &'static [DetectionRule] {
        RULES
    }

    fn is_fallback(&self) -> bool {
        true
    }

    fn parse_body(&self, head: &RequestHead, raw: &Bytes) -> Result<Value, CloudError> {
        // A distribution's viewers send what they like; it is read as bytes.
        // A GraphQL request's body is checked by the endpoint, which answers in its own shape.
        if raw.is_empty()
            || head.path.starts_with(cloudfront::PREFIX)
            || head.path.starts_with(appsync::PREFIX)
        {
            return Ok(Value::Null);
        }
        if chunked::is_chunked(&head.headers) {
            let Some(payload) = chunked::decode(raw) else {
                return Err(
                    CloudError::invalid("malformed aws-chunked body").with_code("IncompleteBody")
                );
            };
            let mut plain = head.clone();
            plain.headers.retain(|(k, _)| {
                !k.eq_ignore_ascii_case("content-encoding")
                    && !k.eq_ignore_ascii_case("x-amz-content-sha256")
            });
            return self.parse_body(&plain, &Bytes::from(payload));
        }
        // S3 object bodies are opaque: content that only looks like JSON is not an error.
        if signing_service(head) == Some("s3") && head.header("x-amz-target").is_none() {
            let ct = head.header("content-type").unwrap_or("");
            if ct.contains("xml") || raw.first() == Some(&b'<') {
                return Ok(xml::parse(raw).unwrap_or(Value::Null));
            }
            return Ok(Value::Null);
        }
        let ct = head.header("content-type").unwrap_or("");
        if ct.starts_with("application/cbor") {
            return cbor::decode(raw).map_err(|e| {
                CloudError::invalid(format!("malformed CBOR body: {e}"))
                    .with_code("SerializationException")
            });
        }
        if ct.starts_with("application/x-www-form-urlencoded") {
            let s = String::from_utf8_lossy(raw);
            return query::decode(parse_query(&s)).ok_or_else(|| {
                CloudError::invalid("a parameter name is nested too deeply")
                    .with_code("MalformedInput")
            });
        }
        if ct.contains("xml") || (!ct.contains("json") && raw.first() == Some(&b'<')) {
            // Object payloads may be any bytes; services that need the XML reject a null body.
            return Ok(xml::parse(raw).unwrap_or(Value::Null));
        }
        // REST operations may take an opaque payload (a hosted configuration, a function
        // zip) under a JSON content type; only JSON-protocol requests must parse.
        if head.header("x-amz-target").is_none() && ct.contains("json") {
            return Ok(serde_json::from_slice(raw).unwrap_or(Value::Null));
        }
        if ct.contains("json") || head.header("x-amz-target").is_some() {
            return serde_json::from_slice(raw).map_err(|e| {
                CloudError::invalid(format!("malformed JSON body: {e}"))
                    .with_code("SerializationException")
            });
        }
        Ok(Value::Null)
    }

    fn normalize_head(&self, mut head: RequestHead) -> RequestHead {
        mcle_identity::verify::keep_target(&mut head.headers, &head.path, &head.query);
        let mut head = in_session_sandbox(&self.host, head);
        let public_base = self.host.config().public_base_url;
        if cloudfront::rewrite(&self.host, &public_base, &mut head) {
            return head;
        }
        if appsync::rewrite(&mut head) {
            return head;
        }
        let head = match apigw::api_host(&head.host) {
            Some(host) => {
                let mut head = head;
                head.path = format!("{}{host}{}", apigw::PREFIX, head.path);
                head
            }
            None if head.path.starts_with(apigw::PREFIX)
                || head.path.starts_with(es::PREFIX)
                || head.path.starts_with("/@connections/") =>
            {
                head
            }
            None => return endpoint_head(head),
        };
        let signed_for = signing_service(&head).map(str::to_string);
        apigw::management_head(head, signed_for.as_deref())
    }

    fn route_request<'a>(&self, head: &'a RequestHead, body: &'a Value) -> RouteRequest<'a> {
        RouteRequest {
            method: &head.method,
            path: &head.path,
            query_keys: is_copy(head).then_some(COPY_SOURCE).into_iter().collect(),
            target: head.header("x-amz-target").map(short_target),
            action: body.get("Action").and_then(Value::as_str),
            service_hint: if head.path.starts_with(appsync::PREFIX) {
                Some(appsync::DATA_SERVICE)
            } else if head.path.starts_with(cloudfront::PREFIX) {
                Some(cloudfront::DATA_SERVICE)
            } else if head.path.starts_with(HTTP_ENDPOINTS) {
                Some("httpendpoints")
            } else if head.path.starts_with(apigw::PREFIX) {
                Some(apigw::DATA_SERVICE)
            } else if head.path.starts_with(es::PREFIX) {
                Some(es::DATA_SERVICE)
            } else if head.path.starts_with(CFN_RESPONSE) {
                Some("cloudformation")
            } else if is_classic_elb(head, body) {
                // Classic ELB shares `elasticloadbalancing` with ELBv2, which must not
                // answer for it.
                Some("elb")
            } else {
                signing_service(head)
            },
        }
    }

    fn principal(&self, head: &RequestHead) -> Principal {
        let configured = self.host.config().aws_account;
        match head.header("authorization").and_then(parse_sigv4) {
            Some(s) => {
                let mut key_status = None;
                let session = sessions::lookup(&self.host, &s.access_key).or_else(|| {
                    let k = keys::lookup(&self.host, &s.access_key)?;
                    keys::record_use(&self.host, &s.access_key, &s.service, &s.region);
                    key_status = Some(k.status);
                    Some(sessions::Session {
                        access_key_id: k.access_key_id,
                        secret_access_key: k.secret_access_key,
                        session_token: String::new(),
                        arn: k.arn,
                        user_id: k.user_id,
                        account: k.account,
                        expiration: String::new(),
                        policy: None,
                        policy_arns: vec![],
                        tags: vec![],
                        sandbox: None,
                        parent: None,
                        role_arn: None,
                        mfa_at: None,
                    })
                });
                let account = numeric_account(&s.access_key)
                    .filter(|_| session.is_none())
                    .map_or(configured, str::to_string);
                Principal {
                    cloud: Some(CloudId::AWS),
                    id: session
                        .as_ref()
                        .map(|x| x.arn.clone())
                        .unwrap_or_else(|| format!("arn:aws:iam::{account}:root")),
                    kind: match &session {
                        Some(x) if x.arn.contains(":assumed-role/") => "assumed-role".into(),
                        _ => "user".into(),
                    },
                    access_key: Some(s.access_key),
                    account: Some(
                        session
                            .as_ref()
                            .map(|x| x.account.clone())
                            .unwrap_or(account),
                    ),
                    region: Some(s.region),
                    claims: json!({
                        "service": s.service,
                        "date": s.date,
                        "user_id": session.map(|x| x.user_id),
                        keys::STATUS_CLAIM: key_status,
                    }),
                }
            }
            None => {
                let mut p = Principal {
                    cloud: Some(CloudId::AWS),
                    account: Some(configured.clone()),
                    ..Principal::anonymous()
                };
                // Presigned URLs and SigV2 requests stay anonymous to IAM, but must reach the
                // signer's account.
                if let Some((key, region)) = presigned_credential(&head.query).or_else(|| {
                    let key = head.header("authorization").and_then(sigv2_access_key)?;
                    Some((key, None))
                }) {
                    let account = sessions::lookup(&self.host, key)
                        .map(|x| x.account)
                        .or_else(|| keys::lookup(&self.host, key).map(|k| k.account))
                        .or_else(|| numeric_account(key).map(str::to_string));
                    if let Some(a) = account.filter(|a| *a != configured) {
                        p.account = Some(a);
                        p.region = region.map(str::to_string);
                    }
                }
                p
            }
        }
    }

    fn sandbox_hint(&self, head: &RequestHead, body: &Value) -> Option<SandboxId> {
        identity_sandbox(&self.host, head, body)
    }

    fn scope(&self, _head: &RequestHead, p: &Principal, _input: &OpInput) -> Scope {
        let cfg = self.host.config();
        Scope::Aws {
            account: p.account.clone().unwrap_or(cfg.aws_account),
            region: p.region.clone().unwrap_or(cfg.default_region),
        }
    }

    fn request_id_header(&self) -> &'static str {
        "x-amzn-requestid"
    }

    fn request_protocol(&self, head: &RequestHead, manifest_protocol: &str) -> String {
        request_protocol(head, manifest_protocol).to_string()
    }

    fn render_output(&self, ctx: &RequestContext, protocol: &str, mut out: OpOutput) -> OpOutput {
        // Facades answer in JSON; a query client needs the same members as XML.
        if protocol == "awsQuery" {
            if let Body::Json(v) = &out.body {
                let mut o = query::render(&ctx.op, "", &ctx.request_id, v);
                o.status = out.status;
                o.headers.extend(out.headers);
                return o;
            }
        }
        if protocol == "rpcv2Cbor" {
            return match out.body {
                Body::Json(v) => cbor::output(out.status, &v, &|_| None),
                Body::Empty => {
                    let mut o = cbor::output(out.status, &serde_json::json!({}), &|_| None);
                    o.headers.extend(out.headers);
                    o
                }
                _ => out,
            };
        }
        if let Some(ct) = json_content_type(protocol) {
            if !out
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                out.headers.push(("content-type".into(), ct.into()));
            }
        }
        out
    }

    fn render_error(&self, ctx: &RequestContext, protocol: &str, err: &CloudError) -> OpOutput {
        if ctx.service == apigw::DATA_SERVICE && err.details.get("iamDenied").is_some() {
            // A function that does not permit API Gateway is an integration failure to the
            // caller; anything else refused is the caller's own permission.
            let reason = err.details["iamDenied"]["reason"].as_str();
            if reason.is_some_and(|r| r.starts_with("the resource policy of")) {
                return http_event::plain(500, "application/json", apigw::INTERNAL_ERROR);
            }
            return http_event::plain(
                403,
                "application/json",
                r#"{"Message":"User is not authorized to access this resource"}"#,
            );
        }
        let denied = iam_denial(err, protocol, ctx);
        let err = denied.as_ref().unwrap_or(err);
        let code = if err.code.is_empty() {
            default_code(err.kind)
        } else {
            err.code.as_str()
        };
        // Query-compatible services name the error shape in JSON and keep the query code
        // (`details.queryError`) for query clients and `x-amzn-query-error`.
        let query_code = err.details["queryError"].as_str().unwrap_or(code);
        match protocol {
            "rpcv2Cbor" => {
                let body = serde_json::json!({
                    "__type": format!("com.amazonaws.{}#{code}", ctx.service),
                    "message": err.message,
                });
                let mut o = cbor::output(err.http_status, &body, &|_| None);
                let ty = if err.http_status < 500 {
                    "Sender"
                } else {
                    "Receiver"
                };
                o.headers
                    .push(("x-amzn-query-error".into(), format!("{code};{ty}")));
                o
            }
            "awsQuery" | "restXml" | "ec2Query" => {
                let code = query_code;
                let ty = if err.http_status < 500 {
                    "Sender"
                } else {
                    "Receiver"
                };
                let xml = if protocol == "ec2Query" {
                    format!(
                        "<Response><Errors><Error><Code>{}</Code><Message>{}</Message></Error></Errors><RequestID>{}</RequestID></Response>",
                        xml_escape(code), xml_escape(&err.message), ctx.request_id
                    )
                } else if protocol == "restXml" && ctx.service.starts_with("s3") {
                    format!(
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{}</Code><Message>{}</Message><RequestId>{}</RequestId></Error>",
                        xml_escape(code), xml_escape(&err.message), ctx.request_id
                    )
                } else {
                    format!(
                        "<ErrorResponse><Error><Type>{ty}</Type><Code>{}</Code><Message>{}</Message></Error><RequestId>{}</RequestId></ErrorResponse>",
                        xml_escape(code), xml_escape(&err.message), ctx.request_id
                    )
                };
                OpOutput {
                    status: err.http_status,
                    headers: vec![],
                    body: Body::Text {
                        content_type: "text/xml".into(),
                        data: xml,
                    },
                }
            }
            _ => OpOutput {
                status: err.http_status,
                headers: vec![
                    ("x-amzn-errortype".into(), code.to_string()),
                    // Query-compatible JSON services (SQS) take the error code from here.
                    (
                        "x-amzn-query-error".into(),
                        format!(
                            "{query_code};{}",
                            if err.http_status < 500 {
                                "Sender"
                            } else {
                                "Receiver"
                            }
                        ),
                    ),
                    (
                        "content-type".into(),
                        json_content_type(protocol)
                            .unwrap_or("application/x-amz-json-1.1")
                            .into(),
                    ),
                ],
                body: Body::Json({
                    let mut b =
                        json!({"__type": code, "message": err.message, "Message": err.message});
                    // Modelled error members beyond the message, e.g. DynamoDB's
                    // `CancellationReasons`.
                    if let (Some(o), Some(extra)) =
                        (b.as_object_mut(), err.details["fields"].as_object())
                    {
                        o.extend(extra.clone());
                    }
                    b
                }),
            },
        }
    }

    fn crud_shaper(&self, protocol: &str) -> Option<Arc<dyn CrudShaper>> {
        match protocol {
            "awsJson1_0" => Some(Arc::new(AwsShaper::new(&self.host, "awsJson1_0"))),
            "awsJson1_1" => Some(Arc::new(AwsShaper::new(&self.host, "awsJson1_1"))),
            "awsQuery" => Some(Arc::new(AwsShaper::new(&self.host, "awsQuery"))),
            "ec2Query" => Some(Arc::new(AwsShaper::new(&self.host, "ec2Query"))),
            "restJson1" => Some(Arc::new(AwsShaper::new(&self.host, "restJson1"))),
            "restXml" => Some(Arc::new(AwsShaper::new(&self.host, "restXml"))),
            "rpcv2Cbor" => Some(Arc::new(AwsShaper::new(&self.host, "rpcv2Cbor"))),
            _ => None,
        }
    }

    fn env(&self, base_url: &str) -> Vec<(String, String)> {
        let cfg = self.host.config();
        vec![
            ("AWS_ENDPOINT_URL".into(), base_url.into()),
            ("AWS_EC2_METADATA_SERVICE_ENDPOINT".into(), base_url.into()),
            ("AWS_ACCESS_KEY_ID".into(), "test".into()),
            ("AWS_SECRET_ACCESS_KEY".into(), "test".into()),
            ("AWS_DEFAULT_REGION".into(), cfg.default_region.clone()),
            ("AWS_REGION".into(), cfg.default_region),
        ]
    }
}

/// `Service.Operation` of a target. Some services, CloudTrail among them, are also sent the
/// service's full namespace in front of it.
fn short_target(target: &str) -> &str {
    match target.starts_with("com.amazonaws.") {
        true => target
            .rmatch_indices('.')
            .nth(1)
            .map_or(target, |(i, _)| &target[i + 1..]),
        false => target,
    }
}

/// SigV4 signing name from the `Authorization` header or a presigned URL's `X-Amz-Credential`
/// (`AKID/date/region/<service>/aws4_request`).
/// Load balancer and function URL hosts move under [`HTTP_ENDPOINTS`]; virtual-hosted buckets
/// move into the path.
fn endpoint_head(mut head: RequestHead) -> RequestHead {
    if let Some((domain, region)) = es::domain_host(&head.host) {
        head.path = format!("{}{region}/{domain}{}", es::PREFIX, head.path);
        return head;
    }
    match http_endpoint(&head.host) {
        Some(host) => {
            let mut head = head;
            head.path = format!("{HTTP_ENDPOINTS}{host}{}", head.path);
            head
        }
        None => path_style(head),
    }
}

fn signing_service(head: &RequestHead) -> Option<&str> {
    let cred = match head.header("authorization") {
        Some(a) => a.split("Credential=").nth(1)?,
        None => head
            .query
            .split('&')
            .find_map(|kv| kv.strip_prefix("X-Amz-Credential="))?,
    };
    let mut parts = cred.split(['/', ',']).skip(3);
    parts
        .next()
        .or_else(|| {
            // Presigned credentials are percent-encoded (`%2F`).
            cred.split("%2F").nth(3)
        })
        .filter(|s| !s.is_empty() && !s.contains('%'))
        // Directory buckets sign their S3 requests for the zonal service.
        .map(|s| if s == "s3express" { "s3" } else { s })
}

/// An access key id of exactly 12 digits names the account it acts in.
fn numeric_account(access_key: &str) -> Option<&str> {
    (access_key.len() == 12 && access_key.bytes().all(|b| b.is_ascii_digit())).then_some(access_key)
}

/// Access key id of a SigV2 `Authorization: AWS <key>:<signature>` header.
fn sigv2_access_key(authorization: &str) -> Option<&str> {
    Some(authorization.strip_prefix("AWS ")?.split_once(':')?.0)
}

/// Access key id of a presigned URL, and its region when the signature names one (SigV4's
/// `X-Amz-Credential`; SigV2 gives only `AWSAccessKeyId`).
fn presigned_credential(query: &str) -> Option<(&str, Option<&str>)> {
    let param = |name: &str| query.split('&').find_map(|kv| kv.strip_prefix(name));
    let Some(cred) = param("X-Amz-Credential=") else {
        return param("AWSAccessKeyId=").map(|key| (key, None));
    };
    let sep = if cred.contains('/') { "/" } else { "%2F" };
    let mut parts = cred.split(sep);
    let key = parts.next()?;
    Some((key, parts.nth(1)))
}

/// The `Version` of the classic Elastic Load Balancing query API (ELBv2 is `2015-12-01`).
const CLASSIC_ELB_VERSION: &str = "2012-06-01";

fn is_classic_elb(head: &RequestHead, body: &Value) -> bool {
    signing_service(head) == Some("elasticloadbalancing")
        && (body["Version"].as_str() == Some(CLASSIC_ELB_VERSION)
            || head
                .query
                .split('&')
                .any(|kv| kv.strip_prefix("Version=") == Some(CLASSIC_ELB_VERSION)))
}

const HTTP_ENDPOINTS: &str = "/_aws-http/";

/// The wildcard name LocalStack users point clients at; it resolves to `127.0.0.1`.
const LOCALSTACK_HOST: &str = ".localhost.localstack.cloud";

/// The host (lower case, without port) when it names a load balancer or a Lambda function URL:
/// `*.elb.amazonaws.com`, `*.lambda-url.<region>.on.aws`, or the same under `.localhost`.
fn http_endpoint(host: &str) -> Option<String> {
    let name = host
        .rsplit_once(':')
        .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
        .map_or(host, |(n, _)| n)
        .to_ascii_lowercase();
    let hit = name.ends_with(".elb.amazonaws.com")
        || name.ends_with(".elb.localhost")
        || (name.contains(".lambda-url.")
            && (name.ends_with(".on.aws")
                || name.ends_with(".localhost")
                || name.ends_with(LOCALSTACK_HOST)));
    hit.then_some(name)
}

/// S3 tells a copy from an upload by this header alone, and ignores it on the sub-resources.
fn is_copy(head: &RequestHead) -> bool {
    if head.header(COPY_SOURCE).is_none() {
        return false;
    }
    let query = mcle_sdk::util::parse_query(&head.query);
    let has = |keys: &[&str]| query.iter().any(|(k, _)| keys.contains(&k.as_str()));
    has(&["uploadId"]) || !has(&OBJECT_SUBRESOURCES)
}

fn path_style(mut head: RequestHead) -> RequestHead {
    let signed_s3 = signing_service(&head) == Some("s3");
    if let Some((bucket, host)) = virtual_bucket(&head.host, signed_s3) {
        head.path = match head.path.as_str() {
            "" | "/" => format!("/{bucket}"),
            p => format!("/{bucket}{p}"),
        };
        head.host = host;
    }
    head
}

/// Splits a virtual-hosted S3 host into the bucket and the service host:
/// `<bucket>.s3[.-]<rest>.amazonaws.com`, or `<bucket>.localhost` signed for S3.
fn virtual_bucket(host: &str, signed_s3: bool) -> Option<(String, String)> {
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (n, &host[n.len()..]),
        _ => (host, ""),
    };
    let name = name.to_ascii_lowercase();
    let split = if name.ends_with(".amazonaws.com") || name.contains(".amazonaws.") {
        let at = [".s3.", ".s3-"].iter().filter_map(|l| name.find(l)).min()?;
        let rest = &name[at + 1..];
        if ["s3-control", "s3-accesspoint", "s3-object-lambda"]
            .iter()
            .any(|p| rest.starts_with(p))
        {
            return None;
        }
        at
    } else if let Some(prefix) = name.strip_suffix(LOCALSTACK_HOST) {
        // `<bucket>.s3[.<region>]`; the leading dot lets `.s3` end the prefix.
        let dotted = format!("{prefix}.");
        dotted.find(".s3.")?
    } else if signed_s3 {
        name.strip_suffix(".localhost")?.len()
    } else {
        return None;
    };
    let bucket = &name[..split];
    (!bucket.is_empty()).then(|| (bucket.to_string(), format!("{}{port}", &name[split + 1..])))
}

/// Names the sandbox that the temporary credentials signing this request were issued in, so
/// that they work without the sandbox header.
fn in_session_sandbox(host: &Host, mut head: RequestHead) -> RequestHead {
    if head.header("x-mcle-sandbox").is_none() {
        let sandbox = head
            .header("authorization")
            .and_then(parse_sigv4)
            .and_then(|s| sessions::lookup(host, &s.access_key))
            .and_then(|s| s.sandbox);
        if let Some(sandbox) = sandbox {
            head.headers.push(("x-mcle-sandbox".into(), sandbox));
        }
    }
    head
}

/// The sandbox of the Cognito pool, client or identity an unsigned request names.
fn identity_sandbox(host: &Host, head: &RequestHead, body: &Value) -> Option<SandboxId> {
    let registered = |id: &str| mcle_engine_directory::sandbox_of(host, id);
    let named = ["ClientId", "client_id", "IdentityPoolId", "IdentityId"]
        .iter()
        .find_map(|k| registered(body.get(*k)?.as_str()?));
    if named.is_some() {
        return named;
    }
    if let Some(token) = body.get("AccessToken").and_then(Value::as_str) {
        let claims = mcle_identity::jwt_claims(token)?;
        return registered(claims["iss"].as_str()?.rsplit('/').next()?);
    }
    if let Some((pool, _)) = head
        .path
        .trim_start_matches('/')
        .split_once("/.well-known/")
    {
        return registered(pool);
    }
    let from_query = parse_query(&head.query)
        .into_iter()
        .find(|(k, _)| k == "client_id")
        .and_then(|(_, v)| registered(&v));
    if from_query.is_some() {
        return from_query;
    }
    // HTTP Basic on the token endpoint, or the bearer token on userInfo.
    let auth = head.header("authorization")?;
    if let Some(basic) = auth.strip_prefix("Basic ") {
        let text = String::from_utf8(STANDARD.decode(basic.trim()).ok()?).ok()?;
        return registered(text.split_once(':')?.0);
    }
    let claims = mcle_identity::jwt_claims(mcle_identity::bearer(auth)?)?;
    registered(claims["iss"].as_str()?.rsplit('/').next()?)
}

fn request_protocol<'a>(head: &RequestHead, manifest: &'a str) -> &'a str {
    if manifest.is_empty() {
        return unrouted_protocol(head);
    }
    if !matches!(
        manifest,
        "awsJson1_0" | "awsJson1_1" | "awsQuery" | "rpcv2Cbor"
    ) {
        return manifest;
    }
    let ct = head.header("content-type").unwrap_or("");
    if head.header("smithy-protocol") == Some("rpc-v2-cbor") || ct.starts_with("application/cbor") {
        "rpcv2Cbor"
    } else if head.header("x-amz-target").is_some() {
        if ct.contains("x-amz-json-1.0") {
            "awsJson1_0"
        } else if ct.contains("x-amz-json-1.1") {
            "awsJson1_1"
        } else if manifest.starts_with("awsJson") {
            manifest
        } else {
            "awsJson1_0"
        }
    } else if ct.starts_with("application/x-www-form-urlencoded")
        || (head.method == "GET" && head.query.contains("Action="))
    {
        "awsQuery"
    } else {
        manifest
    }
}

/// The error format for a request no service matched: a signed query or CBOR client cannot
/// parse the JSON everyone else gets.
fn unrouted_protocol(head: &RequestHead) -> &'static str {
    let Some(service) = signing_service(head) else {
        return "";
    };
    let ct = head.header("content-type").unwrap_or("");
    if head.header("smithy-protocol") == Some("rpc-v2-cbor") {
        "rpcv2Cbor"
    } else if head.header("x-amz-target").is_none()
        && (ct.starts_with("application/x-www-form-urlencoded")
            || (head.method == "GET" && head.query.contains("Action=")))
    {
        if service == "ec2" {
            "ec2Query"
        } else {
            "awsQuery"
        }
    } else {
        ""
    }
}

fn json_content_type(protocol: &str) -> Option<&'static str> {
    match protocol {
        "awsJson1_0" => Some("application/x-amz-json-1.0"),
        "awsJson1_1" => Some("application/x-amz-json-1.1"),
        "restJson1" => Some("application/json"),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn head(auth: Option<&str>, query: &str) -> RequestHead {
        RequestHead {
            method: "GET".into(),
            path: "/".into(),
            query: query.into(),
            host: "localhost".into(),
            headers: auth
                .map(|a| vec![("authorization".into(), a.into())])
                .unwrap_or_default(),
        }
    }

    #[test]
    fn virtual_hosted_buckets() {
        let v = |h: &str, s3| virtual_bucket(h, s3);
        let pair = |b: &str, h: &str| Some((b.to_string(), h.to_string()));
        assert_eq!(
            v("b.s3.amazonaws.com", false),
            pair("b", "s3.amazonaws.com")
        );
        assert_eq!(
            v("my.bucket.s3.us-east-1.amazonaws.com", false),
            pair("my.bucket", "s3.us-east-1.amazonaws.com")
        );
        assert_eq!(
            v("b.s3.dualstack.eu-west-1.amazonaws.com", false),
            pair("b", "s3.dualstack.eu-west-1.amazonaws.com")
        );
        assert_eq!(
            v("b.s3-eu-west-1.amazonaws.com", false),
            pair("b", "s3-eu-west-1.amazonaws.com")
        );
        assert_eq!(v("b.localhost:4700", true), pair("b", "localhost:4700"));
        assert_eq!(
            v("b.s3.localhost.localstack.cloud:4566", false),
            pair("b", "s3.localhost.localstack.cloud:4566")
        );
        assert_eq!(
            v("b.s3.eu-west-1.localhost.localstack.cloud", true),
            pair("b", "s3.eu-west-1.localhost.localstack.cloud")
        );
        assert_eq!(v("s3.localhost.localstack.cloud:4566", true), None);
        assert_eq!(v("sqs.us-east-1.localhost.localstack.cloud", false), None);
        assert_eq!(v("b.localhost:4700", false), None);
        assert_eq!(v("s3.amazonaws.com", false), None);
        assert_eq!(v("sqs.us-east-1.amazonaws.com", false), None);
        assert_eq!(
            v("123456789012.s3-control.us-east-1.amazonaws.com", false),
            None
        );
        assert_eq!(
            v(
                "ap-111122223333.s3-accesspoint.us-east-1.amazonaws.com",
                false
            ),
            None
        );
    }

    #[test]
    fn normalize_moves_bucket_into_path() {
        let mut h = head(None, "");
        h.host = "b.s3.us-east-1.amazonaws.com".into();
        let n = path_style(h.clone());
        assert_eq!(
            (n.path.as_str(), n.host.as_str()),
            ("/b", "s3.us-east-1.amazonaws.com")
        );
        h.path = "/dir/k.txt".into();
        assert_eq!(path_style(h).path, "/b/dir/k.txt");
    }

    #[test]
    fn a_target_loses_the_namespace_in_front_of_its_service() {
        let full = "com.amazonaws.cloudtrail.v20131101.CloudTrail_20131101.CreateTrail";
        assert_eq!(short_target(full), "CloudTrail_20131101.CreateTrail");
        assert_eq!(
            short_target("DynamoDB_20120810.GetItem"),
            "DynamoDB_20120810.GetItem"
        );
    }

    #[test]
    fn signing_service_from_header_and_presigned_url() {
        let h = head(Some("AWS4-HMAC-SHA256 Credential=AKID/20261202/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=x"), "");
        assert_eq!(signing_service(&h), Some("s3"));
        let q = head(None, "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKID%2F20261202%2Fus-east-1%2Fsqs%2Faws4_request");
        assert_eq!(signing_service(&q), Some("sqs"));
        assert_eq!(signing_service(&head(Some("Bearer x"), "")), None);
        assert_eq!(signing_service(&head(None, "")), None);
    }

    #[test]
    fn classic_elb_is_told_apart_by_version() {
        let mut h = head(Some("AWS4-HMAC-SHA256 Credential=test/20261222/us-east-1/elasticloadbalancing/aws4_request, SignedHeaders=host, Signature=x"), "");
        let v = |v: &str| serde_json::json!({ "Version": v });
        assert!(is_classic_elb(&h, &v("2012-06-01")));
        assert!(!is_classic_elb(&h, &v("2015-12-01")));
        h.query = "Action=DescribeTags&Version=2012-06-01".into();
        assert!(is_classic_elb(&h, &Value::Null));
    }

    #[test]
    fn numeric_access_keys_and_presigned_credentials() {
        assert_eq!(numeric_account("123456789012"), Some("123456789012"));
        for k in ["test", "12345678901", "1234567890123", "AKIA12345678"] {
            assert_eq!(numeric_account(k), None, "{k}");
        }
        for q in [
            "X-Amz-Credential=123456789012%2F20261222%2Feu-west-1%2Fs3%2Faws4_request",
            "a=b&X-Amz-Credential=123456789012/20261222/eu-west-1/s3/aws4_request",
        ] {
            assert_eq!(
                presigned_credential(q),
                Some(("123456789012", Some("eu-west-1")))
            );
        }
        assert_eq!(
            presigned_credential("AWSAccessKeyId=123456789012&Signature=x"),
            Some(("123456789012", None))
        );
        assert_eq!(presigned_credential("a=b"), None);
        assert_eq!(
            sigv2_access_key("AWS 123456789012:sig="),
            Some("123456789012")
        );
        assert_eq!(sigv2_access_key("AWS4-HMAC-SHA256 Credential=x"), None);
    }
}
