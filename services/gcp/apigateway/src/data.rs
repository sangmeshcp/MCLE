//! Requests to a gateway host: match the deployed operation, check the caller, then forward
//! to the backend inside MCLE or over loopback.

use crate::config::{self, Backend, Operation, Scheme};
use crate::ApiGateway;
use bytes::Bytes;
use mcle_cloud_gcp::outbound::{self, Outbound};
use mcle_cloud_gcp::tokens;
use mcle_sdk::{Body, CrudRecord, OpInput, OpOutput, RequestContext, ResourceId};
use serde_json::{json, Map, Value};
use std::time::Duration;

/// Headers that belong to the caller's connection, not to the request the backend sees.
const DROPPED: [&str; 6] = [
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "accept-encoding",
    "authorization",
];

/// The gateway's own error body.
fn failure(status: u16, message: &str) -> OpOutput {
    OpOutput::json_status(status, json!({"code": status, "message": message}))
        .with_header("content-type", "application/json")
}

type Matched<'a> = (&'a Operation, Vec<(String, String)>);

/// The match with the most literal segments, and the values of its path parameters.
fn find<'a>(ops: &'a [Operation], method: &str, path: &[&str]) -> Result<Matched<'a>, u16> {
    let fits = |o: &&Operation| {
        o.segments.len() == path.len()
            && o.segments
                .iter()
                .zip(path)
                .all(|(t, s)| t.starts_with('{') || t == s)
    };
    let mut candidates = ops.iter().filter(fits).peekable();
    if candidates.peek().is_none() {
        return Err(404);
    }
    let best = candidates
        .filter(|o| o.method == method)
        .max_by_key(|o| o.segments.iter().filter(|s| !s.starts_with('{')).count())
        .ok_or(405u16)?;
    let params = best
        .segments
        .iter()
        .zip(path)
        .filter_map(|(t, s)| {
            let name = t.strip_prefix('{')?.strip_suffix('}')?;
            Some((name.to_string(), mcle_sdk::util::percent_decode(s)))
        })
        .collect();
    Ok((best, params))
}

struct Gateway<'a> {
    record: &'a CrudRecord,
    service: String,
    account: String,
    project: String,
    region: String,
    depth: u8,
}

impl Gateway<'_> {
    /// A request made as the gateway's service account.
    fn outbound(&self, method: &str, url: String, timeout: Duration) -> Outbound {
        Outbound {
            method: method.to_string(),
            url,
            query: Vec::new(),
            headers: Vec::new(),
            body: Bytes::new(),
            account: self.account.clone(),
            project: self.project.clone(),
            region: self.region.clone(),
            origin: ResourceId::GcpName {
                service: Some("apigateway".into()),
                path: self.record.id.clone(),
            },
            timeout,
            depth: self.depth,
        }
    }
}

impl ApiGateway {
    pub(crate) async fn invoke(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let host = input
            .header("host")
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let engine = self.generic.engine();
        let Some(record) = engine
            .list(&ctx.sandbox, "gateway", "")
            .into_iter()
            .find(|g| g.body["defaultHostname"] == host.as_str())
        else {
            return failure(404, "The requested gateway was not found.");
        };
        let config = record.body["apiConfig"]
            .as_str()
            .and_then(|c| self.record(ctx, "api_config", c));
        let Some(config) = config else {
            return failure(503, "The gateway has no API config.");
        };
        let ops = match config::operations(&config.body) {
            Ok(ops) => ops,
            Err(e) => return failure(500, &e.message),
        };
        let path = input.path.split('?').next().unwrap_or_default();
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let (op, params) = match find(&ops, &input.method, &segments) {
            Ok(found) => found,
            Err(405) => {
                return failure(
                    405,
                    "The current request is matched to a defined url template but its HTTP method is not allowed.",
                )
            }
            Err(status) => {
                return failure(
                    status,
                    "The current request is not defined by this API.",
                )
            }
        };
        let name = record.id.split('/').collect::<Vec<_>>();
        let gw = Gateway {
            record: &record,
            service: config.body["_service"].as_str().unwrap_or_default().into(),
            account: config.body["gatewayServiceAccount"]
                .as_str()
                .unwrap_or_default()
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .into(),
            project: name.get(1).copied().unwrap_or_default().into(),
            region: name.get(3).copied().unwrap_or_default().into(),
            depth: outbound::next_depth(input),
        };
        let claims = match self.authorize(ctx, &gw, &op.security, input).await {
            Ok(claims) => claims,
            Err(response) => return response,
        };
        self.forward(ctx, &gw, &op.backend, path, params, claims, input)
            .await
    }

    /// The verified JWT claims, if a JWT was required. Any one alternative is enough; a
    /// refusal reports the first one's reason.
    async fn authorize(
        &self,
        ctx: &RequestContext,
        gw: &Gateway<'_>,
        security: &[Vec<Scheme>],
        input: &OpInput,
    ) -> Result<Option<Value>, OpOutput> {
        let mut refusal = None;
        for alternative in security {
            let mut claims = None;
            let mut failed = None;
            for scheme in alternative {
                let outcome = match scheme {
                    Scheme::ApiKey { name, header } => {
                        let key = if *header {
                            input.header(name)
                        } else {
                            input.query(name)
                        };
                        self.check_key(ctx, gw, key).map(|()| None)
                    }
                    Scheme::Jwt {
                        issuer,
                        jwks_uri,
                        audiences,
                    } => self
                        .check_jwt(ctx, gw, input, issuer, jwks_uri, audiences)
                        .await
                        .map(Some),
                };
                match outcome {
                    Ok(c) => claims = c.or(claims),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            match failed {
                None => return Ok(claims),
                Some(e) => refusal = refusal.or(Some(e)),
            }
        }
        match refusal {
            Some(r) => Err(r),
            None => Ok(None),
        }
    }

    fn check_key(
        &self,
        ctx: &RequestContext,
        gw: &Gateway<'_>,
        key: Option<&str>,
    ) -> Result<(), OpOutput> {
        let Some(key) = key.filter(|k| !k.is_empty()) else {
            return Err(failure(
                401,
                "UNAUTHENTICATED: Method doesn't allow unregistered callers (callers without established identity). Please use API Key or other form of API consumer identity to call this API.",
            ));
        };
        let record = self
            .generic
            .engine()
            .list(&ctx.sandbox, "key", "")
            .into_iter()
            .find(|r| r.body["keyString"] == key)
            .ok_or_else(|| failure(400, "API key not valid. Please pass a valid API key."))?;
        let targets = record.body["restrictions"]["apiTargets"].as_array();
        if targets.is_some_and(|t| {
            !t.is_empty() && !t.iter().any(|t| t["service"] == gw.service.as_str())
        }) {
            return Err(failure(
                403,
                &format!(
                    "PERMISSION_DENIED: Requests to this API {} are blocked.",
                    gw.service
                ),
            ));
        }
        Ok(())
    }

    async fn check_jwt(
        &self,
        ctx: &RequestContext,
        gw: &Gateway<'_>,
        input: &OpInput,
        issuer: &str,
        jwks_uri: &str,
        audiences: &[String],
    ) -> Result<Value, OpOutput> {
        let token = input
            .header("authorization")
            .and_then(|h| h.strip_prefix("Bearer "))
            .or_else(|| input.query("access_token"))
            .ok_or_else(|| failure(401, "Jwt is missing"))?;
        let now = self.host.clock.now().unix_timestamp();
        let configured = match mcle_identity::oidc::configured() {
            Some(Ok(trusted)) if trusted.contains_key(issuer) => {
                Some(mcle_identity::oidc::verify(trusted, token, now))
            }
            _ => None,
        };
        let verified = match configured {
            Some(v) => v,
            None => {
                let jwks = self
                    .jwks(ctx, gw, jwks_uri)
                    .await
                    .ok_or_else(|| failure(401, "Jwks remote fetch is failed"))?;
                let trusted = Map::from_iter([(issuer.to_string(), jwks)]);
                mcle_identity::oidc::verify(&trusted, token, now)
            }
        };
        let claims = verified.map_err(|e| {
            failure(
                401,
                match e.as_str() {
                    "token is expired" => "Jwt is expired",
                    e if e.starts_with("issuer ") => "Jwt issuer is not configured",
                    "token is not a JWT" => "Jwt is not in the form of Header.Payload.Signature",
                    _ => "Jwt verification fails",
                },
            )
        })?;
        let default = [format!("https://{}", gw.service)];
        let allowed = if audiences.is_empty() {
            &default[..]
        } else {
            audiences
        };
        let named = match &claims["aud"] {
            Value::String(a) => vec![a.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !named.iter().any(|a| allowed.iter().any(|b| a == b)) {
            return Err(failure(403, "Audiences in Jwt are not allowed"));
        }
        Ok(claims)
    }

    /// The key set at `uri`: Google's own are served by MCLE, others only over loopback.
    async fn jwks(&self, ctx: &RequestContext, gw: &Gateway<'_>, uri: &str) -> Option<Value> {
        if uri == "https://www.googleapis.com/oauth2/v3/certs" {
            return Some(tokens::jwks());
        }
        if let Some(account) =
            uri.strip_prefix("https://www.googleapis.com/service_accounts/v1/jwk/")
        {
            let url = format!("https://www.googleapis.com/service_accounts/v1/jwk/{account}");
            let call = gw.outbound("GET", url, Duration::from_secs(5));
            let out = outbound::send(&self.host, &ctx.sandbox, call).await;
            return match out.ok()?.body {
                Body::Json(v) => Some(v),
                _ => None,
            };
        }
        let (host, _) = outbound::split_url(uri)?;
        if !uri.starts_with("http://") || !outbound::is_loopback(host) {
            return None;
        }
        let out = outbound::http("GET", uri, &[], Bytes::new(), Duration::from_secs(5))
            .await
            .ok()?;
        match out.body {
            Body::Bytes { data, .. } if out.status == 200 => serde_json::from_slice(&data).ok(),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn forward(
        &self,
        ctx: &RequestContext,
        gw: &Gateway<'_>,
        backend: &Backend,
        path: &str,
        params: Vec<(String, String)>,
        claims: Option<Value>,
        input: &OpInput,
    ) -> OpOutput {
        let Some((authority, base_path)) = outbound::split_url(&backend.address) else {
            return failure(503, "The backend address is invalid.");
        };
        let mut query = input.query.clone();
        let target_path = if backend.append_path {
            format!("{}{path}", base_path.trim_end_matches('/'))
        } else {
            // A constant address takes the path parameters as query parameters.
            query.extend(params);
            base_path.to_string()
        };
        let target_path = if target_path.is_empty() {
            "/".to_string()
        } else {
            target_path
        };
        let mut headers: Vec<(String, String)> = input
            .headers
            .iter()
            .filter(|(k, _)| {
                let k = k.to_ascii_lowercase();
                !DROPPED.contains(&k.as_str()) && !k.starts_with("x-mcle")
            })
            .cloned()
            .collect();
        let original = input.header("authorization").map(str::to_string);
        if backend.disable_auth {
            headers.extend(original.map(|a| ("authorization".to_string(), a)));
        } else {
            let audience = backend
                .jwt_audience
                .clone()
                .unwrap_or_else(|| backend.address.clone());
            let token = tokens::id_token(&self.host, &ctx.sandbox, &gw.account, &audience, true);
            headers.push(("authorization".into(), format!("Bearer {token}")));
            headers.extend(original.map(|a| ("x-forwarded-authorization".to_string(), a)));
        }
        if let Some(claims) = claims {
            use base64::Engine as _;
            headers.push((
                "x-apigateway-api-userinfo".into(),
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string()),
            ));
        }
        let url = format!(
            "{}://{authority}{target_path}",
            backend.address.split("://").next().unwrap_or("http")
        );
        let mut call = gw.outbound(&input.method, url, backend.deadline);
        call.query = query;
        call.headers = headers;
        call.body = input.raw.clone();
        outbound::send(&self.host, &ctx.sandbox, call)
            .await
            .unwrap_or_else(|e| failure(e.http_status, &e.message))
    }
}
