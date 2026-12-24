//! The hosted endpoints (`/oauth2/*`, `/login`, `/logout`) and each pool's discovery
//! documents. Their errors are OAuth's, not the API's.

use crate::auth::{self, API_SCOPE};
use crate::{gen, Cognito, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use bytes::Bytes;
use mcle_engine_directory::{secret_eq, Client, Pool, UserStatus};
use mcle_sdk::{Body, CloudError, OpId, OpInput, OpOutput, RequestContext};
use ring::digest;
use serde_json::{json, Value};

const CODE_TTL: i64 = 300;
const OIDC_SCOPES: &[&str] = &["openid", "email", "phone", "profile", API_SCOPE];
/// What the sign-in page passes from the authorization request to its form.
const CARRIED: &[&str] = &[
    "client_id",
    "redirect_uri",
    "response_type",
    "scope",
    "state",
    "nonce",
    "code_challenge",
    "code_challenge_method",
];

fn reply(status: u16, content_type: &str, data: String) -> OpOutput {
    OpOutput {
        status,
        headers: vec![("cache-control".into(), "no-store".into())],
        body: Body::Bytes {
            content_type: content_type.into(),
            data: Bytes::from(data),
        },
    }
}

fn json_reply(status: u16, v: Value) -> OpOutput {
    reply(status, "application/json", v.to_string())
}

fn oauth_error(status: u16, error: &str) -> OpOutput {
    json_reply(status, json!({ "error": error }))
}

fn redirect(to: String) -> OpOutput {
    OpOutput::empty(302).with_header("location", to)
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn with_query(url: &str, pairs: &[(&str, &str)]) -> String {
    let query: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect();
    let joiner = if url.contains('?') { '&' } else { '?' };
    format!("{url}{joiner}{}", query.join("&"))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(status: u16, body: &str) -> OpOutput {
    let mut out = reply(
        status,
        "text/html; charset=utf-8",
        format!("<!doctype html><title>Sign in</title><body>{body}</body>"),
    );
    out.headers.push((
        "content-security-policy".into(),
        "default-src 'none'; form-action 'self' *".into(),
    ));
    out
}

/// A form or query parameter.
fn param<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .body_str(name)
        .or_else(|| input.query(name))
        .filter(|v| !v.is_empty())
}

fn listed(client: &Client, key: &str, value: &str) -> bool {
    client.settings[key]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == value))
}

fn flow_enabled(client: &Client, flow: &str) -> bool {
    client.settings["AllowedOAuthFlowsUserPoolClient"] == true
        && listed(client, "AllowedOAuthFlows", flow)
}

/// The requested scopes, or all the client's when it asks for none. `None` when it asks for
/// one it may not have.
fn scopes(client: &Client, requested: Option<&str>) -> Option<Vec<String>> {
    match requested {
        Some(r) => r
            .split_whitespace()
            .map(|s| listed(client, "AllowedOAuthScopes", s).then(|| s.to_string()))
            .collect(),
        None => Some(
            client.settings["AllowedOAuthScopes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
        ),
    }
}

/// A validated authorization request.
struct Authorization {
    pool: Pool,
    client: Client,
    redirect_uri: String,
    scope: String,
}

impl Cognito {
    /// The error is the response to send: a page while the redirect URI is unproven, so that
    /// nothing is sent to an address the client did not register.
    fn authorization(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> std::result::Result<Authorization, OpOutput> {
        let refuse = |why: &str| page(400, &format!("<p>{}</p>", escape(why)));
        let id = param(input, "client_id").ok_or_else(|| refuse("client_id is required"))?;
        let (pool, client) = self.client(ctx, id).map_err(|_| refuse("Unknown client"))?;
        let redirect_uri = param(input, "redirect_uri")
            .filter(|u| listed(&client, "CallbackURLs", u))
            .ok_or_else(|| refuse("redirect_mismatch"))?
            .to_string();
        let back = |error: &str| {
            let mut pairs = vec![("error", error)];
            if let Some(s) = param(input, "state") {
                pairs.push(("state", s));
            }
            redirect(with_query(&redirect_uri, &pairs))
        };
        if param(input, "response_type") != Some("code") {
            return Err(back("unsupported_response_type"));
        }
        if !flow_enabled(&client, "code") {
            return Err(back("unauthorized_client"));
        }
        let scope = scopes(&client, param(input, "scope")).ok_or_else(|| back("invalid_scope"))?;
        if param(input, "code_challenge").is_some()
            && param(input, "code_challenge_method") != Some("S256")
        {
            return Err(back("invalid_request"));
        }
        Ok(Authorization {
            pool,
            client,
            redirect_uri,
            scope: scope.join(" "),
        })
    }

    fn sign_in_page(&self, input: &OpInput, status: u16, message: &str) -> OpOutput {
        let hidden: String = CARRIED
            .iter()
            .filter_map(|k| {
                let v = param(input, k)?;
                Some(format!(
                    "<input type=\"hidden\" name=\"{k}\" value=\"{}\">",
                    escape(v)
                ))
            })
            .collect();
        page(
            status,
            &format!(
                "<p>{}</p><form method=\"post\" action=\"/login\">{hidden}\
                 <input name=\"username\" autocomplete=\"username\">\
                 <input name=\"password\" type=\"password\" autocomplete=\"current-password\">\
                 <button>Sign in</button></form>",
                escape(message)
            ),
        )
    }

    async fn login(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput> {
        let request = match self.authorization(ctx, input) {
            Ok(r) => r,
            Err(response) => return Ok(response),
        };
        // Only the form's body may carry credentials: a URL ends up in logs.
        let username = input.body_str("username").unwrap_or_default();
        let password = input.body_str("password").unwrap_or_default();
        let user = match self
            .password_sign_in(ctx, &request.pool, &request.client, username, password)
            .await
        {
            Ok(u) => u,
            Err(e) => return Ok(self.sign_in_page(input, 400, &e.message)),
        };
        let needs_more = user.status != UserStatus::Confirmed
            || !user.enabled
            || request.pool.settings["MfaConfiguration"] == "ON"
            || user.mfa_enabled;
        if needs_more {
            return Ok(self.sign_in_page(
                input,
                400,
                "This account needs a step the sign-in page does not offer; use the API.",
            ));
        }
        let code = self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &request.pool.id,
                "code",
                &user.username,
                json!({
                    "client": request.client.id,
                    "redirect_uri": request.redirect_uri,
                    "scope": request.scope,
                    "challenge": param(input, "code_challenge"),
                    "nonce": param(input, "nonce"),
                }),
                CODE_TTL,
            )
            .map_err(crate::cognito_error)?;
        let mut pairs = vec![("code", code.as_str())];
        if let Some(s) = param(input, "state") {
            pairs.push(("state", s));
        }
        Ok(redirect(with_query(&request.redirect_uri, &pairs)))
    }

    /// The client of a token or revocation request, from HTTP Basic or the form.
    fn authenticated_client(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Option<(Pool, Client)> {
        let basic = input
            .header("authorization")
            .and_then(|h| h.strip_prefix("Basic "))
            .and_then(|b| STANDARD.decode(b.trim()).ok())
            .and_then(|b| String::from_utf8(b).ok());
        let (id, secret) = match basic.as_deref().and_then(|b| b.split_once(':')) {
            Some((id, secret)) => (id, Some(secret)),
            None => (
                input.body_str("client_id")?,
                input.body_str("client_secret"),
            ),
        };
        if input.body_str("client_id").is_some_and(|b| b != id) {
            return None;
        }
        let (pool, client) = self.client(ctx, id).ok()?;
        match (&client.secret, secret) {
            (Some(want), Some(given)) if secret_eq(want, given) => Some((pool, client)),
            (None, None) => Some((pool, client)),
            _ => None,
        }
    }

    async fn token(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput> {
        let Some((pool, client)) = self.authenticated_client(ctx, input) else {
            return Ok(oauth_error(400, "invalid_client"));
        };
        let field = |k| input.body_str(k).filter(|v| !v.is_empty());
        let answer = |result: &Value| {
            let mut out = json!({
                "access_token": result["AccessToken"],
                "expires_in": result["ExpiresIn"],
                "token_type": "Bearer",
            });
            for (from, to) in [("IdToken", "id_token"), ("RefreshToken", "refresh_token")] {
                if !result[from].is_null() {
                    out[to] = result[from].clone();
                }
            }
            json_reply(200, out)
        };
        match field("grant_type") {
            Some("authorization_code") => {
                let grant = field("code")
                    .and_then(|c| self.dir.take_grant(&ctx.sandbox, &pool.id, "code", c))
                    .filter(|g| {
                        g.data["client"] == client.id.as_str()
                            && g.data["redirect_uri"].as_str() == field("redirect_uri")
                    });
                let Some(grant) = grant else {
                    return Ok(oauth_error(400, "invalid_grant"));
                };
                let proven = match grant.data["challenge"].as_str() {
                    None => field("code_verifier").is_none(),
                    Some(challenge) => field("code_verifier").is_some_and(|v| {
                        let hash = digest::digest(&digest::SHA256, v.as_bytes());
                        secret_eq(challenge, &URL_SAFE_NO_PAD.encode(hash.as_ref()))
                    }),
                };
                let user = self
                    .dir
                    .user(&ctx.sandbox, &pool.id, &grant.username)
                    .ok()
                    .filter(|u| u.enabled);
                let (true, Some(user)) = (proven, user) else {
                    return Ok(oauth_error(400, "invalid_grant"));
                };
                let result = self
                    .start_session(
                        ctx,
                        &pool,
                        &client,
                        &user,
                        "TokenGeneration_HostedAuth",
                        grant.data["scope"].as_str().unwrap_or_default(),
                        grant.data["nonce"].as_str(),
                    )
                    .await?;
                Ok(answer(&result))
            }
            Some("refresh_token") => {
                let found =
                    field("refresh_token").and_then(|t| self.refresh_grant(ctx, &client, t));
                let Some((user, grant)) = found else {
                    return Ok(oauth_error(400, "invalid_grant"));
                };
                let result = self
                    .session_tokens(
                        ctx,
                        &pool,
                        &client,
                        &user,
                        "TokenGeneration_RefreshTokens",
                        (
                            grant.data["origin"].as_str().unwrap_or_default(),
                            grant.data["auth_time"].as_i64().unwrap_or_default(),
                        ),
                        grant.data["scope"].as_str().unwrap_or_default(),
                        None,
                    )
                    .await?;
                Ok(answer(&result))
            }
            Some("client_credentials") => {
                if client.secret.is_none() || !flow_enabled(&client, "client_credentials") {
                    return Ok(oauth_error(400, "unauthorized_client"));
                }
                let Some(mut wanted) = scopes(&client, field("scope")) else {
                    return Ok(oauth_error(400, "invalid_scope"));
                };
                wanted.retain(|s| !OIDC_SCOPES.contains(&s.as_str()));
                if wanted.is_empty() {
                    return Ok(oauth_error(400, "invalid_scope"));
                }
                let now = self.dir.now();
                let (_, ttl, _) = crate::pools::lifetimes(&client);
                let token = auth::signer(ctx, &pool.id)?.sign(&json!({
                    "sub": client.id,
                    "client_id": client.id,
                    "token_use": "access",
                    "scope": wanted.join(" "),
                    "iss": auth::issuer(ctx, &pool),
                    "iat": now,
                    "auth_time": now,
                    "exp": now + ttl,
                    "jti": self.host.ids.uuid().to_string(),
                    "version": 2,
                }));
                Ok(answer(&json!({"AccessToken": token, "ExpiresIn": ttl})))
            }
            _ => Ok(oauth_error(400, "unsupported_grant_type")),
        }
    }

    fn user_info(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let found = input
            .header("authorization")
            .and_then(mcle_identity::bearer)
            .and_then(|t| self.access_token_user(ctx, t).ok())
            .filter(|(_, _, c)| {
                c["scope"]
                    .as_str()
                    .is_some_and(|s| s.split(' ').any(|s| s == "openid"))
            });
        let Some((_, user, _)) = found else {
            return oauth_error(401, "invalid_token");
        };
        let mut out = json!({"sub": user.id, "username": user.username});
        for (k, v) in &user.attributes {
            out[k] = json!(v);
        }
        json_reply(200, out)
    }

    fn well_known(&self, ctx: &RequestContext, op: OpId, input: &OpInput) -> Result<OpOutput> {
        let pool = input
            .param("poolId")
            .and_then(|id| self.dir.pool(&ctx.sandbox, id).ok());
        let Some(pool) = pool else {
            return Ok(oauth_error(404, "not_found"));
        };
        if op == gen::op::JWKS {
            return Ok(json_reply(200, auth::signer(ctx, &pool.id)?.jwks()));
        }
        let base = ctx.public_base_url.trim_end_matches('/');
        Ok(json_reply(
            200,
            json!({
                "issuer": auth::issuer(ctx, &pool),
                "jwks_uri": format!("{base}/{}/.well-known/jwks.json", pool.id),
                "authorization_endpoint": format!("{base}/oauth2/authorize"),
                "token_endpoint": format!("{base}/oauth2/token"),
                "userinfo_endpoint": format!("{base}/oauth2/userInfo"),
                "revocation_endpoint": format!("{base}/oauth2/revoke"),
                "end_session_endpoint": format!("{base}/logout"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
                "scopes_supported": ["openid", "email", "phone", "profile"],
                "token_endpoint_auth_methods_supported":
                    ["client_secret_basic", "client_secret_post"],
            }),
        ))
    }

    pub(crate) async fn oauth(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &OpInput,
    ) -> Result<OpOutput> {
        use gen::op::*;
        Ok(match op {
            JWKS | OPENID_CONFIGURATION => self.well_known(ctx, op, input)?,
            AUTHORIZE => match self.authorization(ctx, input) {
                Ok(_) => {
                    let pairs: Vec<(&str, &str)> = CARRIED
                        .iter()
                        .filter_map(|k| Some((*k, param(input, k)?)))
                        .collect();
                    redirect(with_query("/login", &pairs))
                }
                Err(response) => response,
            },
            LOGIN_PAGE => match self.authorization(ctx, input) {
                Ok(_) => self.sign_in_page(input, 200, ""),
                Err(response) => response,
            },
            LOGIN => self.login(ctx, input).await?,
            TOKEN => self.token(ctx, input).await?,
            USER_INFO => self.user_info(ctx, input),
            REVOKE => match self.authenticated_client(ctx, input) {
                None => oauth_error(401, "invalid_client"),
                Some((_, client)) => {
                    let token = input.body_str("token").unwrap_or_default();
                    self.revoke_token(
                        ctx,
                        &json!({"ClientId": client.id, "ClientSecret": client.secret,
                            "Token": token}),
                    )?;
                    reply(200, "application/json", String::new())
                }
            },
            LOGOUT => {
                let client = param(input, "client_id").and_then(|id| self.client(ctx, id).ok());
                match (client, param(input, "logout_uri")) {
                    (Some((_, c)), Some(to)) if listed(&c, "LogoutURLs", to) => {
                        redirect(to.to_string())
                    }
                    _ => page(400, "<p>Unknown client or logout URL</p>"),
                }
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
