#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod registered;

use mcle_cloud_azure::{apps, tokens, DEFAULT_TENANT};
use mcle_engine_directory::Directory;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

pub struct Entra {
    host: Host,
    dir: Directory,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Entra {
        host: host.clone(),
        dir: Directory::new(host),
    })
}

fn tenant(input: &OpInput) -> String {
    match input.param("tenant") {
        Some("common" | "organizations" | "consumers") | None => DEFAULT_TENANT.into(),
        Some(t) => t.to_string(),
    }
}

/// Entra OAuth error body, which MSAL parses (not the ARM `{"error":{...}}` envelope).
fn oauth_error(status: u16, error: &str, code: u32, description: &str) -> OpOutput {
    OpOutput::json_status(
        status,
        json!({
            "error": error,
            "error_description": format!("AADSTS{code}: {description}"),
            "error_codes": [code],
        }),
    )
}

impl Entra {
    // Client credentials (secret or federated assertion) and refresh-token grants.
    // Returns the token and, for federated assertions, the external subject.
    fn grant(
        &self,
        input: &OpInput,
        tenant: &str,
        resource: &str,
    ) -> Result<(String, i64), OpOutput> {
        let f = |k| input.body_str(k);
        let client_id = f("client_id").ok_or_else(|| {
            oauth_error(
                400,
                "invalid_request",
                900144,
                "The request body must contain the following parameter: 'client_id'.",
            )
        })?;
        let extra = match f("grant_type") {
            Some("client_credentials") => match (f("client_secret"), f("client_assertion")) {
                (Some(s), _) if !s.is_empty() => Value::Null,
                (_, Some(a)) if f("client_assertion_type") == Some(ASSERTION_TYPE) => {
                    let claims =
                        mcle_identity::federated_claims(a, self.host.clock.now().unix_timestamp())
                            .map_err(|_| {
                                oauth_error(
                                    400,
                                    "invalid_client",
                                    50027,
                                    "JWT token is invalid or malformed.",
                                )
                            })?;
                    json!({"fed_iss": claims["iss"], "fed_sub": claims["sub"]})
                }
                _ => {
                    return Err(oauth_error(401, "invalid_client", 7000215,
                        "Invalid client secret provided. Ensure the secret being sent in the request is the client secret value."));
                }
            },
            Some("refresh_token") if f("refresh_token").is_some() => Value::Null,
            Some(g) => {
                return Err(oauth_error(
                    400,
                    "unsupported_grant_type",
                    70003,
                    &format!("The app requested an unsupported grant type '{g}'."),
                ))
            }
            None => {
                return Err(oauth_error(
                    400,
                    "invalid_request",
                    900144,
                    "The request body must contain the following parameter: 'grant_type'.",
                ))
            }
        };
        Ok(tokens::access_token(
            &self.host, tenant, client_id, resource, extra,
        ))
    }
}

/// Discovery documents name the authority the client called: MSAL rejects an issuer whose host
/// differs from it, which happens when `login.microsoftonline.com` is routed to the emulator.
fn authority(ctx: &RequestContext, input: &OpInput) -> String {
    const HOSTS: [&str; 4] = [
        "login.microsoftonline.com",
        "login.microsoftonline.us",
        "login.chinacloudapi.cn",
        "login.windows.net",
    ];
    match input.header("host") {
        Some(h) if HOSTS.contains(&h.split(':').next().unwrap_or(h)) => format!("https://{h}"),
        _ => ctx.public_base_url.clone(),
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Entra {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use gen::op::*;
        let base = &authority(ctx, &input);
        if op == TOKEN || op == TOKEN_V1 {
            // A registered application is held to its registration; any other client id still
            // gets an app-only token for any non-empty secret.
            let client_id = registered::client_id(&input);
            if let Some(id) = client_id
                .as_deref()
                .filter(|id| apps::registered_elsewhere(&self.host, &ctx.sandbox, id))
            {
                return Ok(registered::unknown_client(id));
            }
            let app = client_id.and_then(|id| apps::application(&self.host, &ctx.sandbox, &id));
            if let Some(app) = app {
                let out = self.registered_grant(ctx, base, &app, &input, op == TOKEN);
                return Ok(out.unwrap_or_else(|refused| refused));
            }
        }
        let tid = tenant(&input);
        let raw_tenant = input.param("tenant").unwrap_or("common");
        let host = base.split("://").nth(1).unwrap_or(base);
        Ok(match op {
            OPENID_CONFIGURATION | OPENID_CONFIGURATION_V1 => {
                let v2 = op == OPENID_CONFIGURATION;
                let suffix = if v2 { "/v2.0" } else { "" };
                OpOutput::json(json!({
                    "issuer": if v2 { format!("{base}/{tid}/v2.0") } else { format!("https://sts.windows.net/{tid}/") },
                    "authorization_endpoint": format!("{base}/{raw_tenant}/oauth2{suffix}/authorize"),
                    "token_endpoint": format!("{base}/{raw_tenant}/oauth2{suffix}/token"),
                    "device_authorization_endpoint": format!("{base}/{raw_tenant}/oauth2{suffix}/devicecode"),
                    "jwks_uri": format!("{base}/{raw_tenant}/discovery{suffix}/keys"),
                    "userinfo_endpoint": format!("{base}/oidc/userinfo"),
                    "tenant_region_scope": "NA",
                    "token_endpoint_auth_methods_supported": ["client_secret_post", "private_key_jwt", "client_secret_basic"],
                    "response_types_supported": ["code", "id_token", "code id_token", "id_token token"],
                    "scopes_supported": ["openid", "profile", "email", "offline_access"],
                    "subject_types_supported": ["pairwise"],
                    "id_token_signing_alg_values_supported": ["RS256"],
                }))
            }
            KEYS | KEYS_V1 => OpOutput::json(tokens::jwks()),
            AUTHORIZE => self.authorize(ctx, &input, false),
            AUTHORIZE_SUBMIT => self.authorize(ctx, &input, true),
            DEVICE_CODE => self
                .device_code(ctx, base, &input)
                .unwrap_or_else(|refused| refused),
            DEVICE_LOGIN => self.device_page(ctx, &input, false),
            DEVICE_LOGIN_SUBMIT => self.device_page(ctx, &input, true),
            USERINFO => self.user_info(ctx, &input),
            INSTANCE_DISCOVERY => OpOutput::json(json!({
                "tenant_discovery_endpoint": format!("{base}/{raw_tenant}/v2.0/.well-known/openid-configuration"),
                "api-version": "1.1",
                "metadata": [{"preferred_network": host, "preferred_cache": host, "aliases": [host]}],
            })),
            TOKEN => {
                let Some(scope) = input.body_str("scope") else {
                    return Ok(oauth_error(
                        400,
                        "invalid_request",
                        900144,
                        "The request body must contain the following parameter: 'scope'.",
                    ));
                };
                match self.grant(&input, &tid, &tokens::resource_from_scope(scope)) {
                    Ok((tok, _)) => OpOutput::json(json!({
                        "token_type": "Bearer",
                        "expires_in": tokens::LIFETIME_SECS,
                        "ext_expires_in": tokens::LIFETIME_SECS,
                        "access_token": tok,
                    })),
                    Err(e) => e,
                }
            }
            TOKEN_V1 => {
                let resource = input
                    .body_str("resource")
                    .unwrap_or("https://management.core.windows.net/")
                    .to_string();
                match self.grant(&input, &tid, &resource) {
                    Ok((tok, exp)) => OpOutput::json(json!({
                        "token_type": "Bearer",
                        "expires_in": tokens::LIFETIME_SECS.to_string(),
                        "expires_on": exp.to_string(),
                        "resource": resource,
                        "access_token": tok,
                    })),
                    Err(e) => e,
                }
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
