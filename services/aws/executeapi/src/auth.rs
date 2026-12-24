//! JWT and Lambda (`REQUEST`) authorizers.

use crate::{function_payload, Request};
use mcle_cloud_aws::apigw::Matched;
use mcle_cloud_aws::authz::evaluate_documents;
use mcle_cloud_aws::egress;
use mcle_cloud_aws::outbound;
use mcle_identity::oidc;
use mcle_sdk::Decision;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// Why a request does not get through.
pub enum Refusal {
    Unauthorized(String),
    Forbidden,
    /// A REST authorizer policy does not allow the method; `true` when it denies explicitly.
    Denied(bool),
    Error,
}

/// The value an identity source expression selects, when present and not empty.
fn identity(source: &str, req: &Request, m: &Matched) -> Option<String> {
    let v = if let Some(n) = source.strip_prefix("$request.header.") {
        req.header(n).map(str::to_string)
    } else if let Some(n) = source.strip_prefix("$request.querystring.") {
        req.query(n).map(str::to_string)
    } else if let Some(n) = source.strip_prefix("$stageVariables.") {
        m.stage_variables()[n].as_str().map(str::to_string)
    } else {
        match source.strip_prefix("$context.") {
            Some("routeKey") => Some(m.route_key.clone()),
            Some("stage") => Some(m.stage_name.clone()),
            Some("apiId") => Some(m.api_id.clone()),
            Some("accountId") => Some(m.account.clone()),
            Some("httpMethod") => Some(req.input.method.clone()),
            _ => None,
        }
    };
    v.filter(|v| !v.is_empty())
}

async fn fetch_json(url: &str, public_base: &str) -> Result<Value, String> {
    let t = egress::target(url, public_base)?;
    let r = outbound::send(&t, "GET", &[], bytes::Bytes::new(), Duration::from_secs(5)).await?;
    if r.status != 200 {
        return Err(format!("{url} answered {}", r.status));
    }
    serde_json::from_slice(&r.body).map_err(|e| format!("{url}: {e}"))
}

/// The signing keys of `issuer`: from `MCLE_OIDC_JWKS` when listed there, else discovered from
/// a loopback or MCLE issuer.
async fn keys(issuer: &str, public_base: &str) -> Result<oidc::Jwks, String> {
    let mut out = Map::new();
    if let Some(Ok(trusted)) = oidc::configured() {
        if let Some(jwks) = trusted.get(issuer) {
            out.insert(issuer.to_string(), jwks.clone());
            return Ok(out);
        }
    }
    let discovery = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let doc = fetch_json(&discovery, public_base).await?;
    let uri = doc["jwks_uri"]
        .as_str()
        .ok_or_else(|| format!("{discovery} has no jwks_uri"))?;
    out.insert(issuer.to_string(), fetch_json(uri, public_base).await?);
    Ok(out)
}

fn strings(v: &Value) -> Vec<&str> {
    match v {
        Value::String(s) => vec![s],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}

/// Checks everything but the signature: expiry, not-before and audience (`client_id` stands in
/// when there is no `aud`).
fn check_claims(claims: &Value, audience: &Value, now: i64) -> Result<(), String> {
    if claims["exp"].as_i64().is_none() {
        return Err("the token has no expiry".into());
    }
    if claims["nbf"].as_i64().is_some_and(|n| n > now) {
        return Err("the token is not yet valid".into());
    }
    let allowed = strings(audience);
    let got = match claims.get("aud") {
        Some(a) => strings(a),
        None => strings(&claims["client_id"]),
    };
    if !got.iter().any(|a| allowed.contains(a)) {
        return Err("the token audience is not allowed".into());
    }
    Ok(())
}

fn token_scopes(claims: &Value) -> Vec<String> {
    match claims.get("scope").or_else(|| claims.get("scp")) {
        Some(Value::String(s)) => s.split_whitespace().map(str::to_string).collect(),
        Some(v) => strings(v).into_iter().map(str::to_string).collect(),
        None => vec![],
    }
}

async fn jwt(m: &Matched, req: &Request<'_>, authorizer: &Value) -> Result<Value, Refusal> {
    let source = strings(&authorizer["identitySource"]);
    let token = source
        .iter()
        .find_map(|s| identity(s, req, m))
        .ok_or_else(|| Refusal::Unauthorized(String::new()))?;
    let token = match token.split_once(' ') {
        Some((scheme, t)) if scheme.eq_ignore_ascii_case("bearer") => t.trim().to_string(),
        _ => token,
    };
    let config = &authorizer["jwtConfiguration"];
    let issuer = config["issuer"].as_str().unwrap_or_default();
    let invalid = Refusal::Unauthorized;
    let jwks = keys(issuer, req.public_base).await.map_err(invalid)?;
    let claims = oidc::verify(&jwks, &token, req.now).map_err(invalid)?;
    check_claims(&claims, &config["audience"], req.now).map_err(invalid)?;
    let scopes = token_scopes(&claims);
    let wanted = strings(&m.route["authorizationScopes"]);
    if !wanted.is_empty() && !wanted.iter().any(|w| scopes.iter().any(|s| s == w)) {
        return Err(Refusal::Forbidden);
    }
    let text: Map<String, Value> = claims
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| {
                    let s = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                    (k.clone(), json!(s))
                })
                .collect()
        })
        .unwrap_or_default();
    let scopes = (!wanted.is_empty()).then_some(scopes);
    Ok(json!({"jwt": {"claims": text, "scopes": scopes}}))
}

async fn lambda(m: &Matched, req: &Request<'_>, authorizer: &Value) -> Result<Value, Refusal> {
    let mut values = vec![];
    for s in strings(&authorizer["identitySource"]) {
        values.push(identity(s, req, m).ok_or_else(|| Refusal::Unauthorized(String::new()))?);
    }
    let v2 = authorizer["authorizerPayloadFormatVersion"] == "2.0";
    let method_arn = m.method_arn(&req.input.method);
    let event = req.authorizer_event(m, v2, &method_arn, &values);
    let arn = m
        .lambda(&authorizer["authorizerUri"])
        .ok_or(Refusal::Error)?;
    let outcome = function_payload(req, m, &arn, &event)
        .await
        .ok_or(Refusal::Error)?;
    let result: Value = serde_json::from_slice(&outcome.payload).unwrap_or(Value::Null);
    if outcome.error.is_some() {
        return Err(if result["errorMessage"] == "Unauthorized" {
            Refusal::Unauthorized(String::new())
        } else {
            Refusal::Error
        });
    }
    let context = result.get("context").cloned().unwrap_or(json!({}));
    if authorizer["enableSimpleResponses"] == true {
        return match result["isAuthorized"].as_bool() {
            Some(true) => Ok(json!({ "lambda": context })),
            Some(false) => Err(Refusal::Forbidden),
            None => Err(Refusal::Error),
        };
    }
    let (Some(principal), Some(policy)) =
        (result["principalId"].as_str(), result.get("policyDocument"))
    else {
        return Err(Refusal::Error);
    };
    match evaluate_documents(
        &[("authorizer".into(), policy.clone())],
        "execute-api:Invoke",
        Some(&method_arn),
        &BTreeMap::new(),
    ) {
        Decision::Allow { .. } => {
            let mut context = context;
            if !v2 {
                context["principalId"] = json!(principal);
            }
            Ok(json!({ "lambda": context }))
        }
        Decision::Deny { .. } => Err(Refusal::Forbidden),
    }
}

/// The value a REST API identity source selects.
fn rest_identity(source: &str, req: &Request, m: &Matched) -> Option<String> {
    let dollar = match source.strip_prefix("method.request.") {
        Some(rest) => format!("$request.{rest}"),
        None => format!("${source}"),
    };
    identity(&dollar, req, m)
}

/// The flat `requestContext.authorizer` map of a REST API's Lambda authorizer.
pub async fn rest_api(m: &Matched, req: &Request<'_>) -> Result<Value, Refusal> {
    let Some(a) = &m.authorizer else {
        return Ok(Value::Null);
    };
    let sources: Vec<&str> = a["identitySource"]
        .as_str()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut values = vec![];
    for s in sources {
        values.push(rest_identity(s, req, m).ok_or_else(|| Refusal::Unauthorized(String::new()))?);
    }
    let method_arn = m.method_arn(&req.input.method);
    let event = if a["type"] == "TOKEN" {
        json!({
            "type": "TOKEN",
            "authorizationToken": values.join(","),
            "methodArn": method_arn,
        })
    } else {
        let mut e = req.rest_event(m, &Value::Null, None);
        e["type"] = json!("REQUEST");
        e["methodArn"] = json!(method_arn);
        if let Some(o) = e.as_object_mut() {
            o.remove("body");
            o.remove("isBase64Encoded");
        }
        e
    };
    let arn = m.lambda(&a["authorizerUri"]).ok_or(Refusal::Error)?;
    let outcome = function_payload(req, m, &arn, &event)
        .await
        .ok_or(Refusal::Error)?;
    let result: Value = serde_json::from_slice(&outcome.payload).unwrap_or(Value::Null);
    if outcome.error.is_some() {
        return Err(if result["errorMessage"] == "Unauthorized" {
            Refusal::Unauthorized(String::new())
        } else {
            Refusal::Error
        });
    }
    let (Some(principal), Some(policy)) =
        (result["principalId"].as_str(), result.get("policyDocument"))
    else {
        return Err(Refusal::Error);
    };
    match evaluate_documents(
        &[("authorizer".into(), policy.clone())],
        "execute-api:Invoke",
        Some(&method_arn),
        &BTreeMap::new(),
    ) {
        Decision::Allow { .. } => {
            let mut context: Map<String, Value> = result["context"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| {
                            let s = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                            (k.clone(), json!(s))
                        })
                        .collect()
                })
                .unwrap_or_default();
            context.insert("principalId".into(), json!(principal));
            Ok(Value::Object(context))
        }
        Decision::Deny { reason, .. } => Err(Refusal::Denied(reason == "explicit deny")),
    }
}

/// The `requestContext.authorizer` value for an HTTP API route, or `Null` when the route is open.
pub async fn http_api(m: &Matched, req: &Request<'_>) -> Result<Value, Refusal> {
    let kind = m.route["authorizationType"].as_str().unwrap_or("NONE");
    if kind == "NONE" {
        return Ok(Value::Null);
    }
    let Some(a) = &m.authorizer else {
        return Err(Refusal::Error);
    };
    match kind {
        "JWT" => jwt(m, req, a).await,
        "CUSTOM" => lambda(m, req, a).await,
        _ => Err(Refusal::Error),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{check_claims, token_scopes};
    use serde_json::json;

    #[test]
    fn claims() {
        let aud = json!(["api"]);
        assert!(check_claims(&json!({"aud": "api", "exp": 9}), &aud, 1).is_ok());
        assert!(check_claims(&json!({"client_id": "api", "exp": 9}), &aud, 1).is_ok());
        assert!(check_claims(&json!({"aud": ["x", "api"], "exp": 9}), &aud, 1).is_ok());
        assert!(check_claims(&json!({"aud": "other", "exp": 9}), &aud, 1).is_err());
        assert!(check_claims(
            &json!({"aud": "other", "client_id": "api", "exp": 9}),
            &aud,
            1
        )
        .is_err());
        assert!(check_claims(&json!({"aud": "api"}), &aud, 1).is_err());
        assert!(check_claims(&json!({"aud": "api", "exp": 9, "nbf": 5}), &aud, 1).is_err());
        assert_eq!(token_scopes(&json!({"scope": "a b"})), ["a", "b"]);
        assert_eq!(token_scopes(&json!({"scp": ["a"]})), ["a"]);
    }
}
