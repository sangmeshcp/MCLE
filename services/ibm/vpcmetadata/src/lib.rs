#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::tokens;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub const INSTANCE_ID: &str = "0717_00000000-0000-0000-0000-00000000mcle";

pub struct VpcMetadata {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(VpcMetadata { host: host.clone() })
}

fn ts(secs: i64) -> String {
    OffsetDateTime::from_unix_timestamp(secs)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

fn token_body(token: String, iat: i64, exp: i64) -> OpOutput {
    OpOutput::json(json!({
        "access_token": token,
        "created_at": ts(iat),
        "expires_at": ts(exp),
        "expires_in": exp - iat,
    }))
}

impl VpcMetadata {
    fn instance_token(&self, input: &OpInput) -> OpOutput {
        let ttl = input
            .body
            .get("expires_in")
            .and_then(Value::as_i64)
            .unwrap_or(300)
            .clamp(5, 3600);
        let iat = self.host.clock.now().unix_timestamp();
        let crn = format!(
            "crn:v1:bluemix:public:is:us-south-1:a/{}::instance:{INSTANCE_ID}",
            mcle_cloud_ibm::DEFAULT_ACCOUNT
        );
        let token = mcle_identity::issue_unsigned_jwt(&json!({
            "sub": crn,
            "sub_type": "VPCInstance",
            "instance_id": INSTANCE_ID,
            "account": {"bss": mcle_cloud_ibm::DEFAULT_ACCOUNT},
            "iat": iat,
            "exp": iat + ttl,
        }));
        token_body(token, iat, iat + ttl)
    }

    fn iam_token(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let instance = input
            .header("authorization")
            .and_then(mcle_identity::bearer)
            .and_then(mcle_identity::jwt_claims)
            .filter(|c| c["sub_type"] == "VPCInstance")
            .ok_or_else(|| {
                CloudError::new(
                    ErrorKind::Unauthenticated,
                    "An instance identity token is required.",
                )
                .with_code("missing_authorization")
            })?;
        let profile = input.body.pointer("/trusted_profile").and_then(|p| {
            ["id", "name", "crn"]
                .iter()
                .find_map(|k| p.get(*k).and_then(Value::as_str))
        });
        let iam_id = tokens::profile_id(profile.unwrap_or(tokens::DEFAULT_PROFILE_ID));
        let (token, iat, exp) = tokens::access_token(
            &self.host,
            &ctx.public_base_url,
            &iam_id,
            "urn:ibm:params:oauth:grant-type:cr-token",
            json!({"cr_sub": instance["sub"]}),
        );
        Ok(token_body(token, iat, exp))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for VpcMetadata {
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
        // ibm-cloud-sdk-core < 3.25 omits the header on the IAM-token exchange and relies on the bearer token.
        let needs_flavor = matches!(op, CREATE_ACCESS_TOKEN | CREATE_ACCESS_TOKEN_V2);
        if needs_flavor && input.header("metadata-flavor") != Some("ibm") {
            return Err(
                CloudError::invalid("Metadata-Flavor: ibm header is required")
                    .with_code("missing_metadata_flavor"),
            );
        }
        match op {
            CREATE_ACCESS_TOKEN | CREATE_ACCESS_TOKEN_V2 => Ok(self.instance_token(&input)),
            CREATE_IAM_TOKEN | CREATE_IAM_TOKEN_V2 => self.iam_token(ctx, &input),
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}
