#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::tokens;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";

pub struct Sts {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Sts { host: host.clone() })
}

// `//iam.googleapis.com/projects/N/locations/global/workloadIdentityPools/P/providers/X`
// → `principal://iam.googleapis.com/projects/N/locations/global/workloadIdentityPools/P/subject/<sub>`.
fn federated_principal(audience: &str, subject: &str) -> String {
    let pool = audience
        .trim_start_matches("//iam.googleapis.com/")
        .split("/providers/")
        .next()
        .unwrap_or("");
    format!("principal://iam.googleapis.com/{pool}/subject/{subject}")
}

impl Sts {
    fn exchange(&self, input: &OpInput) -> OpOutput {
        let f = |k| input.body_str(k);
        if f("grant_type") != Some(TOKEN_EXCHANGE) {
            return tokens::oauth_error(
                "unsupported_grant_type",
                "grant_type must be token-exchange",
            );
        }
        let (Some(subject_token), Some(audience)) = (f("subject_token"), f("audience")) else {
            return tokens::oauth_error(
                "invalid_request",
                "subject_token and audience are required",
            );
        };
        // OIDC subject tokens carry `sub`; other credential sources (e.g. AWS signed
        // requests) are opaque, so fall back to a stable placeholder subject.
        let sub = if mcle_identity::jwt_claims(subject_token).is_some() {
            match mcle_identity::federated_claims(
                subject_token,
                self.host.clock.now().unix_timestamp(),
            ) {
                Ok(c) => c["sub"].as_str().unwrap_or("external").to_string(),
                Err(e) => {
                    return tokens::oauth_error(
                        "invalid_grant",
                        &format!("The subject token is invalid: {e}"),
                    );
                }
            }
        } else {
            "external".into()
        };
        let (tok, _) = tokens::issue(
            &self.host,
            &federated_principal(audience, &sub),
            f("scope").unwrap_or(""),
        );
        OpOutput::json(json!({
            "access_token": tok,
            "issued_token_type": "urn:ietf:params:oauth:token-type:access_token",
            "token_type": "Bearer",
            "expires_in": tokens::LIFETIME_SECS,
        }))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Sts {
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
        match op {
            gen::op::TOKEN => Ok(self.exchange(&input)),
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn principal_from_audience() {
        assert_eq!(
            super::federated_principal(
                "//iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/gh/providers/actions",
                "repo:o/r"
            ),
            "principal://iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/gh/subject/repo:o/r"
        );
    }
}
