//! REST API invocations: Lambda proxy, HTTP proxy and MOCK integrations.

use crate::{auth, backend_response, function_payload, message, refusal};
use crate::{ExecuteApi, Request, HOPS, HOP_BY_HOP, MAX_HOPS};
use base64::Engine as _;
use mcle_cloud_aws::apigw::{self, Matched, KEYS_NS, PLANS_NS};
use mcle_cloud_aws::http_event::{plain, proxy_response, query_string};
use mcle_cloud_aws::{egress, outbound};
use mcle_sdk::{Body, OpOutput};
use serde_json::{json, Map, Value};
use std::time::Duration;

fn internal(status: u16) -> OpOutput {
    message(status, "Internal server error")
}

/// Whether `content_type` is one of the API's binary media types.
fn binary(api: &Value, content_type: &str) -> bool {
    let ct = content_type.split(';').next().unwrap_or_default().trim();
    api["binaryMediaTypes"].as_array().is_some_and(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .any(|t| t == "*/*" || t.eq_ignore_ascii_case(ct))
    })
}

impl Request<'_> {
    /// The REST API proxy event, also what a `REQUEST` authorizer receives.
    pub fn rest_event(&self, m: &Matched, authorizer: &Value, api_key: Option<&str>) -> Value {
        let mut e = self.event_v1(m, &Value::Null);
        let ct = self.header("content-type").unwrap_or_default();
        let b64 = !self.input.raw.is_empty() && binary(&m.api, ct);
        if !self.input.raw.is_empty() {
            e["body"] = json!(if b64 {
                base64::engine::general_purpose::STANDARD.encode(&self.input.raw)
            } else {
                String::from_utf8_lossy(&self.input.raw).into_owned()
            });
        }
        e["isBase64Encoded"] = json!(b64);
        e["path"] = json!(m.path);
        if let Some(o) = e.as_object_mut() {
            o.remove("version");
        }
        let context = &mut e["requestContext"];
        context["path"] = json!(format!("/{}{}", m.stage_name, m.path));
        context["resourcePath"] = json!(m.route_path);
        if let Some(key) = api_key {
            context["identity"]["apiKey"] = json!(key);
        }
        if !authorizer.is_null() {
            context["authorizer"] = authorizer.clone();
        }
        e
    }
}

impl ExecuteApi {
    /// The request's API key, when it is enabled and a usage plan grants it this stage.
    fn api_key(&self, req: &Request<'_>, m: &Matched) -> Option<String> {
        let value = req.header("x-api-key")?;
        let prefix = format!("{}/{}/", m.account, m.region);
        let sb = &req.ctx.sandbox;
        let (_, key) = self
            .host
            .state
            .list(KEYS_NS, sb, &prefix)
            .into_iter()
            .find(|(_, k)| k["value"] == value && k["enabled"] == true)?;
        self.host
            .state
            .list(PLANS_NS, sb, &prefix)
            .into_iter()
            .any(|(_, p)| {
                p["keys"]
                    .as_array()
                    .is_some_and(|k| k.iter().any(|k| *k == key["id"]))
                    && p["apiStages"].as_array().is_some_and(|s| {
                        s.iter()
                            .any(|s| s["apiId"] == m.api_id && s["stage"] == m.stage_name)
                    })
            })
            .then(|| value.to_string())
    }

    pub(crate) async fn serve_rest(
        &self,
        req: &Request<'_>,
        account: &str,
        region: &str,
        api_id: &str,
        doc: &Value,
    ) -> OpOutput {
        if doc["api"]["disableExecuteApiEndpoint"] == true {
            return message(403, "Forbidden");
        }
        let method = &req.input.method;
        let m = match apigw::resolve_rest(account, region, api_id, doc, method, &req.path) {
            Ok(m) => m,
            Err(true) => return message(403, "Missing Authentication Token"),
            Err(false) => return message(403, "Forbidden"),
        };
        let api_key = if m.route["apiKeyRequired"] == true {
            match self.api_key(req, &m) {
                Some(k) => Some(k),
                None => return message(403, "Forbidden"),
            }
        } else {
            None
        };
        let authorizer = match auth::rest_api(&m, req).await {
            Ok(a) => a,
            Err(r) => return refusal(r),
        };
        if let Some(refused) = validate(req, &m) {
            return message(400, &refused);
        }
        let integration = &m.route["methodIntegration"];
        let timeout =
            Duration::from_millis(integration["timeoutInMillis"].as_u64().unwrap_or(29_000));
        match integration["type"].as_str() {
            Some("AWS_PROXY") => {
                let event = req.rest_event(&m, &authorizer, api_key.as_deref());
                let Some(arn) = m.lambda(&integration["uri"]) else {
                    return internal(502);
                };
                match tokio::time::timeout(timeout, function_payload(req, &m, &arn, &event)).await {
                    Err(_) => message(504, "Endpoint request timed out"),
                    Ok(Some(o)) if o.error.is_none() => lambda_result(&m, &o.payload),
                    Ok(_) => internal(502),
                }
            }
            Some("HTTP_PROXY") => rest_proxy(req, &m, integration, timeout).await,
            Some("MOCK") => mock(req, integration),
            _ => internal(500),
        }
    }
}

/// What the method's request validator refuses, as its deployment recorded it.
fn validate(req: &Request<'_>, m: &Matched) -> Option<String> {
    let validation = m.route.get("validation")?;
    if validation["parameters"] == true {
        let missing: Vec<&str> = m.route["requestParameters"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, required)| *required == &Value::Bool(true))
            .filter_map(|(name, _)| name.strip_prefix("method.request."))
            .filter_map(|name| {
                let (place, name) = name.split_once('.')?;
                let there = match place {
                    "querystring" => req.input.query.iter().any(|(k, _)| k == name),
                    "header" => req.header(name).is_some(),
                    _ => m.params.get(name).is_some(),
                };
                (!there).then_some(name)
            })
            .collect();
        if !missing.is_empty() {
            return Some(format!(
                "Missing required request parameters: [{}]",
                missing.join(", ")
            ));
        }
    }
    let schemas = &validation["schemas"];
    let content = req.header("content-type").unwrap_or("application/json");
    let content = content.split(';').next().unwrap_or_default().trim();
    let schema = schemas
        .get(content)
        .or_else(|| schemas.get("application/json"))?;
    let valid =
        serde_json::from_slice::<Value>(&req.input.raw).is_ok_and(|body| conforms(&body, schema));
    (!valid).then(|| "Invalid request body".to_string())
}

/// The JSON schema keywords a deployment lets a model use.
fn conforms(v: &Value, schema: &Value) -> bool {
    let is = |t: &str| match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        _ => false,
    };
    let typed = match &schema["type"] {
        Value::String(t) => is(t),
        Value::Array(a) => a.iter().filter_map(Value::as_str).any(is),
        _ => true,
    };
    let bound = |k: &str, n: f64, least: bool| {
        schema[k]
            .as_f64()
            .is_none_or(|b| if least { n >= b } else { n <= b })
    };
    typed
        && schema["enum"].as_array().is_none_or(|e| e.contains(v))
        && match v {
            Value::String(s) => {
                let n = s.chars().count() as f64;
                bound("minLength", n, true) && bound("maxLength", n, false)
            }
            Value::Number(x) => x
                .as_f64()
                .is_none_or(|n| bound("minimum", n, true) && bound("maximum", n, false)),
            Value::Array(a) => {
                let n = a.len() as f64;
                bound("minItems", n, true)
                    && bound("maxItems", n, false)
                    && a.iter().all(|x| conforms(x, &schema["items"]))
            }
            Value::Object(o) => {
                let mut required = schema["required"].as_array().into_iter().flatten();
                required.all(|k| k.as_str().is_some_and(|k| o.contains_key(k)))
                    && o.iter().all(|(k, x)| match schema["properties"].get(k) {
                        Some(s) => conforms(x, s),
                        None => match &schema["additionalProperties"] {
                            Value::Bool(allowed) => *allowed,
                            s => conforms(x, s),
                        },
                    })
            }
            _ => true,
        }
}

fn lambda_result(m: &Matched, payload: &[u8]) -> OpOutput {
    let Ok(mut result) = serde_json::from_slice::<Value>(payload) else {
        return internal(502);
    };
    // Without binary media types the base64 text is passed on as it is.
    if m.api["binaryMediaTypes"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        if let Some(o) = result.as_object_mut() {
            o.remove("isBase64Encoded");
        }
    }
    let typed = ["headers", "multiValueHeaders"].iter().any(|k| {
        result[*k]
            .as_object()
            .is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("content-type")))
    });
    let Some(mut out) = proxy_response(result.to_string().as_bytes(), false) else {
        return internal(502);
    };
    if let Body::Bytes { content_type, .. } = &mut out.body {
        if !typed {
            *content_type = "application/json".into();
        }
    }
    out
}

async fn rest_proxy(
    req: &Request<'_>,
    m: &Matched,
    integration: &Value,
    timeout: Duration,
) -> OpOutput {
    let hops: u32 = req.header(HOPS).and_then(|v| v.parse().ok()).unwrap_or(0);
    if hops >= MAX_HOPS {
        return message(508, "Loop Detected");
    }
    let mut url = apigw::substitute(
        integration["uri"].as_str().unwrap_or_default(),
        m.stage_variables(),
    );
    let mut query = req.input.query.clone();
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
    let empty = Map::new();
    let mappings = integration["requestParameters"]
        .as_object()
        .unwrap_or(&empty);
    for (to, from) in mappings {
        let from = from.as_str().unwrap_or_default();
        let value = if let Some(literal) = from.strip_prefix('\'') {
            Some(literal.trim_end_matches('\'').to_string())
        } else if let Some(n) = from.strip_prefix("method.request.path.") {
            m.params.get(n).and_then(Value::as_str).map(str::to_string)
        } else if let Some(n) = from.strip_prefix("method.request.querystring.") {
            req.query(n).map(str::to_string)
        } else {
            from.strip_prefix("method.request.header.")
                .and_then(|n| req.header(n))
                .map(str::to_string)
        };
        let Some(value) = value else { continue };
        if let Some(n) = to.strip_prefix("integration.request.path.") {
            url = url.replace(&format!("{{{n}}}"), &value);
        } else if let Some(n) = to.strip_prefix("integration.request.querystring.") {
            query.retain(|(k, _)| k != n);
            query.push((n.to_string(), value));
        } else if let Some(n) = to.strip_prefix("integration.request.header.") {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case(n));
            headers.push((n.to_ascii_lowercase(), value));
        }
    }
    let mut target = match egress::target(&url, req.public_base) {
        Ok(t) => t,
        Err(why) => return message(502, &why),
    };
    target.push_query(&query_string(&query));
    headers.push(("x-forwarded-proto".into(), "https".into()));
    headers.push((HOPS.into(), (hops + 1).to_string()));
    let method = match integration["httpMethod"].as_str() {
        Some("ANY") | None => req.input.method.as_str(),
        Some(m) => m,
    };
    match outbound::send(&target, method, &headers, req.input.raw.clone(), timeout).await {
        Ok(r) => backend_response(r),
        Err(e) if e == "timed out" => message(504, "Endpoint request timed out"),
        Err(_) => internal(502),
    }
}

/// A MOCK integration: the request template names a status code, which selects the integration
/// response whose literal template and headers are returned.
fn mock(req: &Request<'_>, integration: &Value) -> OpOutput {
    let ct = req
        .header("content-type")
        .and_then(|c| c.split(';').next())
        .unwrap_or("application/json");
    let source = integration["requestTemplates"]
        .get(ct)
        .and_then(Value::as_str)
        .map_or_else(
            || String::from_utf8_lossy(&req.input.raw).into_owned(),
            str::to_string,
        );
    let status = serde_json::from_str::<Value>(&source)
        .ok()
        .and_then(|v| v["statusCode"].as_u64());
    let Some(status) = status.map(|s| s.to_string()) else {
        return internal(500);
    };
    let responses = integration["integrationResponses"].as_object();
    let pattern = |r: &Value| {
        r["selectionPattern"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let chosen = responses.and_then(|all| {
        all.values()
            .find(|r| pattern(r) == status)
            .or_else(|| all.get(&status).filter(|r| pattern(r).is_empty()))
            .or_else(|| all.values().find(|r| pattern(r).is_empty()))
    });
    let Some(r) = chosen else {
        return internal(500);
    };
    let code = r["statusCode"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    let templates = r["responseTemplates"].as_object();
    let (content_type, body) = templates
        .and_then(|t| {
            t.get_key_value("application/json")
                .or_else(|| t.iter().next())
        })
        .map_or(("application/json", ""), |(k, v)| {
            (k.as_str(), v.as_str().unwrap_or_default())
        });
    let mut out = plain(code, content_type, body);
    for (k, v) in r["responseParameters"].as_object().into_iter().flatten() {
        if let (Some(name), Some(value)) = (k.strip_prefix("method.response.header."), v.as_str()) {
            let value = value.trim_matches('\'').to_string();
            if name.eq_ignore_ascii_case("content-type") {
                out.body = Body::Text {
                    content_type: value,
                    data: body.into(),
                };
            } else {
                out.headers.push((name.to_string(), value));
            }
        }
    }
    out
}
