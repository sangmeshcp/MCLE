//! Rejects what the data plane would not honour, so no option is silently ignored.

use crate::bad_request;
use mcle_cloud_aws::apigw::{lambda_arn, literal_template};
use mcle_cloud_aws::egress;
use mcle_sdk::CloudError;
use serde_json::{Map, Value};

type Body = Map<String, Value>;

fn unsupported(what: &str) -> CloudError {
    bad_request(format!("MCLE does not support {what}"))
}

fn set(b: &Body, k: &str) -> bool {
    match b.get(k) {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(_) => true,
    }
}

fn text<'a>(b: &'a Body, k: &str) -> &'a str {
    b.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn reject(b: &Body, keys: &[&str]) -> Result<(), CloudError> {
    match keys.iter().find(|k| set(b, k)) {
        Some(k) => Err(unsupported(k)),
        None => Ok(()),
    }
}

pub fn rest_api(b: &Body) -> Result<(), CloudError> {
    if text(b, "name").is_empty() {
        return Err(bad_request("A name is required"));
    }
    reject(b, &["cloneFrom", "policy", "minimumCompressionSize"])?;
    if !matches!(text(b, "apiKeySource"), "" | "HEADER") {
        return Err(unsupported("API keys from authorizers"));
    }
    let types = b.get("endpointConfiguration").map(|e| &e["types"]);
    if types
        .and_then(Value::as_array)
        .is_some_and(|t| t.iter().any(|t| t == "PRIVATE"))
        || b.get("endpointConfiguration").is_some_and(|e| {
            e["vpcEndpointIds"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        })
    {
        return Err(unsupported("private APIs"));
    }
    Ok(())
}

pub fn path_part(part: &str) -> Result<(), CloudError> {
    let param = part.strip_prefix('{').and_then(|p| p.strip_suffix('}'));
    let name = param.map_or(part, |p| p.strip_suffix('+').unwrap_or(p));
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-:~".contains(c));
    if ok {
        Ok(())
    } else {
        Err(bad_request(format!(
            "Resource's path part only allow a-zA-Z0-9._-:~ and curly braces at the beginning and the end: {part}"
        )))
    }
}

pub fn method(b: &Body, doc: &Value) -> Result<(), CloudError> {
    let validator = text(b, "requestValidatorId");
    if !validator.is_empty() && doc["validators"].get(validator).is_none() {
        return Err(bad_request(
            "Invalid Request Validator identifier specified",
        ));
    }
    let models = b.get("requestModels").and_then(Value::as_object);
    for name in models.into_iter().flat_map(Map::values) {
        let name = name.as_str().unwrap_or_default();
        if doc["models"].get(name).is_none() {
            return Err(bad_request(format!(
                "Invalid model identifier specified: {name}"
            )));
        }
    }
    match text(b, "authorizationType") {
        "NONE" => Ok(()),
        "CUSTOM" => {
            if doc["authorizers"].get(text(b, "authorizerId")).is_some() {
                Ok(())
            } else {
                Err(bad_request("Invalid authorizer ID specified"))
            }
        }
        "AWS_IAM" => Err(unsupported("AWS_IAM authorization")),
        "COGNITO_USER_POOLS" => Err(unsupported("Cognito user pool authorizers")),
        other => Err(bad_request(format!("Invalid authorization type {other}"))),
    }
}

/// Parameter mappings the proxy applies: a request value or a `'literal'`.
fn mapping(b: &Body) -> Result<(), CloudError> {
    let Some(m) = b.get("requestParameters").and_then(Value::as_object) else {
        return Ok(());
    };
    for (to, from) in m {
        let from = from.as_str().unwrap_or_default();
        let to_ok = ["path", "querystring", "header"]
            .iter()
            .any(|k| to.starts_with(&format!("integration.request.{k}.")));
        let from_ok = (from.len() >= 2 && from.starts_with('\'') && from.ends_with('\''))
            || ["path", "querystring", "header"]
                .iter()
                .any(|k| from.starts_with(&format!("method.request.{k}.")));
        if !to_ok || !from_ok {
            return Err(unsupported(&format!("the parameter mapping {to} = {from}")));
        }
    }
    Ok(())
}

fn templates(b: &Body, k: &str) -> Result<(), CloudError> {
    let ok = b
        .get(k)
        .and_then(Value::as_object)
        .is_none_or(|m| m.values().all(|v| v.as_str().is_some_and(literal_template)));
    if ok {
        Ok(())
    } else {
        Err(unsupported("VTL mapping templates"))
    }
}

pub fn integration(b: &Body, public_base: &str) -> Result<(), CloudError> {
    reject(
        b,
        &[
            "connectionId",
            "credentials",
            "contentHandling",
            "cacheKeyParameters",
            "tlsConfig",
            "integrationTarget",
        ],
    )?;
    if set(b, "connectionType") && text(b, "connectionType") != "INTERNET" {
        return Err(unsupported("VPC links"));
    }
    if set(b, "responseTransferMode") && text(b, "responseTransferMode") != "BUFFERED" {
        return Err(unsupported("response streaming"));
    }
    if b.get("timeoutInMillis")
        .and_then(Value::as_u64)
        .is_some_and(|t| !(50..=29_000).contains(&t))
    {
        return Err(bad_request("Timeout should be between 50 ms and 29000 ms"));
    }
    let uri = text(b, "uri");
    match text(b, "type") {
        "MOCK" => templates(b, "requestTemplates"),
        "AWS_PROXY" => {
            reject(b, &["requestTemplates", "requestParameters"])?;
            if text(b, "httpMethod") != "POST" {
                return Err(bad_request(
                    "AWS_PROXY integrations of Lambda need the POST method",
                ));
            }
            if uri.contains("${") || (uri.contains(":lambda:path/") && lambda_arn(uri).is_some()) {
                Ok(())
            } else {
                Err(bad_request(
                    "MCLE supports AWS_PROXY integrations with Lambda invoke ARNs only",
                ))
            }
        }
        "HTTP_PROXY" => {
            reject(b, &["requestTemplates"])?;
            mapping(b)?;
            if text(b, "httpMethod").is_empty() {
                return Err(bad_request("integrationHttpMethod is required"));
            }
            if uri.contains(['{', '$']) {
                Ok(())
            } else {
                egress::target(uri, public_base)
                    .map(|_| ())
                    .map_err(bad_request)
            }
        }
        "HTTP" | "AWS" => Err(unsupported(
            "non-proxy integrations, which need VTL mapping templates",
        )),
        t => Err(bad_request(format!("Invalid integration type {t}"))),
    }
}

pub fn integration_response(b: &Body) -> Result<(), CloudError> {
    reject(b, &["contentHandling"])?;
    let pattern = text(b, "selectionPattern");
    if !(pattern.is_empty() || pattern.len() == 3 && pattern.bytes().all(|c| c.is_ascii_digit())) {
        return Err(unsupported(
            "selection patterns other than a three digit status code",
        ));
    }
    templates(b, "responseTemplates")?;
    let literal = b
        .get("responseParameters")
        .and_then(Value::as_object)
        .is_none_or(|m| {
            m.iter().all(|(k, v)| {
                k.starts_with("method.response.header.")
                    && v.as_str()
                        .is_some_and(|v| v.len() >= 2 && v.starts_with('\'') && v.ends_with('\''))
            })
        });
    if literal {
        Ok(())
    } else {
        Err(unsupported(
            "response parameters other than 'static' header values",
        ))
    }
}

pub fn authorizer(b: &Body) -> Result<(), CloudError> {
    reject(
        b,
        &[
            "authorizerCredentials",
            "identityValidationExpression",
            "providerARNs",
            "jwtConfiguration",
        ],
    )?;
    if text(b, "name").is_empty() {
        return Err(bad_request("Authorizer name is required"));
    }
    let source = text(b, "identitySource");
    match text(b, "type") {
        "TOKEN" if source.starts_with("method.request.header.") => {}
        "TOKEN" => {
            return Err(bad_request(
                "TOKEN authorizers need a header identity source",
            ))
        }
        "REQUEST" => {}
        t => return Err(unsupported(&format!("{t} authorizers"))),
    }
    let uri = text(b, "authorizerUri");
    if lambda_arn(uri).is_none() && !uri.contains("${") {
        return Err(bad_request("Invalid Authorizer URI"));
    }
    Ok(())
}

pub fn stage(b: &Body) -> Result<(), CloudError> {
    reject(
        b,
        &[
            "cacheClusterEnabled",
            "cacheClusterSize",
            "documentationVersion",
            "canarySettings",
            "tracingEnabled",
        ],
    )
}
