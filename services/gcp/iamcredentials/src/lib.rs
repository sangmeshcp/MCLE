#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::{identity, tokens};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

pub struct IamCredentials {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(IamCredentials { host: host.clone() })
}

#[async_trait::async_trait]
impl ServiceFacade for IamCredentials {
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
        if ctx.principal.kind == "anonymous" {
            return Err(CloudError::new(
                mcle_sdk::error::ErrorKind::Unauthenticated,
                "Request is missing required authentication credential.",
            ));
        }
        let sa = input
            .param("serviceAccountsId")
            .ok_or_else(|| CloudError::invalid("service account is required"))?
            .to_string();
        match identity::blocked(&self.host, &ctx.sandbox, &sa) {
            Some(identity::Blocked::Deleted) => {
                return Err(CloudError::not_found(format!(
                    "Not found; Gaia id not found for email {sa}"
                )));
            }
            Some(identity::Blocked::Disabled) => {
                return Err(CloudError::new(
                    mcle_sdk::error::ErrorKind::InvalidArgument,
                    format!("Service account {sa} is disabled."),
                )
                .with_code("FAILED_PRECONDITION"));
            }
            None => {}
        }
        match op {
            PROJECTS_SERVICE_ACCOUNTS_GENERATE_ACCESS_TOKEN => {
                let scope = match &input.body["scope"] {
                    Value::Array(a) => a
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" "),
                    _ => return Err(CloudError::invalid("scope is required")),
                };
                let (tok, rec) = tokens::issue(&self.host, &sa, &scope);
                let expire = time::OffsetDateTime::from_unix_timestamp(rec.expires_at)
                    .map_err(|e| CloudError::internal(e.to_string()))?
                    .format(&Rfc3339)
                    .unwrap_or_default();
                Ok(OpOutput::json(
                    json!({"accessToken": tok, "expireTime": expire}),
                ))
            }
            PROJECTS_SERVICE_ACCOUNTS_GENERATE_ID_TOKEN => {
                let aud = input
                    .body_str("audience")
                    .ok_or_else(|| CloudError::invalid("audience is required"))?;
                Ok(OpOutput::json(json!({"token": tokens::id_token(
                    &self.host,
                    &ctx.sandbox,
                    &sa,
                    aud,
                    input.body["includeEmail"].as_bool().unwrap_or(false),
                )})))
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}
