#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::{identity, tokens};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

pub struct OAuth2 {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(OAuth2 { host: host.clone() })
}

fn field<'a>(input: &'a OpInput, k: &str) -> Option<&'a str> {
    input.body_str(k).or_else(|| input.query(k))
}

impl OAuth2 {
    fn token(&self, sb: &SandboxId, input: &OpInput) -> OpOutput {
        match field(input, "grant_type") {
            Some(JWT_BEARER) => {
                let assertion = field(input, "assertion").unwrap_or_default();
                let Some(claims) = mcle_identity::jwt_claims(assertion) else {
                    return tokens::oauth_error("invalid_grant", "Invalid JWT assertion.");
                };
                let Some(email) = claims["iss"].as_str() else {
                    return tokens::oauth_error("invalid_grant", "JWT assertion has no iss claim.");
                };
                if let Err(why) = identity::check_assertion(&self.host, sb, email, assertion) {
                    return tokens::oauth_error("invalid_grant", why);
                }
                if let Some(aud) = claims["target_audience"].as_str() {
                    return OpOutput::json(
                        json!({"id_token": tokens::id_token(&self.host, email, aud)}),
                    );
                }
                let (tok, _) =
                    tokens::issue(&self.host, email, claims["scope"].as_str().unwrap_or(""));
                OpOutput::json(tokens::oauth_response(&tok))
            }
            Some("refresh_token") => {
                if field(input, "refresh_token").is_none() {
                    return tokens::oauth_error(
                        "invalid_request",
                        "Missing required parameter: refresh_token",
                    );
                }
                let (tok, _) = tokens::issue(
                    &self.host,
                    "user:mcle-user@example.com",
                    field(input, "scope").unwrap_or(""),
                );
                OpOutput::json(tokens::oauth_response(&tok))
            }
            Some(other) => tokens::oauth_error(
                "unsupported_grant_type",
                &format!("Invalid grant_type: {other}"),
            ),
            None => tokens::oauth_error("unsupported_grant_type", "Invalid grant_type: "),
        }
    }

    fn tokeninfo(&self, input: &OpInput) -> OpOutput {
        let now = self.host.clock.now().unix_timestamp();
        match field(input, "access_token").and_then(|t| tokens::lookup(&self.host, t)) {
            Some(t) if t.expires_at > now => {
                let email = t.subject.trim_start_matches("user:");
                OpOutput::json(json!({
                    "azp": email,
                    "aud": email,
                    "scope": t.scope,
                    "exp": t.expires_at.to_string(),
                    "expires_in": (t.expires_at - now).to_string(),
                    "email": email,
                    "email_verified": "true",
                    "access_type": "online",
                }))
            }
            _ => tokens::oauth_error("invalid_token", "Invalid Value"),
        }
    }
}

/// openidconnect.googleapis.com's answer about the caller of the bearer token.
fn userinfo(ctx: &RequestContext) -> OpOutput {
    let Some((_, email)) = ctx.principal.id.split_once(':') else {
        return tokens::oauth_error("invalid_token", "Invalid Credentials");
    };
    let sub = mcle_cloud_gcp::project_number(email);
    OpOutput::json(json!({"sub": sub, "email": email, "email_verified": true}))
}

#[async_trait::async_trait]
impl ServiceFacade for OAuth2 {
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
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        use gen::op::*;
        let _: &Value = &input.body;
        match op {
            TOKEN => Ok(self.token(&ctx.sandbox, &input)),
            TOKENINFO | TOKENINFO_POST => Ok(self.tokeninfo(&input)),
            CERTS => Ok(OpOutput::json(tokens::jwks())),
            USERINFO => Ok(userinfo(ctx)),
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}
