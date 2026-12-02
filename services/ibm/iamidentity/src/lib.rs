#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::tokens;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct IamIdentity {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(IamIdentity { host: host.clone() })
}

#[async_trait::async_trait]
impl ServiceFacade for IamIdentity {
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
        if op != gen::op::GET_TOKEN {
            return Err(CloudError::not_implemented(&ctx.service, &ctx.op));
        }
        let grant = input.body_str("grant_type").unwrap_or("");
        let profile = || {
            input
                .body_str("profile_id")
                .or(input.body_str("profile_name"))
                .or(input.body_str("profile_crn"))
                .ok_or_else(|| {
                    CloudError::invalid(
                        "Either profile_id, profile_name or profile_crn is required.",
                    )
                    .with_code("BXNIM0414E")
                })
        };
        let (iam_id, extra) = match grant {
            "urn:ibm:params:oauth:grant-type:apikey" => {
                let key = input
                    .body_str("apikey")
                    .filter(|k| !k.is_empty())
                    .ok_or_else(|| {
                        CloudError::invalid("Provided API key could not be found.")
                            .with_code("BXNIM0415E")
                    })?;
                (tokens::service_id(key), Value::Null)
            }
            // Compute-resource token (e.g. a Kubernetes or CI OIDC token) exchanged for a trusted profile.
            "urn:ibm:params:oauth:grant-type:cr-token" => {
                let cr = input
                    .body_str("cr_token")
                    .ok_or_else(|| "missing".to_string())
                    .and_then(|t| {
                        mcle_identity::federated_claims(t, self.host.clock.now().unix_timestamp())
                    })
                    .map_err(|_| {
                        CloudError::invalid("Provided CR token is invalid.").with_code("BXNIM0438E")
                    })?;
                (
                    tokens::profile_id(profile()?),
                    json!({"cr_iss": cr["iss"], "cr_sub": cr["sub"]}),
                )
            }
            "urn:ibm:params:oauth:grant-type:assume" => {
                (tokens::profile_id(profile()?), Value::Null)
            }
            _ => {
                return Err(
                    CloudError::invalid(format!("Unsupported grant type `{grant}`."))
                        .with_code("BXNIM0109E"),
                )
            }
        };
        let (token, _, exp) =
            tokens::access_token(&self.host, &ctx.public_base_url, &iam_id, grant, extra);
        Ok(OpOutput::json(json!({
            "access_token": token,
            "refresh_token": "not_supported",
            "token_type": "Bearer",
            "expires_in": tokens::LIFETIME_SECS,
            "expiration": exp,
            "scope": "ibm openid",
        })))
    }
}
