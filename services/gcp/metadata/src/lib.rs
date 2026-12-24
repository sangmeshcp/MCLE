#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::{tokens, DEFAULT_PROJECT};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const NUMERIC_PROJECT: &str = "123456789012";
const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

pub struct Metadata {
    host: Host,
    email: String,
}

/// The default service account is `mcle-default@<project>.iam.gserviceaccount.com`;
/// set `MCLE_GCP_SERVICE_ACCOUNT` to override.
pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let email = std::env::var("MCLE_GCP_SERVICE_ACCOUNT")
        .unwrap_or_else(|_| format!("mcle-default@{DEFAULT_PROJECT}.iam.gserviceaccount.com"));
    Arc::new(Metadata {
        host: host.clone(),
        email,
    })
}

fn text(data: impl Into<String>) -> OpOutput {
    OpOutput {
        status: 200,
        headers: vec![],
        body: Body::Text {
            content_type: "application/text".into(),
            data: data.into(),
        },
    }
}

impl Metadata {
    fn account(&self, input: &OpInput) -> Result<(), CloudError> {
        match input.param("account") {
            Some("default") => Ok(()),
            Some(a) if a == self.email => Ok(()),
            _ => Err(CloudError::not_found("Not Found")),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Metadata {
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
        if input.header("metadata-flavor") != Some("Google") {
            return Err(CloudError::access_denied(
                "Missing Metadata-Flavor:Google header.",
            ));
        }
        let out = match op {
            PING => text("computeMetadata/\n"),
            PROJECT_ID => text(DEFAULT_PROJECT),
            NUMERIC_PROJECT_ID => text(NUMERIC_PROJECT),
            INSTANCE_ID => text("1234567890123456789"),
            ZONE => text(format!("projects/{NUMERIC_PROJECT}/zones/us-central1-a")),
            UNIVERSE_DOMAIN => text("googleapis.com"),
            LIST_SERVICE_ACCOUNTS => text(format!("default/\n{}/\n", self.email)),
            SERVICE_ACCOUNT => {
                self.account(&input)?;
                if input.query("recursive") == Some("true") {
                    OpOutput::json(
                        json!({"aliases": ["default"], "email": self.email, "scopes": [SCOPE]}),
                    )
                } else {
                    text("aliases\nemail\nidentity\nscopes\ntoken\n")
                }
            }
            SERVICE_ACCOUNT_EMAIL => {
                self.account(&input)?;
                text(self.email.clone())
            }
            SERVICE_ACCOUNT_SCOPES => {
                self.account(&input)?;
                text(format!("{SCOPE}\n"))
            }
            SERVICE_ACCOUNT_TOKEN => {
                self.account(&input)?;
                let scope = input.query("scopes").unwrap_or(SCOPE).replace(',', " ");
                let (tok, _) = tokens::issue(&self.host, &self.email, &scope);
                OpOutput::json(tokens::oauth_response(&tok))
            }
            SERVICE_ACCOUNT_IDENTITY => {
                self.account(&input)?;
                let aud = input
                    .query("audience")
                    .ok_or_else(|| CloudError::invalid("non-empty audience parameter required"))?;
                text(tokens::id_token(&self.host, &self.email, aud))
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        };
        Ok(out.with_header("metadata-flavor", "Google"))
    }
}
