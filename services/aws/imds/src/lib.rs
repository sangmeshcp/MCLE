#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::sessions;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const INSTANCE_ID: &str = "i-0mcle00000000000";

pub struct Imds {
    host: Host,
    role: String,
}

/// The instance role defaults to `mcle-instance-role`; set `MCLE_AWS_INSTANCE_ROLE` to override.
pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let role =
        std::env::var("MCLE_AWS_INSTANCE_ROLE").unwrap_or_else(|_| "mcle-instance-role".into());
    Arc::new(Imds {
        host: host.clone(),
        role,
    })
}

fn text(data: impl Into<String>) -> OpOutput {
    OpOutput {
        status: 200,
        headers: vec![],
        body: Body::Text {
            content_type: "text/plain".into(),
            data: data.into(),
        },
    }
}

impl Imds {
    fn not_found() -> CloudError {
        CloudError::not_found("Not Found").with_code("NotFound")
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Imds {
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
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let now = self.host.clock.now();
        Ok(match op {
            PUT_TOKEN => {
                let ttl = input
                    .header("x-aws-ec2-metadata-token-ttl-seconds")
                    .unwrap_or("21600");
                text(format!("mcle-imds-{}", self.host.ids.alnum(32)))
                    .with_header("x-aws-ec2-metadata-token-ttl-seconds", ttl)
            }
            LIST_ROLES => text(self.role.clone()),
            GET_ROLE_CREDENTIALS => {
                if input.param("roleName") != Some(self.role.as_str()) {
                    return Err(Self::not_found());
                }
                let arn = format!(
                    "arn:aws:sts::{account}:assumed-role/{}/{INSTANCE_ID}",
                    self.role
                );
                let user_id = format!("AROAMCLEINSTANCEROLE:{INSTANCE_ID}");
                let s = sessions::mint(&self.host, &account, &arn, &user_id, 21600);
                OpOutput::json(json!({
                    "Code": "Success",
                    "LastUpdated": now.replace_nanosecond(0).unwrap_or(now).format(&time_fmt()).unwrap_or_default(),
                    "Type": "AWS-HMAC",
                    "AccessKeyId": s.access_key_id,
                    "SecretAccessKey": s.secret_access_key,
                    "Token": s.session_token,
                    "Expiration": s.expiration,
                }))
            }
            GET_IAM_INFO => OpOutput::json(json!({
                "Code": "Success",
                "InstanceProfileArn": format!("arn:aws:iam::{account}:instance-profile/{}", self.role),
                "InstanceProfileId": "AIPAMCLEINSTANCEPROFILE",
            })),
            GET_INSTANCE_ID => text(INSTANCE_ID),
            GET_REGION => text(region),
            GET_AVAILABILITY_ZONE => text(format!("{region}a")),
            GET_IDENTITY_DOCUMENT => OpOutput::json(json!({
                "accountId": account,
                "region": region,
                "availabilityZone": format!("{region}a"),
                "instanceId": INSTANCE_ID,
                "instanceType": "t3.micro",
                "architecture": "x86_64",
                "imageId": "ami-0mcle0000000000",
            })),
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

fn time_fmt() -> time::format_description::well_known::Rfc3339 {
    time::format_description::well_known::Rfc3339
}
