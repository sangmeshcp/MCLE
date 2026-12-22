//! Rejects what the data plane would not honour, so no option is silently ignored.

use crate::bad_request;
use mcle_cloud_aws::apigw::lambda_arn;
use mcle_cloud_aws::egress;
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

pub fn api(b: &Body) -> Result<(), CloudError> {
    match b.get("protocolType").and_then(Value::as_str) {
        None | Some("HTTP") => {}
        Some("WEBSOCKET") => return Err(unsupported("WebSocket APIs")),
        Some(p) => return Err(bad_request(format!("Invalid protocol type {p}"))),
    }
    if set(b, "credentialsArn") {
        return Err(unsupported("integration credentials"));
    }
    if set(b, "routeSelectionExpression")
        && text(b, "routeSelectionExpression") != "$request.method $request.path"
    {
        return Err(bad_request(
            "HTTP APIs require the route selection expression $request.method $request.path",
        ));
    }
    Ok(())
}

pub fn route_key(key: &str) -> Result<(), CloudError> {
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
    route_key(text(b, "routeKey"))?;
    for k in [
        "requestModels",
        "requestParameters",
        "modelSelectionExpression",
        "routeResponseSelectionExpression",
    ] {
        if set(b, k) {
            return Err(unsupported(k));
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

pub fn integration(b: &Body, public_base: &str) -> Result<(), CloudError> {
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
        if set(b, k) {
            return Err(unsupported(match k {
                "tlsConfig" => "TLS configuration (mutual TLS) on integrations",
                "requestTemplates" => "VTL mapping templates",
                _ => k,
            }));
        }
    }
    if set(b, "passthroughBehavior") && text(b, "passthroughBehavior") != "WHEN_NO_MATCH" {
        return Err(unsupported("passthroughBehavior"));
    }
    if set(b, "connectionType") && text(b, "connectionType") != "INTERNET" {
        return Err(unsupported("VPC links"));
    }
    if !matches!(text(b, "payloadFormatVersion"), "1.0" | "2.0") {
        return Err(bad_request("PayloadFormatVersion must be 1.0 or 2.0"));
    }
    if b.get("timeoutInMillis")
        .and_then(Value::as_u64)
        .is_some_and(|t| !(50..=30_000).contains(&t))
    {
        return Err(bad_request("TimeoutInMillis must be between 50 and 30000"));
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
        t => Err(unsupported(&format!("{t} integrations on HTTP APIs"))),
    }
}

pub fn authorizer(b: &Body) -> Result<(), CloudError> {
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
