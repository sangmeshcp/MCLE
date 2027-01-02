//! Query logging configurations and the VPCs they cover.

use crate::{error, invalid, location, name_of, tags_of, text, Record, Resolver};
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{CloudError, RequestContext, ResourceId};
use serde_json::{json, Value};

impl Resolver {
    async fn destination(&self, ctx: &RequestContext, arn: &str) -> Result<(), CloudError> {
        let call = if let Some(rest) = arn.strip_prefix("arn:aws:s3:::") {
            let mut c = Call::new("s3", "HeadBucket", Value::Null);
            let bucket = rest.split('/').next().unwrap_or_default();
            c.path.push(("Bucket".into(), bucket.into()));
            c
        } else if let Some((_, name)) = arn
            .strip_prefix("arn:aws:logs:")
            .and_then(|r| r.split_once(":log-group:"))
        {
            let name = name.trim_end_matches(":*");
            Call::new(
                "logs",
                "DescribeLogStreams",
                json!({ "logGroupName": name }),
            )
        } else if let Some((_, name)) = arn
            .strip_prefix("arn:aws:firehose:")
            .and_then(|r| r.split_once(":deliverystream/"))
        {
            Call::new(
                "firehose",
                "DescribeDeliveryStream",
                json!({ "DeliveryStreamName": name }),
            )
        } else {
            return Err(invalid(
                "DestinationArn names an S3 bucket, a log group or a Firehose stream",
            ));
        };
        let who = As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: ResourceId::Arn {
                partition: "aws".into(),
                service: "route53resolver".into(),
                region: String::new(),
                account: String::new(),
                resource: "*".into(),
            },
            depth: 1,
        };
        targets::invoke(&self.host, who, &Self::arn(ctx, "*"), call)
            .await
            .map(|_| ())
            .map_err(|_| crate::missing("Destination", arn))
    }

    pub(crate) async fn create_query_log(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = name_of(&b["Name"])?
            .filter(|n| !n.is_empty())
            .ok_or_else(|| invalid("Name is required"))?;
        let destination = text(&b["DestinationArn"]);
        let tags = tags_of(&b["Tags"])?;
        let request = self.first_use(ctx, "querylog", b)?;
        self.destination(ctx, destination).await?;
        let id = self.id("rqlc");
        let view = json!({
            "Id": id, "Arn": Self::arn(ctx, &format!("resolver-query-log-config/{id}")),
            "Name": name, "OwnerId": location(ctx).0, "Status": "CREATED",
            "ShareStatus": "NOT_SHARED", "DestinationArn": destination,
            "CreatorRequestId": request, "CreationTime": self.now(),
        });
        let record = Record {
            view,
            tags,
            extra: Value::Null,
        };
        self.put(ctx, "querylog", &id, &record)?;
        Ok(json!({ "ResolverQueryLogConfig": self.counted(ctx, record.view) }))
    }

    fn counted(&self, ctx: &RequestContext, mut view: Value) -> Value {
        let n = self
            .all(ctx, "querylogassociation")
            .iter()
            .filter(|(_, a)| a.view["ResolverQueryLogConfigId"] == view["Id"])
            .count();
        view["AssociationCount"] = json!(n);
        view
    }

    fn query_log(&self, ctx: &RequestContext, b: &Value) -> Result<Record, CloudError> {
        self.need(
            ctx,
            "querylog",
            "Query logging configuration",
            &b["ResolverQueryLogConfigId"],
        )
    }

    /// The listings of this pair name their filter values and totals differently.
    fn totals(b: &Value, member: &str, items: Vec<(String, Value)>) -> Result<Value, CloudError> {
        if !b["SortBy"].is_null() {
            return Err(invalid("MCLE does not support SortBy"));
        }
        let total = items.len();
        let mut out = crate::listing(b, member, items)?;
        // Without filters every record counts, not only those on this page.
        let filtered = match b["Filters"].is_null() {
            true => total,
            false => out[member].as_array().map_or(0, Vec::len),
        };
        out["TotalCount"] = json!(total);
        out["TotalFilteredCount"] = json!(filtered);
        if let Some(o) = out.as_object_mut() {
            o.remove("MaxResults");
        }
        Ok(out)
    }

    pub(crate) fn query_log_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "GetResolverQueryLogConfig" => self
                .query_log(ctx, b)
                .map(|r| json!({ "ResolverQueryLogConfig": self.counted(ctx, r.view) })),
            "ListResolverQueryLogConfigs" => {
                let items = self
                    .views(ctx, "querylog")
                    .into_iter()
                    .map(|(k, v)| (k, self.counted(ctx, v)))
                    .collect();
                Self::totals(b, "ResolverQueryLogConfigs", items)
            }
            "DeleteResolverQueryLogConfig" => self.delete_query_log(ctx, b),
            "AssociateResolverQueryLogConfig" => self.associate_query_log(ctx, b),
            "DisassociateResolverQueryLogConfig" => self.disassociate_query_log(ctx, b),
            "GetResolverQueryLogConfigAssociation" => self
                .need(
                    ctx,
                    "querylogassociation",
                    "Query logging association",
                    &b["ResolverQueryLogConfigAssociationId"],
                )
                .map(|r| json!({ "ResolverQueryLogConfigAssociation": r.view })),
            "ListResolverQueryLogConfigAssociations" => Self::totals(
                b,
                "ResolverQueryLogConfigAssociations",
                self.views(ctx, "querylogassociation"),
            ),
            _ => return None,
        })
    }

    fn delete_query_log(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let r = self.query_log(ctx, b)?;
        let view = self.counted(ctx, r.view);
        if view["AssociationCount"] != 0 {
            return Err(error(
                "InvalidRequestException",
                "disassociate every VPC before deleting the configuration",
            ));
        }
        self.delete(ctx, "querylog", text(&view["Id"]));
        let mut view = view;
        view["Status"] = json!("DELETING");
        Ok(json!({ "ResolverQueryLogConfig": view }))
    }

    fn find_association(
        &self,
        ctx: &RequestContext,
        config: &Value,
        resource: &Value,
    ) -> Option<(String, Record)> {
        self.all(ctx, "querylogassociation")
            .into_iter()
            .find(|(_, a)| {
                a.view["ResolverQueryLogConfigId"] == *config && a.view["ResourceId"] == *resource
            })
    }

    fn associate_query_log(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let config = self.query_log(ctx, b)?;
        let resource = text(&b["ResourceId"]);
        if resource.is_empty() {
            return Err(invalid("ResourceId is required"));
        }
        if self
            .find_association(ctx, &config.view["Id"], &b["ResourceId"])
            .is_some()
        {
            return Err(error(
                "ResourceExistsException",
                format!("{resource} is already associated"),
            ));
        }
        let id = self.id("rqlca");
        let view = json!({
            "Id": id, "ResolverQueryLogConfigId": config.view["Id"], "ResourceId": resource,
            "Status": "ACTIVE", "Error": "NONE", "ErrorMessage": "",
            "CreationTime": self.now(),
        });
        let record = Record {
            view,
            ..Record::default()
        };
        self.put(ctx, "querylogassociation", &id, &record)?;
        Ok(json!({ "ResolverQueryLogConfigAssociation": record.view }))
    }

    fn disassociate_query_log(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (id, r) = self
            .find_association(ctx, &b["ResolverQueryLogConfigId"], &b["ResourceId"])
            .ok_or_else(|| crate::missing("Association of resource", text(&b["ResourceId"])))?;
        self.delete(ctx, "querylogassociation", &id);
        let mut view = r.view;
        view["Status"] = json!("DELETING");
        Ok(json!({ "ResolverQueryLogConfigAssociation": view }))
    }
}
