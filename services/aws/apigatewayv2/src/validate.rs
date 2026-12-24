//! Rejects what the data plane would not honour, so no option is silently ignored.

use crate::bad_request;
use mcle_cloud_aws::apigw::{lambda_arn, literal_template};
use mcle_cloud_aws::egress;
use mcle_cloud_aws::websocket::selection_expression;
use mcle_sdk::CloudError;
use serde_json::{Map, Value};

type Body = Map<String, Value>;

fn unsupported(what: &str) -> CloudError {
    bad_request(format!("MCLE does not support {what}"))
}

/// A member that is present and not an empty string, object or list.
fn set(b: &Body, k: &str) -> bool {
    match b.get(k) {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(_) => true,
    }
}

fn text<'a>(b: &'a Body, k: &str) -> &'a str {
    b.get(k).and_then(Value::as_str).unwrap_or_default()
}

pub fn api(b: &Body, websocket: bool) -> Result<(), CloudError> {
    match b.get("protocolType").and_then(Value::as_str) {
        None => {}
        Some("HTTP") if !websocket => {}
        Some("WEBSOCKET") if websocket => {}
        Some(p @ ("HTTP" | "WEBSOCKET")) => {
            return Err(bad_request(format!(
                "The protocol type of an API cannot change to {p}"
            )))
        }
        Some(p) => return Err(bad_request(format!("Invalid protocol type {p}"))),
    }
    if set(b, "credentialsArn") {
        return Err(unsupported("integration credentials"));
    }
    let expression = text(b, "routeSelectionExpression");
    if websocket {
        if set(b, "corsConfiguration") {
            return Err(bad_request(
                "CORS configuration is only supported on HTTP APIs",
            ));
        }
        if b.contains_key("routeSelectionExpression") && !selection_expression(expression) {
            return Err(unsupported(&format!(
                "the route selection expression {expression}: use $request.body.<property>"
            )));
        }
    } else if set(b, "routeSelectionExpression") && expression != "$request.method $request.path" {
        return Err(bad_request(
            "HTTP APIs require the route selection expression $request.method $request.path",
        ));
    }
    Ok(())
}

pub fn route_key(key: &str, websocket: bool) -> Result<(), CloudError> {
    if websocket {
        let reserved = matches!(key, "$connect" | "$disconnect" | "$default");
        return if reserved || (!key.is_empty() && key.len() <= 512 && !key.starts_with('$')) {
            Ok(())
        } else {
            Err(bad_request(format!("Invalid route key {key}")))
        };
    }
    if key == "$default" {
        return Ok(());
    }
    let invalid = || {
        bad_request(format!("The provided route key is not formatted properly for HTTP protocol. Format should be <HTTP METHOD> /<RESOURCE PATH> or \"$default\": {key}"))
    };
    let (method, path) = key.split_once(' ').ok_or_else(invalid)?;
    let methods = [
        "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "ANY",
    ];
    if !methods.contains(&method) || !path.starts_with('/') || path.contains(' ') {
        return Err(invalid());
    }
    let segs: Vec<&str> = path.split('/').collect();
    if segs
        .iter()
        .enumerate()
        .any(|(i, s)| s.ends_with("+}") && i + 1 != segs.len())
    {
        return Err(invalid());
    }
    Ok(())
}

pub fn route(b: &Body, doc: &Value) -> Result<(), CloudError> {
    let websocket = doc["api"]["protocolType"] == "WEBSOCKET";
    route_key(text(b, "routeKey"), websocket)?;
    for k in [
        "requestModels",
        "requestParameters",
        "modelSelectionExpression",
    ] {
        if set(b, k) {
            return Err(unsupported(k));
        }
    }
    let response = "routeResponseSelectionExpression";
    if set(b, response) {
        if !websocket {
            return Err(unsupported(response));
        }
        if text(b, response) != "$default" {
            return Err(bad_request(
                "RouteResponseSelectionExpression must be $default",
            ));
        }
    }
    if b.get("apiKeyRequired") == Some(&Value::Bool(true)) {
        return Err(unsupported("API keys on HTTP API routes"));
    }
    if set(b, "target") {
        let t = text(b, "target");
        let known = t
            .strip_prefix("integrations/")
            .is_some_and(|i| doc["integrations"].get(i).is_some());
        if !known {
            return Err(bad_request(format!("Invalid target {t}")));
        }
    }
    let kind = text(b, "authorizationType");
    if websocket && kind != "NONE" {
        if text(b, "routeKey") != "$connect" {
            return Err(bad_request(
                "Authorization is only supported on the $connect route",
            ));
        }
        if kind == "AWS_IAM" {
            return Ok(());
        }
        if kind == "JWT" {
            return Err(bad_request(
                "WebSocket APIs do not support JWT authorization",
            ));
        }
    }
    match kind {
        "NONE" => Ok(()),
        "JWT" | "CUSTOM" => {
            let want = if kind == "JWT" { "JWT" } else { "REQUEST" };
            let a = &doc["authorizers"][text(b, "authorizerId")];
            if a["authorizerType"] == want {
                Ok(())
            } else {
                Err(bad_request(format!(
                    "AuthorizationType {kind} needs the AuthorizerId of a {want} authorizer"
                )))
            }
        }
        "AWS_IAM" => Err(unsupported("AWS_IAM authorization on routes")),
        other => Err(bad_request(format!("Invalid authorization type {other}"))),
    }
}

pub fn integration(b: &Body, public_base: &str, websocket: bool) -> Result<(), CloudError> {
    let mock = websocket && text(b, "integrationType") == "MOCK";
    for k in [
        "integrationSubtype",
        "connectionId",
        "credentialsArn",
        "requestParameters",
        "requestTemplates",
        "responseParameters",
        "templateSelectionExpression",
        "contentHandlingStrategy",
        "tlsConfig",
    ] {
        // A MOCK integration's templates are honoured when they are plain text.
        if mock && matches!(k, "requestTemplates" | "templateSelectionExpression") {
            continue;
        }
        if set(b, k) {
            return Err(unsupported(match k {
                "tlsConfig" => "TLS configuration (mutual TLS) on integrations",
                "requestTemplates" => "VTL mapping templates",
                _ => k,
            }));
        }
    }
    let templates = b.get("requestTemplates").and_then(Value::as_object);
    if templates.is_some_and(|t| {
        t.values()
            .any(|v| !v.as_str().is_some_and(literal_template))
    }) {
        return Err(unsupported("VTL mapping templates"));
    }
    if set(b, "passthroughBehavior") && text(b, "passthroughBehavior") != "WHEN_NO_MATCH" && !mock {
        return Err(unsupported("passthroughBehavior"));
    }
    if set(b, "connectionType") && text(b, "connectionType") != "INTERNET" {
        return Err(unsupported("VPC links"));
    }
    if websocket && text(b, "payloadFormatVersion") != "1.0" {
        return Err(bad_request(
            "WebSocket APIs only support PayloadFormatVersion 1.0",
        ));
    }
    if !matches!(text(b, "payloadFormatVersion"), "1.0" | "2.0") {
        return Err(bad_request("PayloadFormatVersion must be 1.0 or 2.0"));
    }
    if b.get("timeoutInMillis")
        .and_then(Value::as_u64)
        .is_some_and(|t| !(50..=if websocket { 29_000 } else { 30_000 }).contains(&t))
    {
        return Err(bad_request(if websocket {
            "TimeoutInMillis must be between 50 and 29000"
        } else {
            "TimeoutInMillis must be between 50 and 30000"
        }));
    }
    if mock {
        return Ok(());
    }
    let uri = text(b, "integrationUri");
    if uri.is_empty() {
        return Err(bad_request("IntegrationUri is required"));
    }
    match text(b, "integrationType") {
        // Stage variables are only known when a request arrives.
        "AWS_PROXY" if uri.contains("${") || lambda_arn(uri).is_some() => Ok(()),
        "AWS_PROXY" => Err(bad_request(
            "MCLE supports AWS_PROXY integrations with Lambda functions only",
        )),
        "HTTP_PROXY" if uri.contains(['{', '$']) => Ok(()),
        "HTTP_PROXY" => egress::target(uri, public_base)
            .map(|_| ())
            .map_err(bad_request),
        t => Err(unsupported(&format!(
            "{t} integrations on {} APIs",
            if websocket { "WebSocket" } else { "HTTP" }
        ))),
    }
}

pub fn authorizer(b: &Body, websocket: bool) -> Result<(), CloudError> {
    if websocket {
        return websocket_authorizer(b);
    }
    if set(b, "authorizerCredentialsArn") {
        return Err(unsupported("authorizer credentials"));
    }
    if set(b, "identityValidationExpression") {
        return Err(unsupported("identityValidationExpression"));
    }
    if text(b, "name").is_empty() {
        return Err(bad_request("Name is required"));
    }
    let sources = b
        .get("identitySource")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    match text(b, "authorizerType") {
        "JWT" => {
            let c = b.get("jwtConfiguration");
            if !c.is_some_and(|c| c["issuer"].is_string() && c["audience"].is_array()) {
                return Err(bad_request(
                    "JWT authorizers need JwtConfiguration with Issuer and Audience",
                ));
            }
            let ok = sources.iter().all(|s| {
                s.as_str().is_some_and(|s| {
                    s.starts_with("$request.header.") || s.starts_with("$request.querystring.")
                })
            });
            if sources.is_empty() || !ok {
                return Err(bad_request(
                    "JWT authorizers need a header or query string IdentitySource",
                ));
            }
            Ok(())
        }
        "REQUEST" => {
            if lambda_arn(text(b, "authorizerUri")).is_none()
                && !text(b, "authorizerUri").contains("${")
            {
                return Err(bad_request("AuthorizerUri must name a Lambda function"));
            }
            if !matches!(text(b, "authorizerPayloadFormatVersion"), "1.0" | "2.0") {
                return Err(bad_request(
                    "AuthorizerPayloadFormatVersion must be 1.0 or 2.0",
                ));
            }
            if b.get("enableSimpleResponses") == Some(&Value::Bool(true))
                && text(b, "authorizerPayloadFormatVersion") != "2.0"
            {
                return Err(bad_request("Simple responses need payload format 2.0"));
            }
            Ok(())
        }
        t => Err(bad_request(format!("Invalid authorizer type {t}"))),
    }
}

fn websocket_authorizer(b: &Body) -> Result<(), CloudError> {
    for k in [
        "authorizerCredentialsArn",
        "identityValidationExpression",
        "jwtConfiguration",
        "enableSimpleResponses",
        "authorizerResultTtlInSeconds",
    ] {
        if set(b, k) && b.get(k) != Some(&Value::Bool(false)) && b.get(k) != Some(&0.into()) {
            return Err(unsupported(&format!("{k} on WebSocket authorizers")));
        }
    }
    if text(b, "name").is_empty() {
        return Err(bad_request("Name is required"));
    }
    if text(b, "authorizerType") != "REQUEST" {
        return Err(bad_request(
            "WebSocket APIs only support REQUEST authorizers",
        ));
    }
    if lambda_arn(text(b, "authorizerUri")).is_none() && !text(b, "authorizerUri").contains("${") {
        return Err(bad_request("AuthorizerUri must name a Lambda function"));
    }
    if !matches!(text(b, "authorizerPayloadFormatVersion"), "" | "1.0") {
        return Err(bad_request(
            "WebSocket authorizers only support payload format 1.0",
        ));
    }
    let known = [
        "route.request.header.",
        "route.request.querystring.",
        "stageVariables.",
        "context.",
    ];
    let sources = b.get("identitySource").and_then(Value::as_array);
    if sources.is_some_and(|a| {
        !a.iter().all(|s| {
            s.as_str()
                .is_some_and(|s| known.iter().any(|k| s.starts_with(k)))
        })
    }) {
        return Err(bad_request(
            "IdentitySource must use route.request.header, route.request.querystring, stageVariables or context",
        ));
    }
    Ok(())
}

pub fn route_response(b: &Body, key_required: bool) -> Result<(), CloudError> {
    for k in [
        "modelSelectionExpression",
        "responseModels",
        "responseParameters",
    ] {
        if set(b, k) {
            return Err(unsupported(k));
        }
    }
    if (key_required || b.contains_key("routeResponseKey"))
        && text(b, "routeResponseKey") != "$default"
    {
        return Err(bad_request("RouteResponseKey must be $default"));
    }
    Ok(())
}

pub fn stage_name(name: &str) -> Result<(), CloudError> {
    let ok = name == "$default"
        || (!name.is_empty()
            && name.len() <= 128
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    if ok {
        Ok(())
    } else {
        Err(bad_request(format!("Invalid stage name {name}")))
    }
}

/// Settings of a stage request that would need logging or throttling MCLE does not do.
pub fn stage(changed: &Body) -> Result<(), CloudError> {
    for k in ["accessLogSettings", "routeSettings", "clientCertificateId"] {
        if set(changed, k) {
            return Err(unsupported(k));
        }
    }
    let d = changed.get("defaultRouteSettings");
    let on = d.is_some_and(|d| {
        d["dataTraceEnabled"] == true
            || d["detailedMetricsEnabled"] == true
            || d["loggingLevel"].as_str().is_some_and(|l| l != "OFF")
            || d["throttlingBurstLimit"].as_f64().is_some_and(|v| v > 0.0)
            || d["throttlingRateLimit"].as_f64().is_some_and(|v| v > 0.0)
    });
    if on {
        return Err(unsupported("route throttling, logging or detailed metrics"));
    }
    Ok(())
}
