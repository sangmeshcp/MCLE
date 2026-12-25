#![forbid(unsafe_code)]
//! The invoke URLs of API Gateway: matches requests to the stage, route and integration the
//! control planes stored, runs authorizers, and calls the function or HTTP backend.

mod auth;
#[path = "../gen/mod.rs"]
pub mod gen;
mod rest;
mod websocket;

use auth::Refusal;
use bytes::Bytes;
use mcle_cloud_aws::apigw::{self, Matched};
use mcle_cloud_aws::http_event::{
    body_field, joined, lower_headers, plain, proxy_response, query_string,
};
use mcle_cloud_aws::{egress, outbound};
use mcle_runtime::{Functions, Origin, Outcome};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest, Upgrade, DEPTH_HEADER,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;

const HOPS: &str = "x-mcle-apigw-hops";
const MAX_HOPS: u32 = 4;
/// Headers that describe one connection and are never copied between two.
const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

pub struct ExecuteApi {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ExecuteApi { host: host.clone() })
}

/// The request as the client sent it to the invoke URL.
struct Request<'a> {
    ctx: &'a RequestContext,
    input: &'a OpInput,
    /// The instance's host; `host` is the name the client used.
    emulator: &'a Host,
    host: String,
    path: String,
    public_base: &'a str,
    now: i64,
    time: String,
    time_ms: i128,
}

impl Request<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        // Received header names are lower case; identity sources are written in any case.
        self.input.header(&name.to_ascii_lowercase())
    }

    fn query(&self, name: &str) -> Option<&str> {
        self.input.query(name)
    }

    fn source_ip(&self) -> String {
        self.header("x-forwarded-for")
            .and_then(|v| v.split(',').next())
            .map_or("127.0.0.1", str::trim)
            .to_string()
    }

    fn cookies(&self) -> Vec<String> {
        self.header("cookie")
            .map(|c| c.split(';').map(|s| s.trim().to_string()).collect())
            .unwrap_or_default()
    }

    /// `rawPath`: the stage is part of it unless it is `$default`.
    fn raw_path(&self) -> &str {
        &self.path
    }

    fn context_v2(&self, m: &Matched, authorizer: &Value) -> Value {
        let mut c = json!({
            "accountId": m.account,
            "apiId": m.api_id,
            "domainName": self.host,
            "domainPrefix": m.api_id,
            "http": {
                "method": self.input.method,
                "path": self.raw_path(),
                "protocol": "HTTP/1.1",
                "sourceIp": self.source_ip(),
                "userAgent": self.header("user-agent").unwrap_or_default(),
            },
            "requestId": self.ctx.request_id,
            "routeKey": m.route_key,
            "stage": m.stage_name,
            "time": self.time,
            "timeEpoch": self.time_ms,
        });
        if !authorizer.is_null() {
            c["authorizer"] = authorizer.clone();
        }
        c
    }

    fn context_v1(&self, m: &Matched, authorizer: &Value) -> Value {
        let resource_path = if m.route_path.is_empty() {
            "$default"
        } else {
            &m.route_path
        };
        let mut c = json!({
            "accountId": m.account,
            "apiId": m.api_id,
            "domainName": self.host,
            "domainPrefix": m.api_id,
            "httpMethod": self.input.method,
            "identity": {
                "sourceIp": self.source_ip(),
                "userAgent": self.header("user-agent").unwrap_or_default(),
            },
            "path": self.raw_path(),
            "protocol": "HTTP/1.1",
            "requestId": self.ctx.request_id,
            "extendedRequestId": self.ctx.request_id,
            "requestTime": self.time,
            "requestTimeEpoch": self.time_ms,
            "resourcePath": resource_path,
            "stage": m.stage_name,
        });
        // Version 1.0 carries a JWT or Lambda authorizer's members directly.
        if let Some(a) = authorizer["jwt"].as_object() {
            c["authorizer"] = Value::Object(a.clone());
        } else if let Some(a) = authorizer["lambda"].as_object() {
            c["authorizer"] = Value::Object(a.clone());
        }
        c
    }

    fn event_v2(&self, m: &Matched, authorizer: &Value) -> Value {
        let headers = lower_headers(self.input);
        let (body, b64) = body_field(&self.input.raw, &headers);
        let mut e = json!({
            "version": "2.0",
            "routeKey": m.route_key,
            "rawPath": self.raw_path(),
            "rawQueryString": query_string(&self.input.query),
            "headers": headers,
            "requestContext": self.context_v2(m, authorizer),
            "isBase64Encoded": b64,
        });
        let cookies = self.cookies();
        if !cookies.is_empty() {
            e["cookies"] = json!(cookies);
        }
        if !self.input.query.is_empty() {
            e["queryStringParameters"] = Value::Object(joined(&self.input.query, false));
        }
        if !m.params.is_empty() {
            e["pathParameters"] = Value::Object(m.params.clone());
        }
        if m.stage_variables().is_object() {
            e["stageVariables"] = m.stage_variables().clone();
        }
        if !self.input.raw.is_empty() {
            e["body"] = json!(body);
        }
        e
    }

    fn event_v1(&self, m: &Matched, authorizer: &Value) -> Value {
        let headers = lower_headers(self.input);
        let (body, b64) = body_field(&self.input.raw, &headers);
        let multi = |pairs: &[(String, String)]| {
            let mut out = Map::new();
            for (k, v) in pairs {
                if let Some(a) = out
                    .entry(k.clone())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                {
                    a.push(json!(v));
                }
            }
            out
        };
        let last = |pairs: &[(String, String)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect::<Map<_, _>>()
        };
        let resource = if m.route_path.is_empty() {
            "$default"
        } else {
            &m.route_path
        };
        let none_if_empty = |m: Map<String, Value>| {
            if m.is_empty() {
                Value::Null
            } else {
                Value::Object(m)
            }
        };
        json!({
            "version": "1.0",
            "resource": resource,
            "path": self.raw_path(),
            "httpMethod": self.input.method,
            "headers": last(&self.input.headers),
            "multiValueHeaders": multi(&self.input.headers),
            "queryStringParameters": none_if_empty(last(&self.input.query)),
            "multiValueQueryStringParameters": none_if_empty(multi(&self.input.query)),
            "pathParameters": none_if_empty(m.params.clone()),
            "stageVariables": m.stage_variables(),
            "requestContext": self.context_v1(m, authorizer),
            "body": if self.input.raw.is_empty() { Value::Null } else { json!(body) },
            "isBase64Encoded": b64,
        })
    }

    fn authorizer_event(
        &self,
        m: &Matched,
        v2: bool,
        method_arn: &str,
        identity: &[String],
    ) -> Value {
        let mut e = if v2 {
            let mut e = self.event_v2(m, &Value::Null);
            e["identitySource"] = json!(identity);
            e["routeArn"] = json!(method_arn);
            e
        } else {
            let mut e = self.event_v1(m, &Value::Null);
            e["identitySource"] = json!(identity.join(","));
            e["authorizationToken"] = json!(identity.join(","));
            e["methodArn"] = json!(method_arn);
            e
        };
        e["version"] = json!(if v2 { "2.0" } else { "1.0" });
        e["type"] = json!("REQUEST");
        if let Some(o) = e.as_object_mut() {
            o.remove("body");
            o.remove("isBase64Encoded");
        }
        e
    }
}

/// Invokes a function in the API's account and region. `None` when it does not exist.
async fn invoke_function(
    host: &Host,
    base: &RequestContext,
    account: &str,
    region: &str,
    now: OffsetDateTime,
    arn: &str,
    event: &Value,
) -> Option<Outcome> {
    let ctx = RequestContext {
        scope: Scope::Aws {
            account: account.to_string(),
            region: region.to_string(),
        },
        ..base.clone()
    };
    // Listed under Lambda by `/_mcle/invocations`.
    let origin = Origin {
        sandbox: ctx.sandbox.clone(),
        cloud: ctx.cloud.clone(),
        service: "lambda",
        time: now,
    };
    Functions::of(host)
        .invoke_target_in(
            origin,
            "aws:lambda",
            &ctx,
            arn,
            Bytes::from(event.to_string()),
        )
        .await
}

async fn function_payload(
    req: &Request<'_>,
    m: &Matched,
    arn: &str,
    event: &Value,
) -> Option<Outcome> {
    let now = OffsetDateTime::from_unix_timestamp(req.now).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    invoke_function(
        req.emulator,
        req.ctx,
        &m.account,
        &m.region,
        now,
        arn,
        event,
    )
    .await
}

fn message(status: u16, text: &str) -> OpOutput {
    plain(
        status,
        "application/json",
        &json!({ "message": text }).to_string(),
    )
}

fn internal_error() -> OpOutput {
    plain(500, "application/json", apigw::INTERNAL_ERROR)
}

fn refusal(r: Refusal) -> OpOutput {
    match r {
        Refusal::Unauthorized(why) => {
            let mut out = message(401, "Unauthorized");
            let challenge = if why.is_empty() {
                "Bearer".to_string()
            } else {
                let why = why.replace(['"', '\r', '\n'], "'");
                format!("Bearer error=\"invalid_token\", error_description=\"{why}\"")
            };
            out.headers.push(("www-authenticate".into(), challenge));
            out
        }
        Refusal::Forbidden => message(403, "Forbidden"),
        Refusal::Denied(explicit) => {
            let why = if explicit {
                " with an explicit deny"
            } else {
                ""
            };
            plain(
                403,
                "application/json",
                &json!({"Message": format!("User is not authorized to access this resource{why}")})
                    .to_string(),
            )
        }
        Refusal::Error => internal_error(),
    }
}

/// The `Access-Control-*` headers the API's CORS configuration gives this origin.
fn cors_headers(cors: &Value, origin: &str, preflight: bool) -> Vec<(String, String)> {
    let list = |k: &str| {
        cors[k]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    let origins = list("allowOrigins");
    let allowed = if origins.contains(&"*") && cors["allowCredentials"] != true {
        "*".to_string()
    } else if origins
        .iter()
        .any(|o| *o == "*" || o.eq_ignore_ascii_case(origin))
    {
        origin.to_string()
    } else {
        return vec![];
    };
    let mut out = vec![("access-control-allow-origin".to_string(), allowed)];
    if cors["allowCredentials"] == true {
        out.push(("access-control-allow-credentials".into(), "true".into()));
    }
    let mut join = |header: &str, key: &str| {
        let v = list(key).join(",");
        if !v.is_empty() {
            out.push((header.to_string(), v));
        }
    };
    if preflight {
        join("access-control-allow-methods", "allowMethods");
        join("access-control-allow-headers", "allowHeaders");
        if let Some(age) = cors["maxAge"].as_i64() {
            out.push(("access-control-max-age".into(), age.to_string()));
        }
    } else {
        join("access-control-expose-headers", "exposeHeaders");
    }
    out
}

fn not_found() -> OpOutput {
    message(404, "Not Found")
}

impl ExecuteApi {
    async fn serve(&self, req: &Request<'_>) -> OpOutput {
        let api_id = req.host.split('.').next().unwrap_or_default();
        let Some((account, region, doc)) = apigw::find_api(&self.host, &req.ctx.sandbox, api_id)
        else {
            return not_found();
        };
        if doc["kind"] == "REST" {
            return self.serve_rest(req, &account, &region, api_id, &doc).await;
        }
        if doc["api"]["disableExecuteApiEndpoint"] == true {
            return not_found();
        }
        // A WebSocket API answers only upgrades.
        if apigw::is_websocket(&doc["api"]) {
            return message(403, "Forbidden");
        }
        let cors = &doc["api"]["corsConfiguration"];
        let origin = req.header("origin");
        if let Some(origin) = origin.filter(|_| cors.is_object()) {
            if req.input.method == "OPTIONS"
                && req.header("access-control-request-method").is_some()
            {
                let mut out = OpOutput::empty(204);
                out.headers = cors_headers(cors, origin, true);
                return out;
            }
        }
        let Some(m) = apigw::resolve(
            &account,
            &region,
            api_id,
            &doc,
            &req.input.method,
            &req.path,
        ) else {
            return not_found();
        };
        let mut out = match auth::http_api(&m, req).await {
            Ok(authorizer) => self.integrate(req, &m, &authorizer).await,
            Err(r) => refusal(r),
        };
        if let Some(origin) = origin.filter(|_| cors.is_object()) {
            // The configuration replaces whatever CORS headers the backend sent.
            out.headers
                .retain(|(k, _)| !k.to_ascii_lowercase().starts_with("access-control-"));
            out.headers.extend(cors_headers(cors, origin, false));
        }
        out
    }

    async fn integrate(&self, req: &Request<'_>, m: &Matched, authorizer: &Value) -> OpOutput {
        let i = &m.integration;
        let timeout = Duration::from_millis(i["timeoutInMillis"].as_u64().unwrap_or(30_000));
        match i["integrationType"].as_str() {
            Some("AWS_PROXY") => {
                let v2 = i["payloadFormatVersion"] == "2.0";
                let event = if v2 {
                    req.event_v2(m, authorizer)
                } else {
                    req.event_v1(m, authorizer)
                };
                let Some(arn) = m.lambda(&i["integrationUri"]) else {
                    return internal_error();
                };
                match tokio::time::timeout(timeout, function_payload(req, m, &arn, &event)).await {
                    Err(_) => message(503, "Service Unavailable"),
                    Ok(Some(o)) if o.error.is_none() => {
                        proxy_response(&o.payload, v2).unwrap_or_else(internal_error)
                    }
                    Ok(_) => internal_error(),
                }
            }
            Some("HTTP_PROXY") => self.proxy(req, m, timeout).await,
            _ => internal_error(),
        }
    }

    async fn proxy(&self, req: &Request<'_>, m: &Matched, timeout: Duration) -> OpOutput {
        let i = &m.integration;
        let hops: u32 = req.header(HOPS).and_then(|v| v.parse().ok()).unwrap_or(0);
        if hops >= MAX_HOPS {
            return message(508, "Loop Detected");
        }
        let mut url = apigw::substitute(
            i["integrationUri"].as_str().unwrap_or_default(),
            m.stage_variables(),
        );
        for (k, v) in &m.params {
            let v = v.as_str().unwrap_or_default();
            url = url
                .replace(&format!("{{{k}}}"), v)
                .replace(&format!("{{{k}+}}"), v);
        }
        let mut target = match egress::target(&url, req.public_base) {
            Ok(t) => t,
            Err(why) => return message(502, &why),
        };
        if m.route_path.is_empty() {
            target.push_path(&m.path);
        }
        target.push_query(&query_string(&req.input.query));
        let mut headers: Vec<(String, String)> = req
            .input
            .headers
            .iter()
            .filter(|(k, _)| {
                let k = k.to_ascii_lowercase();
                k != "host" && k != HOPS && !HOP_BY_HOP.contains(&k.as_str())
            })
            .cloned()
            .collect();
        headers.push(("x-forwarded-proto".into(), "https".into()));
        headers.push((
            "forwarded".into(),
            format!("for={};host={};proto=https", req.source_ip(), req.host),
        ));
        headers.push((HOPS.into(), (hops + 1).to_string()));
        let method = match i["integrationMethod"].as_str() {
            Some("ANY") | None => req.input.method.as_str(),
            Some(m) => m,
        };
        match outbound::send(&target, method, &headers, req.input.raw.clone(), timeout).await {
            Ok(r) => backend_response(r),
            Err(e) if e == "timed out" => message(503, "Service Unavailable"),
            Err(_) => message(502, "Bad Gateway"),
        }
    }
}

fn backend_response(r: outbound::Response) -> OpOutput {
    let mut content_type = None;
    let headers = r
        .headers
        .into_iter()
        .filter_map(|(k, v)| {
            if k.eq_ignore_ascii_case("content-type") {
                content_type = Some(v);
                return None;
            }
            (!HOP_BY_HOP.contains(&k.to_ascii_lowercase().as_str())).then_some((k, v))
        })
        .collect();
    let body = if r.body.is_empty() {
        Body::Empty
    } else {
        Body::Bytes {
            content_type: content_type.unwrap_or_else(|| "application/octet-stream".into()),
            data: r.body,
        }
    };
    OpOutput {
        status: r.status,
        headers,
        body,
    }
}

const EVENT_TIME: &[time::format_description::FormatItem<'static>] = time::macros::format_description!(
    "[day]/[month repr:short]/[year]:[hour]:[minute]:[second] +0000"
);

#[async_trait::async_trait]
impl ServiceFacade for ExecuteApi {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        _op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        // The permission question of a WebSocket route: the pipeline has already answered it.
        if input.header(DEPTH_HEADER).is_some() && websocket::serves(&self.host, ctx, &input) {
            return Ok(OpOutput::empty(200));
        }
        let rest = input.path.strip_prefix(apigw::PREFIX).unwrap_or_default();
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let now = self.host.clock.now();
        let req = Request {
            ctx,
            host: host.to_ascii_lowercase(),
            emulator: &self.host,
            path: format!("/{path}"),
            public_base: &ctx.public_base_url,
            now: now.unix_timestamp(),
            time: now.format(EVENT_TIME).unwrap_or_default(),
            time_ms: now.unix_timestamp_nanos() / 1_000_000,
            input: &input,
        };
        Ok(self.serve(&req).await)
    }

    async fn upgrade(
        &self,
        ctx: &RequestContext,
        _op: OpId,
        input: OpInput,
    ) -> Result<Upgrade, CloudError> {
        websocket::upgrade(&self.host, ctx, input).await
    }
}
