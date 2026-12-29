#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Scalable targets, scaling policies and scheduled actions. Targets are keyed by
/// namespace, resource and dimension; registering an existing one updates it in place.
pub struct AppAutoScaling {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(AppAutoScaling {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

const TARGET: &str = "scalable-target";
const POLICY: &str = "scaling-policy";
const SCHEDULED: &str = "scheduled-action";
const TARGET_KEYS: [&str; 3] = ["ServiceNamespace", "ResourceId", "ScalableDimension"];

fn err(code: &str, msg: impl Into<String>) -> CloudError {
    let kind = match code {
        "ObjectNotFoundException" | "ResourceNotFoundException" => ErrorKind::NotFound,
        _ => ErrorKind::InvalidArgument,
    };
    CloudError::new(kind, msg).with_code(code).with_status(400)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn account_region(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn parent(ctx: &RequestContext) -> String {
    let (account, region) = account_region(ctx);
    format!("{account}/{region}")
}

fn target_key(ctx: &RequestContext, body: &Value) -> String {
    let parts: Vec<&str> = TARGET_KEYS.iter().map(|k| str_of(body, k)).collect();
    format!("{}/{}", parent(ctx), parts.join("|"))
}

/// Request members that filter a describe call, matched against the stored record.
fn matches(rec: &Value, input: &Value, list_filter: (&str, &str)) -> bool {
    let scalar = TARGET_KEYS[1..].iter().all(|k| {
        input
            .get(*k)
            .is_none_or(|v| v.is_null() || rec.get(*k) == Some(v))
    });
    let (filter, field) = list_filter;
    let listed = match input.get(filter).and_then(Value::as_array) {
        Some(a) if !a.is_empty() => a.iter().any(|v| rec.get(field) == Some(v)),
        _ => true,
    };
    rec["ServiceNamespace"] == input["ServiceNamespace"] && scalar && listed
}

fn page(items: Vec<Value>, field: &str, input: &Value) -> Value {
    let max = input
        .get("MaxResults")
        .and_then(Value::as_u64)
        .unwrap_or(50) as usize;
    let start = str_of(input, "NextToken").parse::<usize>().unwrap_or(0);
    let end = (start + max).min(items.len());
    let mut out = json!({ field: items[start.min(end)..end] });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    out
}

impl AppAutoScaling {
    fn now(&self) -> f64 {
        let t = self.host.clock.now();
        t.unix_timestamp() as f64 + f64::from(t.millisecond()) / 1000.0
    }

    fn records(&self, ctx: &RequestContext, ty: &str) -> Vec<CrudRecord> {
        let mut recs = self.engine.list(&ctx.sandbox, ty, &parent(ctx));
        recs.sort_by_key(|r| r.created);
        recs
    }

    fn register(&self, ctx: &RequestContext, body: &Value) -> Result<OpOutput, CloudError> {
        let key = target_key(ctx, body);
        let mut fields = body.clone();
        if let Some(o) = fields.as_object_mut() {
            o.remove("Tags");
        }
        let arn = if let Some(rec) = self.engine.get(&ctx.sandbox, TARGET, &key) {
            let mut b = rec.body.clone();
            for (k, v) in fields.as_object().into_iter().flatten() {
                if !v.is_null() {
                    b[k] = v.clone();
                }
            }
            let arn = str_of(&b, "ScalableTargetARN").to_string();
            self.engine.replace(&ctx.sandbox, rec, b)?;
            arn
        } else {
            for k in TARGET_KEYS {
                if str_of(body, k).is_empty() {
                    return Err(err("ValidationException", format!("{k} is required.")));
                }
            }
            if body.get("MinCapacity").is_none() || body.get("MaxCapacity").is_none() {
                return Err(err(
                    "ValidationException",
                    "MinCapacity and MaxCapacity are required when registering a new scalable target.",
                ));
            }
            let (account, region) = account_region(ctx);
            let id = self.host.ids.alnum(32).to_ascii_lowercase();
            let arn =
                format!("arn:aws:application-autoscaling:{region}:{account}:scalable-target/{id}");
            let ns = str_of(body, "ServiceNamespace");
            let mut b = fields;
            b["ScalableTargetARN"] = json!(arn);
            b["CreationTime"] = json!(self.now());
            if b.get("RoleARN").is_none() {
                b["RoleARN"] = json!(format!(
                    "arn:aws:iam::{account}:role/aws-service-role/{ns}.application-autoscaling.amazonaws.com/AWSServiceRoleForApplicationAutoScaling_{}",
                    service_role_suffix(ns, str_of(body, "ScalableDimension"))
                ));
            }
            if b.get("SuspendedState").is_none() {
                b["SuspendedState"] = json!({
                    "DynamicScalingInSuspended": false,
                    "DynamicScalingOutSuspended": false,
                    "ScheduledScalingSuspended": false,
                });
            }
            b["Tags"] = tag_map(&body["Tags"]);
            let t = CrudTarget {
                id: key.clone(),
                name: id,
                parent: parent(ctx),
            };
            self.engine.create(&ctx.sandbox, TARGET, &t, b)?;
            arn
        };
        Ok(OpOutput::json(json!({ "ScalableTargetARN": arn })))
    }

    fn target(&self, ctx: &RequestContext, body: &Value) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, TARGET, &target_key(ctx, body))
            .ok_or_else(|| {
                err(
                    "ObjectNotFoundException",
                    format!(
                        "No scalable target registered for service namespace: {}, resource ID: {}, scalable dimension: {}",
                        str_of(body, "ServiceNamespace"),
                        str_of(body, "ResourceId"),
                        str_of(body, "ScalableDimension")
                    ),
                )
            })
    }

    fn deregister(&self, ctx: &RequestContext, body: &Value) -> Result<OpOutput, CloudError> {
        let rec = self.target(ctx, body)?;
        let prefix = format!("{}#", rec.id);
        for ty in [POLICY, SCHEDULED] {
            for r in self.records(ctx, ty) {
                if r.id.starts_with(&prefix) {
                    self.engine.delete(&ctx.sandbox, ty, &r.id);
                }
            }
        }
        self.engine.delete(&ctx.sandbox, TARGET, &rec.id);
        Ok(OpOutput::json(json!({})))
    }

    fn describe_targets(&self, ctx: &RequestContext, body: &Value) -> OpOutput {
        let items = self
            .records(ctx, TARGET)
            .into_iter()
            .filter(|r| matches(&r.body, body, ("ResourceIds", "ResourceId")))
            .map(|r| {
                let mut b = r.body;
                if let Some(o) = b.as_object_mut() {
                    o.remove("Tags");
                }
                b
            })
            .collect();
        OpOutput::json(page(items, "ScalableTargets", body))
    }

    fn child_key(
        &self,
        ctx: &RequestContext,
        body: &Value,
        name_field: &str,
    ) -> Result<String, CloudError> {
        let target = self.target(ctx, body)?;
        Ok(format!("{}#{}", target.id, str_of(body, name_field)))
    }

    fn put_policy(&self, ctx: &RequestContext, body: &Value) -> Result<OpOutput, CloudError> {
        let key = self.child_key(ctx, body, "PolicyName")?;
        let (account, region) = account_region(ctx);
        let name = str_of(body, "PolicyName").to_string();
        let ns = str_of(body, "ServiceNamespace");
        let existing = self.engine.get(&ctx.sandbox, POLICY, &key);
        let arn = existing
            .as_ref()
            .map(|r| str_of(&r.body, "PolicyARN").to_string())
            .unwrap_or_else(|| {
                format!(
                    "arn:aws:autoscaling:{region}:{account}:scalingPolicy:{}:resource/{ns}/{}:policyName/{name}",
                    self.host.ids.uuid(),
                    str_of(body, "ResourceId")
                )
            });
        let mut b = body.clone();
        if b.get("PolicyType").is_none() {
            b["PolicyType"] = json!("StepScaling");
        }
        b["PolicyARN"] = json!(arn);
        b["Alarms"] = if b["PolicyType"] == "TargetTrackingScaling" {
            let base = format!("TargetTracking-{}", str_of(body, "ResourceId"));
            json!(["AlarmHigh", "AlarmLow"]
                .iter()
                .map(|s| {
                    let n = format!("{base}-{s}-{}", self.host.ids.uuid());
                    json!({
                        "AlarmName": n,
                        "AlarmARN": format!("arn:aws:cloudwatch:{region}:{account}:alarm:{n}"),
                    })
                })
                .collect::<Vec<_>>())
        } else {
            json!([])
        };
        match existing {
            Some(rec) => {
                b["CreationTime"] = rec.body["CreationTime"].clone();
                self.engine.replace(&ctx.sandbox, rec, b.clone())?;
            }
            None => {
                b["CreationTime"] = json!(self.now());
                let t = CrudTarget {
                    id: key,
                    name,
                    parent: parent(ctx),
                };
                self.engine.create(&ctx.sandbox, POLICY, &t, b.clone())?;
            }
        }
        Ok(OpOutput::json(
            json!({ "PolicyARN": arn, "Alarms": b["Alarms"] }),
        ))
    }

    fn put_scheduled(&self, ctx: &RequestContext, body: &Value) -> Result<OpOutput, CloudError> {
        let key = self.child_key(ctx, body, "ScheduledActionName")?;
        let (account, region) = account_region(ctx);
        let name = str_of(body, "ScheduledActionName").to_string();
        match self.engine.get(&ctx.sandbox, SCHEDULED, &key) {
            Some(rec) => {
                let mut b = rec.body.clone();
                for (k, v) in body.as_object().into_iter().flatten() {
                    b[k] = v.clone();
                }
                self.engine.replace(&ctx.sandbox, rec, b)?;
            }
            None => {
                let mut b = body.clone();
                b["ScheduledActionARN"] = json!(format!(
                    "arn:aws:autoscaling:{region}:{account}:scheduledAction:{}:resource/{}/{}:scheduledActionName/{name}",
                    self.host.ids.uuid(),
                    str_of(body, "ServiceNamespace"),
                    str_of(body, "ResourceId")
                ));
                b["CreationTime"] = json!(self.now());
                let t = CrudTarget {
                    id: key,
                    name,
                    parent: parent(ctx),
                };
                self.engine.create(&ctx.sandbox, SCHEDULED, &t, b)?;
            }
        }
        Ok(OpOutput::json(json!({})))
    }

    fn delete_child(
        &self,
        ctx: &RequestContext,
        ty: &str,
        body: &Value,
        name_field: &str,
    ) -> Result<OpOutput, CloudError> {
        let key = self.child_key(ctx, body, name_field)?;
        if self.engine.delete(&ctx.sandbox, ty, &key).is_none() {
            let what = if ty == POLICY {
                "scaling policy"
            } else {
                "scheduled action"
            };
            return Err(err(
                "ObjectNotFoundException",
                format!("No {what} found for name: {}", str_of(body, name_field)),
            ));
        }
        Ok(OpOutput::json(json!({})))
    }

    fn describe_children(
        &self,
        ctx: &RequestContext,
        ty: &str,
        body: &Value,
        filter: (&str, &str),
        field: &str,
    ) -> OpOutput {
        let items = self
            .records(ctx, ty)
            .into_iter()
            .filter(|r| matches(&r.body, body, filter))
            .map(|r| r.body)
            .collect();
        OpOutput::json(page(items, field, body))
    }

    fn by_arn(&self, ctx: &RequestContext, arn: &str) -> Result<CrudRecord, CloudError> {
        self.records(ctx, TARGET)
            .into_iter()
            .find(|r| r.body["ScalableTargetARN"] == arn)
            .ok_or_else(|| err("ResourceNotFoundException", format!("{arn} not found")))
    }

    fn tagging(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.by_arn(ctx, str_of(body, "ResourceARN"))?;
        if op == "ListTagsForResource" {
            return Ok(OpOutput::json(json!({ "Tags": rec.body["Tags"] })));
        }
        let mut b = rec.body.clone();
        let mut tags = b["Tags"].as_object().cloned().unwrap_or_default();
        if op == "TagResource" {
            for (k, v) in body["Tags"].as_object().into_iter().flatten() {
                tags.insert(k.clone(), v.clone());
            }
        } else {
            for k in body["TagKeys"].as_array().into_iter().flatten() {
                tags.remove(k.as_str().unwrap_or_default());
            }
        }
        b["Tags"] = Value::Object(tags);
        self.engine.replace(&ctx.sandbox, rec, b)?;
        Ok(OpOutput::json(json!({})))
    }
}

fn tag_map(v: &Value) -> Value {
    if v.is_object() {
        v.clone()
    } else {
        json!({})
    }
}

fn service_role_suffix(ns: &str, dimension: &str) -> &'static str {
    match (ns, dimension) {
        ("dynamodb", _) => "DynamoDBTable",
        ("ecs", _) => "ECSService",
        ("rds", _) => "RDSCluster",
        ("lambda", _) => "LambdaConcurrency",
        ("elasticache", _) => "ElastiCacheRG",
        ("sagemaker", _) => "SageMakerEndpoint",
        ("ec2", _) => "EC2SpotFleetRequest",
        _ => "CustomResource",
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for AppAutoScaling {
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
        let body = &input.body;
        match meta.name {
            "RegisterScalableTarget" => self.register(ctx, body),
            "DeregisterScalableTarget" => self.deregister(ctx, body),
            "DescribeScalableTargets" => Ok(self.describe_targets(ctx, body)),
            "PutScalingPolicy" => self.put_policy(ctx, body),
            "DeleteScalingPolicy" => self.delete_child(ctx, POLICY, body, "PolicyName"),
            "DescribeScalingPolicies" => Ok(self.describe_children(
                ctx,
                POLICY,
                body,
                ("PolicyNames", "PolicyName"),
                "ScalingPolicies",
            )),
            "PutScheduledAction" => self.put_scheduled(ctx, body),
            "DeleteScheduledAction" => {
                self.delete_child(ctx, SCHEDULED, body, "ScheduledActionName")
            }
            "DescribeScheduledActions" => Ok(self.describe_children(
                ctx,
                SCHEDULED,
                body,
                ("ScheduledActionNames", "ScheduledActionName"),
                "ScheduledActions",
            )),
            "DescribeScalingActivities" => Ok(OpOutput::json(json!({ "ScalingActivities": [] }))),
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                self.tagging(ctx, meta.name, body)
            }
            other => Err(CloudError::not_implemented(
                "application-autoscaling",
                other,
            )),
        }
    }
}
