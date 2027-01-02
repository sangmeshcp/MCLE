#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod delivery;
mod events;
mod groups;
mod insights;
pub mod pattern;
mod query;
mod saved;

use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const LOG_GROUP: &str = "log_group";
const METRIC_FILTER: &str = "metric_filter";
const SUBSCRIPTION_FILTER: &str = "subscription_filter";

/// Log groups on the generic CRUD engine, plus metric and subscription filters, which are
/// keyed by log group and filter name and replaced on every put.
pub struct Logs {
    generic: GenericCrudFacade,
    engine: CrudEngine,
    telemetry: Telemetry,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Logs {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        engine: CrudEngine::new(host),
        telemetry: Telemetry::new(host),
        host: host.clone(),
    })
}

pub(crate) fn error(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code).with_status(400)
}

pub(crate) fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn parent(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, region } => format!("{account}/{region}"),
        _ => "000000000000/us-east-1".into(),
    }
}

impl Logs {
    pub(crate) fn require_group(
        &self,
        ctx: &RequestContext,
        group: &str,
    ) -> Result<(), CloudError> {
        self.engine
            .get(&ctx.sandbox, LOG_GROUP, &format!("{}/{group}", parent(ctx)))
            .map(|_| ())
            .ok_or_else(|| {
                error(
                    ErrorKind::NotFound,
                    "ResourceNotFoundException",
                    "The specified log group does not exist.",
                )
            })
    }

    fn key(ctx: &RequestContext, group: &str, name: &str) -> String {
        format!("{}/{group}:{name}", parent(ctx))
    }

    fn put(
        &self,
        ctx: &RequestContext,
        ty: &str,
        b: &Value,
        fields: &[&str],
    ) -> Result<OpOutput, CloudError> {
        let group = str_of(b, "logGroupName");
        let name = str_of(b, "filterName");
        self.require_group(ctx, group)?;
        let key = Self::key(ctx, group, name);
        let created = self
            .engine
            .get(&ctx.sandbox, ty, &key)
            .map(|r| r.body["creationTime"].clone());
        if ty == SUBSCRIPTION_FILTER && created.is_none() {
            let count = self
                .engine
                .list(&ctx.sandbox, ty, &parent(ctx))
                .iter()
                .filter(|r| r.body["logGroupName"] == group)
                .count();
            if count >= 2 {
                return Err(error(
                    ErrorKind::Conflict,
                    "LimitExceededException",
                    "Resource limit exceeded.",
                ));
            }
        }
        let mut body = json!({
            "filterName": name,
            "logGroupName": group,
            "filterPattern": b.get("filterPattern").cloned().unwrap_or(json!("")),
            "creationTime": created.unwrap_or(json!(self.host.clock.now().unix_timestamp() * 1000)),
        });
        for f in fields {
            if let Some(v) = b.get(*f).filter(|v| !v.is_null()) {
                body[*f] = v.clone();
            }
        }
        if ty == SUBSCRIPTION_FILTER && body.get("distribution").is_none() {
            body["distribution"] = json!("ByLogStream");
        }
        if let Some(rec) = self.engine.get(&ctx.sandbox, ty, &key) {
            self.engine.replace(&ctx.sandbox, rec, body)?;
        } else {
            let t = CrudTarget {
                id: key,
                name: name.to_string(),
                parent: parent(ctx),
            };
            self.engine.create(&ctx.sandbox, ty, &t, body)?;
        }
        Ok(OpOutput::json(json!({})))
    }

    fn delete(&self, ctx: &RequestContext, ty: &str, b: &Value) -> Result<OpOutput, CloudError> {
        let group = str_of(b, "logGroupName");
        self.require_group(ctx, group)?;
        let key = Self::key(ctx, group, str_of(b, "filterName"));
        self.engine.delete(&ctx.sandbox, ty, &key).ok_or_else(|| {
            error(
                ErrorKind::NotFound,
                "ResourceNotFoundException",
                "The specified filter does not exist.",
            )
        })?;
        Ok(OpOutput::json(json!({})))
    }

    fn describe(
        &self,
        ctx: &RequestContext,
        ty: &str,
        b: &Value,
        field: &str,
    ) -> Result<OpOutput, CloudError> {
        let group = b.get("logGroupName").and_then(Value::as_str);
        if let Some(g) = group {
            self.require_group(ctx, g)?;
        }
        let prefix = str_of(b, "filterNamePrefix");
        let metric = b.get("metricName").and_then(Value::as_str);
        let namespace = b.get("metricNamespace").and_then(Value::as_str);
        let mut recs = self.engine.list(&ctx.sandbox, ty, &parent(ctx));
        recs.sort_by(|a, b| a.name.cmp(&b.name));
        let items: Vec<Value> = recs
            .into_iter()
            .map(|r| r.body)
            .filter(|f| group.is_none_or(|g| f["logGroupName"] == g))
            .filter(|f| str_of(f, "filterName").starts_with(prefix))
            .filter(|f| {
                let transforms = f["metricTransformations"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                metric.is_none_or(|m| transforms.iter().any(|t| t["metricName"] == m))
                    && namespace
                        .is_none_or(|n| transforms.iter().any(|t| t["metricNamespace"] == n))
            })
            .collect();
        Ok(OpOutput::json(json!({ field: items })))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Logs {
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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let b = &input.body;
        if meta.name.contains("Deliver") {
            return self.delivery(ctx, meta.name, b).map(OpOutput::json);
        }
        if matches!(
            meta.name,
            "ListTagsForResource" | "TagResource" | "UntagResource"
        ) && Self::is_delivery_arn(str_of(b, "resourceArn"))
        {
            return self.delivery_tags(ctx, meta.name, b).map(OpOutput::json);
        }
        match meta.name {
            "StartQuery" | "GetQueryResults" | "StopQuery" | "DescribeQueries" => {
                self.query_op(ctx, meta.name, b).map(OpOutput::json)
            }
            "ListLogGroups" => self.list_groups(ctx, b).map(OpOutput::json),
            "DescribeLogGroups" => {
                let all = self.generic.serve_now(ctx, meta, input.clone())?;
                Self::select_groups(all, b)
            }
            "AssociateKmsKey" | "DisassociateKmsKey" => {
                self.kms_key(ctx, meta.name, b).map(OpOutput::json)
            }
            "PutDataProtectionPolicy"
            | "GetDataProtectionPolicy"
            | "DeleteDataProtectionPolicy" => {
                self.data_protection(ctx, meta.name, b).map(OpOutput::json)
            }
            "PutDestination"
            | "PutDestinationPolicy"
            | "DeleteDestination"
            | "DescribeDestinations" => self.destinations(ctx, meta.name, b).map(OpOutput::json),
            "PutResourcePolicy"
            | "DescribeResourcePolicies"
            | "DeleteResourcePolicy"
            | "PutQueryDefinition"
            | "DescribeQueryDefinitions"
            | "DeleteQueryDefinition" => self.saved_op(ctx, meta.name, b).map(OpOutput::json),
            "PutMetricFilter" => self.put(
                ctx,
                METRIC_FILTER,
                b,
                &["metricTransformations", "applyOnTransformedLogs"],
            ),
            "DescribeMetricFilters" => self.describe(ctx, METRIC_FILTER, b, "metricFilters"),
            "DeleteMetricFilter" => self.delete(ctx, METRIC_FILTER, b),
            "PutSubscriptionFilter" => self.put(
                ctx,
                SUBSCRIPTION_FILTER,
                b,
                &[
                    "destinationArn",
                    "roleArn",
                    "distribution",
                    "applyOnTransformedLogs",
                ],
            ),
            "DescribeSubscriptionFilters" => {
                self.describe(ctx, SUBSCRIPTION_FILTER, b, "subscriptionFilters")
            }
            "DeleteSubscriptionFilter" => self.delete(ctx, SUBSCRIPTION_FILTER, b),
            "CreateLogStream" | "DeleteLogStream" | "DescribeLogStreams" | "PutLogEvents"
            | "GetLogEvents" | "FilterLogEvents" | "TestMetricFilter" => {
                self.events(ctx, meta.name, b).map(OpOutput::json)
            }
            "PutRetentionPolicy" | "DeleteRetentionPolicy" => {
                let group = str_of(b, "logGroupName").to_string();
                let days = b.get("retentionInDays").and_then(Value::as_i64);
                let out = self.generic.serve_now(ctx, meta, input)?;
                let keep = if meta.name == "PutRetentionPolicy" {
                    days.map(|d| d * 86_400_000)
                } else {
                    None
                };
                self.telemetry
                    .set_retention(&ctx.sandbox, &Self::scoped(ctx, &group), keep)?;
                Ok(out)
            }
            "DeleteLogGroup" => {
                let group = str_of(b, "logGroupName").to_string();
                let out = self.generic.serve_now(ctx, meta, input)?;
                self.telemetry
                    .delete_group(&ctx.sandbox, &Self::scoped(ctx, &group));
                self.drop_group_policies(ctx, &group);
                for ty in [METRIC_FILTER, SUBSCRIPTION_FILTER] {
                    for r in self.engine.list(&ctx.sandbox, ty, &parent(ctx)) {
                        if r.body["logGroupName"] == group.as_str() {
                            self.engine.delete(&ctx.sandbox, ty, &r.id);
                        }
                    }
                }
                Ok(out)
            }
            _ => self.generic.serve_now(ctx, meta, input),
        }
    }
}
