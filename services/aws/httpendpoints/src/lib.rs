#![forbid(unsafe_code)]
//! The HTTP side of Application Load Balancers and Lambda function URLs. Listener rules are
//! evaluated against the ELBv2 records; Lambda targets and function URLs are invoked through
//! the functions runtime with the ALB and payload-format-2.0 events.

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use bytes::Bytes;
use mcle_engine_crud::CrudEngine;
use mcle_runtime::{Functions, Outcome};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub const PREFIX: &str = "/_aws-http/";

pub struct HttpEndpoints {
    host: Host,
    crud: CrudEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(HttpEndpoints {
        host: host.clone(),
        crud: CrudEngine::new(host),
    })
}

/// The request as the caller sent it: host without port, path and query pairs.
struct Request<'a> {
    host: String,
    path: String,
    input: &'a OpInput,
}

impl Request<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        self.input.header(name)
    }
}

fn plain(status: u16, content_type: &str, body: &str) -> OpOutput {
    OpOutput {
        status,
        headers: vec![],
        body: Body::Text {
            content_type: content_type.into(),
            data: body.into(),
        },
    }
}

fn html_error(status: u16, reason: &str) -> OpOutput {
    plain(
        status,
        "text/html",
        &format!("<html>\r\n<head><title>{status} {reason}</title></head>\r\n<body>\r\n<center><h1>{status} {reason}</h1></center>\r\n</body>\r\n</html>\r\n"),
    )
}

/// `*` and `?` wildcards, as in ALB path and host conditions.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn condition_values(c: &Value, config: &str) -> Vec<String> {
    let v = strings(&c[config]["Values"]);
    if v.is_empty() {
        strings(&c["Values"])
    } else {
        v
    }
}

fn matches(c: &Value, req: &Request) -> bool {
    match c["Field"].as_str().unwrap_or_default() {
        "path-pattern" => condition_values(c, "PathPatternConfig")
            .iter()
            .any(|p| glob(p, &req.path)),
        "host-header" => condition_values(c, "HostHeaderConfig")
            .iter()
            .any(|p| glob(&p.to_ascii_lowercase(), &req.host)),
        "http-request-method" => condition_values(c, "HttpRequestMethodConfig")
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&req.input.method)),
        "http-header" => {
            let name = c["HttpHeaderConfig"]["HttpHeaderName"]
                .as_str()
                .unwrap_or_default();
            let got = req.header(name).unwrap_or_default().to_ascii_lowercase();
            strings(&c["HttpHeaderConfig"]["Values"])
                .iter()
                .any(|p| glob(&p.to_ascii_lowercase(), &got))
        }
        "query-string" => c["QueryStringConfig"]["Values"]
            .as_array()
            .is_some_and(|pairs| {
                pairs.iter().any(|kv| {
                    let v = kv["Value"].as_str().unwrap_or_default();
                    req.input.query.iter().any(|(qk, qv)| {
                        kv["Key"].as_str().is_none_or(|k| glob(k, qk)) && glob(v, qv)
                    })
                })
            }),
        _ => true,
    }
}

fn priority(rule: &Value) -> u64 {
    match &rule["Priority"] {
        Value::Number(n) => n.as_u64().unwrap_or(u64::MAX),
        Value::String(s) => s.parse().unwrap_or(u64::MAX),
        _ => u64::MAX,
    }
}

fn query_string(input: &OpInput) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    input
        .query
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn lower_headers(input: &OpInput) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in &input.headers {
        let k = k.to_ascii_lowercase();
        match out.get_mut(&k) {
            Some(Value::String(s)) => {
                s.push(',');
                s.push_str(v);
            }
            _ => {
                out.insert(k, json!(v));
            }
        }
    }
    out
}

fn body_field(raw: &Bytes, headers: &Map<String, Value>) -> (String, bool) {
    let ct = headers
        .get("content-type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let textual = ct.is_empty()
        || ct.starts_with("text/")
        || ct.contains("json")
        || ct.contains("xml")
        || ct.contains("x-www-form-urlencoded")
        || ct.contains("javascript");
    match std::str::from_utf8(raw) {
        Ok(s) if textual => (s.to_string(), false),
        _ => (base64::engine::general_purpose::STANDARD.encode(raw), true),
    }
}

/// Maps a Lambda proxy response (`statusCode`, `headers`, `body`, `isBase64Encoded`) to HTTP.
/// With `loose`, as for function URLs, any other JSON result becomes a 200 JSON body.
fn proxy_response(outcome: &Outcome, loose: bool) -> OpOutput {
    if outcome.error.is_some() {
        return html_error(502, "Bad Gateway");
    }
    let parsed: Option<Value> = serde_json::from_slice(&outcome.payload).ok();
    let Some(Value::Object(r)) = parsed.clone().filter(|v| v.get("statusCode").is_some()) else {
        return match parsed {
            Some(v) if loose => match v {
                Value::String(s) => plain(200, "application/json", &s),
                other => OpOutput::json(other),
            },
            _ => html_error(502, "Bad Gateway"),
        };
    };
    let status = r["statusCode"]
        .as_u64()
        .or_else(|| r["statusCode"].as_str().and_then(|s| s.parse().ok()))
        .and_then(|s| u16::try_from(s).ok())
        .unwrap_or(502);
    let mut headers: Vec<(String, String)> = vec![];
    let mut content_type = None;
    let mut add = |k: &str, v: String| {
        if k.eq_ignore_ascii_case("content-type") {
            content_type = Some(v);
        } else {
            headers.push((k.to_string(), v));
        }
    };
    if let Some(h) = r.get("headers").and_then(Value::as_object) {
        for (k, v) in h {
            add(k, v.as_str().map_or_else(|| v.to_string(), String::from));
        }
    }
    if let Some(h) = r.get("multiValueHeaders").and_then(Value::as_object) {
        for (k, vs) in h {
            for v in strings(vs) {
                add(k, v);
            }
        }
    }
    for c in strings(r.get("cookies").unwrap_or(&Value::Null)) {
        add("set-cookie", c);
    }
    let text = match r.get("body") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    };
    let data = if r.get("isBase64Encoded") == Some(&json!(true)) {
        base64::engine::general_purpose::STANDARD
            .decode(text.as_bytes())
            .unwrap_or_default()
    } else {
        text.into_bytes()
    };
    let content_type = content_type.unwrap_or_else(|| {
        if loose {
            "application/json".into()
        } else {
            "application/octet-stream".into()
        }
    });
    OpOutput {
        status,
        headers,
        body: if data.is_empty() {
            Body::Empty
        } else {
            Body::Bytes {
                content_type,
                data: Bytes::from(data),
            }
        },
    }
}

impl HttpEndpoints {
    fn records(&self, ctx: &RequestContext, ty: &str, field: &str, value: &str) -> Vec<CrudRecord> {
        self.crud
            .list(&ctx.sandbox, ty, "")
            .into_iter()
            .filter(|r| {
                r.body[field]
                    .as_str()
                    .is_some_and(|v| v.eq_ignore_ascii_case(value))
            })
            .collect()
    }

    async fn load_balancer(&self, ctx: &RequestContext, req: &Request<'_>) -> Option<OpOutput> {
        let lb = self
            .records(ctx, "load_balancer", "DNSName", &req.host)
            .into_iter()
            .find(|r| r.body["LoadBalancerArn"].is_string())?;
        let arn = lb.body["LoadBalancerArn"].as_str().unwrap_or_default();
        let mut listeners = self.records(ctx, "listener", "LoadBalancerArn", arn);
        listeners.sort_by_key(|l| l.body["Port"].as_u64().unwrap_or(u64::MAX));
        let Some(listener) = listeners.first() else {
            return Some(html_error(503, "Service Temporarily Unavailable"));
        };
        let larn = listener.body["ListenerArn"].as_str().unwrap_or_default();
        let mut rules: Vec<Value> = self
            .records(ctx, "rule", "_ListenerArn", larn)
            .into_iter()
            .map(|r| r.body)
            .collect();
        rules.sort_by_key(priority);
        let actions = rules
            .iter()
            .find(|r| {
                r["Conditions"]
                    .as_array()
                    .is_some_and(|cs| cs.iter().all(|c| matches(c, req)))
            })
            .map(|r| r["Actions"].clone())
            .unwrap_or_else(|| listener.body["DefaultActions"].clone());
        Some(self.act(ctx, req, &actions).await)
    }

    async fn act(&self, ctx: &RequestContext, req: &Request<'_>, actions: &Value) -> OpOutput {
        let mut list: Vec<&Value> = actions
            .as_array()
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        list.sort_by_key(|a| a["Order"].as_u64().unwrap_or(u64::MAX));
        let Some(a) = list.into_iter().find(|a| {
            !a["Type"]
                .as_str()
                .unwrap_or_default()
                .starts_with("authenticate")
        }) else {
            return html_error(503, "Service Temporarily Unavailable");
        };
        match a["Type"].as_str().unwrap_or_default() {
            "fixed-response" => {
                let c = &a["FixedResponseConfig"];
                let status = c["StatusCode"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .or_else(|| c["StatusCode"].as_u64().and_then(|s| u16::try_from(s).ok()))
                    .unwrap_or(200);
                plain(
                    status,
                    c["ContentType"].as_str().unwrap_or("text/plain"),
                    c["MessageBody"].as_str().unwrap_or_default(),
                )
            }
            "redirect" => {
                let c = &a["RedirectConfig"];
                let host = req
                    .header("host")
                    .map_or(req.host.as_str(), |h| h.split(':').next().unwrap_or(h));
                let pick = |k: &str, default: &str| {
                    c[k].as_str()
                        .unwrap_or(default)
                        .replace("#{host}", host)
                        .replace("#{path}", req.path.trim_start_matches('/'))
                        .replace("#{port}", "80")
                        .replace("#{protocol}", "http")
                        .replace("#{query}", &query_string(req.input))
                };
                let protocol = pick("Protocol", "#{protocol}").to_ascii_lowercase();
                let port = pick("Port", "#{port}");
                let path = pick("Path", "/#{path}");
                let query = pick("Query", "#{query}");
                let mut loc = format!("{protocol}://{}", pick("Host", "#{host}"));
                if !matches!(
                    (protocol.as_str(), port.as_str()),
                    ("http", "80") | ("https", "443")
                ) {
                    loc.push_str(&format!(":{port}"));
                }
                loc.push_str(&path);
                if !query.is_empty() {
                    loc.push_str(&format!("?{query}"));
                }
                let status = if c["StatusCode"] == "HTTP_301" {
                    301
                } else {
                    302
                };
                OpOutput {
                    status,
                    headers: vec![("location".into(), loc)],
                    body: Body::Empty,
                }
            }
            "forward" => {
                let tg = a["TargetGroupArn"].as_str().map(String::from).or_else(|| {
                    a["ForwardConfig"]["TargetGroups"]
                        .as_array()?
                        .iter()
                        .find(|g| g["Weight"].as_u64() != Some(0))?["TargetGroupArn"]
                        .as_str()
                        .map(String::from)
                });
                self.forward(ctx, req, tg.as_deref().unwrap_or_default())
                    .await
            }
            _ => html_error(503, "Service Temporarily Unavailable"),
        }
    }

    async fn forward(&self, ctx: &RequestContext, req: &Request<'_>, tg: &str) -> OpOutput {
        let Some(group) = self
            .records(ctx, "target_group", "TargetGroupArn", tg)
            .pop()
        else {
            return html_error(503, "Service Temporarily Unavailable");
        };
        let Some(target) = group.body["_Targets"]
            .as_array()
            .and_then(|t| t.first())
            .and_then(|t| t["Id"].as_str())
        else {
            return html_error(503, "Service Temporarily Unavailable");
        };
        if group.body["TargetType"] != "lambda" {
            return html_error(502, "Bad Gateway");
        }
        let headers = lower_headers(req.input);
        let (body, b64) = body_field(&req.input.raw, &headers);
        let query: Map<String, Value> = req
            .input
            .query
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        let event = json!({
            "requestContext": {"elb": {"targetGroupArn": tg}},
            "httpMethod": req.input.method,
            "path": req.path,
            "queryStringParameters": query,
            "headers": headers,
            "body": body,
            "isBase64Encoded": b64,
        });
        let payload = Bytes::from(event.to_string());
        match Functions::global()
            .invoke_target_in(self.lambda_origin(ctx), "aws:lambda", ctx, target, payload)
            .await
        {
            Some(o) => proxy_response(&o, false),
            None => html_error(502, "Bad Gateway"),
        }
    }

    async fn function_url(&self, ctx: &RequestContext, req: &Request<'_>, id: &str) -> OpOutput {
        let headers = lower_headers(req.input);
        let (body, b64) = body_field(&req.input.raw, &headers);
        let now = self.host.clock.now();
        let cookies: Vec<String> = headers
            .get("cookie")
            .and_then(Value::as_str)
            .map(|c| c.split(';').map(|s| s.trim().to_string()).collect())
            .unwrap_or_default();
        let mut query: Map<String, Value> = Map::new();
        for (k, v) in &req.input.query {
            match query.get_mut(k) {
                Some(Value::String(s)) => {
                    s.push(',');
                    s.push_str(v);
                }
                _ => {
                    query.insert(k.clone(), json!(v));
                }
            }
        }
        let account = match &ctx.scope {
            mcle_sdk::Scope::Aws { account, .. } => account.clone(),
            _ => String::new(),
        };
        let mut event = json!({
            "version": "2.0",
            "routeKey": "$default",
            "rawPath": req.path,
            "rawQueryString": query_string(req.input),
            "headers": headers,
            "requestContext": {
                "accountId": account,
                "apiId": id,
                "domainName": req.host,
                "domainPrefix": id,
                "http": {
                    "method": req.input.method,
                    "path": req.path,
                    "protocol": "HTTP/1.1",
                    "sourceIp": "127.0.0.1",
                    "userAgent": headers.get("user-agent").cloned().unwrap_or(json!("")),
                },
                "requestId": ctx.request_id,
                "routeKey": "$default",
                "stage": "$default",
                "time": now.format(EVENT_TIME).unwrap_or_default(),
                "timeEpoch": now.unix_timestamp_nanos() / 1_000_000,
            },
            "isBase64Encoded": b64,
        });
        if !cookies.is_empty() {
            event["cookies"] = json!(cookies);
        }
        if !query.is_empty() {
            event["queryStringParameters"] = Value::Object(query);
        }
        if !req.input.raw.is_empty() {
            event["body"] = json!(body);
        }
        let payload = Bytes::from(event.to_string());
        match Functions::global()
            .invoke_target_in(self.lambda_origin(ctx), "aws:lambda-url", ctx, id, payload)
            .await
        {
            Some(o) => proxy_response(&o, true),
            None => plain(404, "application/json", r#"{"Message":null}"#),
        }
    }
}

const EVENT_TIME: &[time::format_description::FormatItem<'static>] = time::macros::format_description!(
    "[day]/[month repr:short]/[year]:[hour]:[minute]:[second] +0000"
);

impl HttpEndpoints {
    /// Calls made here run Lambda functions and are listed under Lambda.
    fn lambda_origin(&self, ctx: &RequestContext) -> mcle_runtime::Origin {
        mcle_runtime::Origin {
            sandbox: ctx.sandbox.clone(),
            cloud: ctx.cloud.clone(),
            service: "lambda",
            time: self.host.clock.now(),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for HttpEndpoints {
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
        let host = input.param("Host").unwrap_or_default().to_ascii_lowercase();
        let after = input
            .path
            .strip_prefix(PREFIX)
            .and_then(|p| p.split_once('/'))
            .map_or(String::new(), |(_, rest)| rest.to_string());
        let req = Request {
            host: host.split(':').next().unwrap_or_default().to_string(),
            path: format!("/{after}"),
            input: &input,
        };
        if let Some((id, _)) = req.host.split_once(".lambda-url.") {
            return Ok(self.function_url(ctx, &req, id).await);
        }
        Ok(self
            .load_balancer(ctx, &req)
            .await
            .unwrap_or_else(|| html_error(404, "Not Found")))
    }
}

#[cfg(test)]
mod tests {
    use super::glob;

    #[test]
    fn globs() {
        assert!(glob("/api/*", "/api/users/1"));
        assert!(glob("*.example.com", "www.example.com"));
        assert!(glob("/img/?.png", "/img/a.png"));
        assert!(!glob("/api/*", "/web"));
        assert!(glob("*", ""));
    }
}
