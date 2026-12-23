#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::{apps, tokens, DEFAULT_TENANT};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

pub struct ManagedIdentity {
    host: Host,
    client_id: String,
}

/// The default identity's client id is `00000000-0000-0000-0000-0000000000ad`; set
/// `MCLE_AZURE_MI_CLIENT_ID` to override. Requests naming another `client_id` get a
/// token for that (user-assigned) identity.
pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let client_id = std::env::var("MCLE_AZURE_MI_CLIENT_ID")
        .unwrap_or_else(|_| "00000000-0000-0000-0000-0000000000ad".into());
    Arc::new(ManagedIdentity {
        host: host.clone(),
        client_id,
    })
}

#[async_trait::async_trait]
impl ServiceFacade for ManagedIdentity {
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
        // azure-identity probes IMDS without the Metadata header and expects a 400 when it is present.
        match op {
            IMDS_TOKEN if input.header("metadata") != Some("true") => {
                return Err(
                    CloudError::invalid("Required metadata header not specified")
                        .with_code("bad_request"),
                );
            }
            APP_SERVICE_TOKEN if input.header("x-identity-header").is_none() => {
                return Err(CloudError::access_denied("X-IDENTITY-HEADER is required"));
            }
            IMDS_TOKEN | APP_SERVICE_TOKEN => {}
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
        let resource = input
            .query("resource")
            .ok_or_else(|| {
                CloudError::invalid("Required query variable 'resource' is missing")
                    .with_code("invalid_request")
            })?
            .trim_end_matches("/.default")
            .to_string();
        let client_id = input
            .query("client_id")
            .unwrap_or(&self.client_id)
            .to_string();
        // A registered application is not a managed identity: it gets a token for its secret,
        // never from here.
        if apps::application(&self.host, &ctx.sandbox, &client_id).is_some()
            || apps::registered_elsewhere(&self.host, &ctx.sandbox, &client_id)
        {
            return Err(CloudError::invalid("Identity not found").with_code("invalid_request"));
        }
        let (tok, exp) = tokens::access_token(
            &self.host,
            DEFAULT_TENANT,
            &client_id,
            &resource,
            json!({"idtyp": "app", "xms_mirid": format!("/subscriptions/{}/resourcegroups/mcle/providers/Microsoft.ManagedIdentity/userAssignedIdentities/mcle", mcle_cloud_azure::DEFAULT_SUBSCRIPTION)}),
        );
        Ok(OpOutput::json(if op == IMDS_TOKEN {
            json!({
                "access_token": tok,
                "client_id": client_id,
                "expires_in": tokens::LIFETIME_SECS.to_string(),
                "expires_on": exp.to_string(),
                "ext_expires_in": tokens::LIFETIME_SECS.to_string(),
                "not_before": (exp - tokens::LIFETIME_SECS).to_string(),
                "resource": resource,
                "token_type": "Bearer",
            })
        } else {
            json!({"access_token": tok, "expires_on": exp, "resource": resource, "token_type": "Bearer", "client_id": client_id})
        }))
    }
}
