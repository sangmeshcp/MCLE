//! The Route 53 side of a DNS namespace, through Route 53's own operations and the caller's
//! permissions.

use crate::{text, CloudMap};
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{Body, CloudError, RequestContext, ResourceId};
use serde_json::{json, Value};

impl CloudMap {
    async fn route53(&self, ctx: &RequestContext, call: Call) -> Result<Value, CloudError> {
        let who = As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: ResourceId::Arn {
                partition: "aws".into(),
                service: "servicediscovery".into(),
                region: String::new(),
                account: String::new(),
                resource: "*".into(),
            },
            depth: 1,
        };
        let here = crate::arn(ctx, "*");
        let out = targets::invoke(&self.host, who, &here, call).await?;
        Ok(match &out.body {
            Body::Json(v) => v.clone(),
            Body::Text { data, .. } => {
                mcle_cloud_aws::xml::parse(data.as_bytes()).unwrap_or(Value::Null)
            }
            _ => Value::Null,
        })
    }

    /// Creates the hosted zone of a DNS namespace and returns its ID.
    pub(crate) async fn create_zone(
        &self,
        ctx: &RequestContext,
        name: &str,
        reference: &str,
        vpc: Option<&str>,
    ) -> Result<String, CloudError> {
        let mut body = json!({"Name": name, "CallerReference": reference});
        if let Some(vpc) = vpc {
            body["VPC"] = json!({"VPCId": vpc, "VPCRegion": crate::location(ctx).1});
        }
        let out = self
            .route53(ctx, Call::new("route53", "CreateHostedZone", body))
            .await?;
        let id = text(&out["CreateHostedZoneResponse"]["HostedZone"]["Id"]);
        let id = match id.is_empty() {
            true => text(&out["HostedZone"]["Id"]),
            false => id,
        };
        match id.rsplit('/').next().filter(|i| !i.is_empty()) {
            Some(i) => Ok(i.to_string()),
            None => Err(CloudError::internal("Route 53 returned no zone ID")),
        }
    }

    pub(crate) async fn delete_zone(
        &self,
        ctx: &RequestContext,
        zone: &str,
    ) -> Result<(), CloudError> {
        let mut call = Call::new("route53", "DeleteHostedZone", Value::Null);
        call.path.push(("Id".into(), zone.into()));
        self.route53(ctx, call).await?;
        Ok(())
    }

    /// Applies `changes`, each an action and a record set, in one batch.
    pub(crate) async fn change_records(
        &self,
        ctx: &RequestContext,
        zone: &str,
        changes: Vec<(&str, Value)>,
    ) -> Result<(), CloudError> {
        if changes.is_empty() {
            return Ok(());
        }
        let changes: Vec<Value> = changes
            .into_iter()
            .map(|(action, set)| json!({"Action": action, "ResourceRecordSet": set}))
            .collect();
        let mut call = Call::new(
            "route53",
            "ChangeResourceRecordSets",
            json!({"ChangeBatch": {"Changes": {"Change": changes}}}),
        );
        call.path.push(("Id".into(), zone.into()));
        self.route53(ctx, call).await?;
        Ok(())
    }
}
