#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extra;

use mcle_cloud_aws::shaper::filter_list;
use mcle_cloud_aws::{query, xml};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::{CrudResult, CrudTarget};
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, CrudShaper, CrudVerb, Host, OpId, OpInput, OpMeta,
    OpOutput, RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const ARN_FIELDS: [(&str, &str); 4] = [
    ("load_balancer", "LoadBalancerArn"),
    ("target_group", "TargetGroupArn"),
    ("listener", "ListenerArn"),
    ("rule", "RuleArn"),
];

pub struct Elbv2 {
    generic: GenericCrudFacade,
    shaper: Arc<dyn CrudShaper>,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Elbv2 {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper.clone(),
        ),
        shaper,
        host: host.clone(),
    })
}

fn parent(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, region } => format!("{account}/{region}"),
        _ => "000000000000/us-east-1".into(),
    }
}

impl Elbv2 {
    /// Every listener owns a default rule built from its default actions.
    fn add_default_rule(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let rules = engine.list(&ctx.sandbox, "rule", &parent(ctx));
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        for l in engine.list(&ctx.sandbox, "listener", &parent(ctx)) {
            let arn = l.body["ListenerArn"].clone();
            if rules.iter().any(|r| r.body["_ListenerArn"] == arn) {
                continue;
            }
            let name = self.host.ids.alnum(16).to_ascii_lowercase();
            let rule_arn = format!(
                "arn:aws:elasticloadbalancing:{region}:{account}:listener-rule/app/mcle/{name}"
            );
            let target = CrudTarget {
                id: format!("{}/{name}", parent(ctx)),
                name,
                parent: parent(ctx),
            };
            let body = json!({"RuleArn": rule_arn, "Priority": "default", "Conditions": [],
                "Actions": l.body["DefaultActions"], "IsDefault": true, "Tags": [],
                "_ListenerArn": arn});
            engine.create(&ctx.sandbox, "rule", &target, body)?;
        }
        Ok(())
    }

    fn drop_rules(&self, ctx: &RequestContext, listener: &Value) {
        let engine = self.generic.engine();
        for r in engine.list(&ctx.sandbox, "rule", &parent(ctx)) {
            if &r.body["_ListenerArn"] == listener {
                engine.delete(&ctx.sandbox, "rule", &r.id);
            }
        }
    }

    fn by_arn(&self, ctx: &RequestContext, arn: &str) -> Option<CrudRecord> {
        ARN_FIELDS.iter().find_map(|(ty, field)| {
            self.generic
                .engine()
                .list(&ctx.sandbox, ty, &parent(ctx))
                .into_iter()
                .find(|r| r.body[*field] == arn)
        })
    }

    fn render(&self, ctx: &RequestContext, value: &Value) -> OpOutput {
        let res = gen::CRUD_RESOURCES.first();
        let hint = |k: &str| res.and_then(|r| r.hint(k));
        let style = xml::Style {
            default_item: "member",
            hint: &hint,
            rename: xml::same,
            wire: false,
        };
        query::render_with(
            &ctx.op,
            hint("xml.ns").unwrap_or(""),
            &ctx.request_id,
            value,
            &style,
        )
    }

    /// `RegisterTargets`, `DeregisterTargets` and `DescribeTargetHealth`. Targets are kept on
    /// the target group and always report healthy.
    fn targets(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let tg = input.body["TargetGroupArn"].as_str().unwrap_or_default();
        let rec = self
            .by_arn(ctx, tg)
            .filter(|r| r.resource_type == "target_group")
            .ok_or_else(|| {
                CloudError::not_found("One or more target groups not found")
                    .with_code("TargetGroupNotFound")
            })?;
        let given: Vec<Value> = input.body["Targets"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let lambda = rec.body["TargetType"] == "lambda";
        if lambda && op == "RegisterTargets" && given.len() != 1 {
            return Err(CloudError::invalid(
                "You can register only one Lambda function as a target of a target group",
            )
            .with_code("ValidationError"));
        }
        let mut targets: Vec<Value> = rec.body["_Targets"].as_array().cloned().unwrap_or_default();
        let same = |a: &Value, b: &Value| {
            a["Id"] == b["Id"] && (a["Port"] == b["Port"] || b["Port"].is_null())
        };
        match op {
            "RegisterTargets" => {
                for t in given {
                    let mut t = t.clone();
                    if t["Port"].is_null() && !lambda {
                        t["Port"] = rec.body["Port"].clone();
                    }
                    if lambda {
                        targets.clear();
                    }
                    targets.retain(|x| !same(x, &t));
                    targets.push(t);
                }
            }
            "DeregisterTargets" => targets.retain(|x| !given.iter().any(|t| same(x, t))),
            _ => {
                let shown: Vec<&Value> = if given.is_empty() {
                    targets.iter().collect()
                } else {
                    targets
                        .iter()
                        .filter(|x| given.iter().any(|t| same(x, t)))
                        .collect()
                };
                let health: Vec<Value> = shown
                    .into_iter()
                    .map(|t| {
                        json!({
                            "Target": t,
                            "HealthCheckPort": if lambda { Value::Null } else { json!(t["Port"].to_string()) },
                            "TargetHealth": {"State": "healthy"},
                        })
                    })
                    .collect();
                return Ok(self.render(ctx, &json!({ "TargetHealthDescriptions": health })));
            }
        }
        let mut body = rec.body.clone();
        body["_Targets"] = json!(targets);
        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
        Ok(self.render(ctx, &json!({})))
    }

    fn tags(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let arns: Vec<String> = match input.body.get("ResourceArns") {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => vec![],
        };
        let mut descriptions = Vec::new();
        for arn in arns {
            if arn.contains(":truststore/") {
                descriptions.push(self.trust_tags(ctx, op, &arn, input)?);
                continue;
            }
            let rec = self.by_arn(ctx, &arn).ok_or_else(|| {
                CloudError::not_found(format!("{arn} not found")).with_code("LoadBalancerNotFound")
            })?;
            let mut tags: Vec<Value> = rec.body["Tags"].as_array().cloned().unwrap_or_default();
            match op {
                "AddTags" => {
                    for t in input.body["Tags"].as_array().cloned().unwrap_or_default() {
                        tags.retain(|x| x["Key"] != t["Key"]);
                        tags.push(t);
                    }
                }
                "RemoveTags" => {
                    let keys = input.body["TagKeys"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    tags.retain(|x| !keys.contains(&x["Key"]));
                }
                _ => {}
            }
            if op != "DescribeTags" {
                let mut body = rec.body.clone();
                body["Tags"] = json!(tags);
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
            }
            descriptions.push(json!({"ResourceArn": arn, "Tags": tags}));
        }
        let res = gen::CRUD_RESOURCES.first();
        let hint = |k: &str| res.and_then(|r| r.hint(k));
        let style = xml::Style {
            default_item: "member",
            hint: &hint,
            rename: xml::same,
            wire: false,
        };
        let value = if op == "DescribeTags" {
            json!({ "TagDescriptions": descriptions })
        } else {
            json!({})
        };
        Ok(query::render_with(
            &ctx.op,
            hint("xml.ns").unwrap_or(""),
            &ctx.request_id,
            &value,
            &style,
        ))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait::async_trait]
impl ServiceFacade for Elbv2 {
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
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        // Reads the certificates from S3, so it takes its turn after that.
        if meta.name.contains("TrustStore") {
            return self.trust(ctx, meta.name, &input.body).await;
        }
        let _turn = turn();
        if let Some(done) = self.extra(ctx, meta.name, &input) {
            return done;
        }
        let Some(binding) = meta.crud else {
            if matches!(
                meta.name,
                "RegisterTargets" | "DeregisterTargets" | "DescribeTargetHealth"
            ) {
                return self.targets(ctx, meta.name, &input);
            }
            return self.tags(ctx, meta.name, &input);
        };
        let res = gen::CRUD_RESOURCES
            .iter()
            .find(|r| r.type_name == binding.resource)
            .ok_or_else(|| CloudError::internal("undeclared resource"))?;
        if binding.verb == CrudVerb::List {
            let recs = self
                .generic
                .engine()
                .list(&ctx.sandbox, binding.resource, &parent(ctx));
            let fields = input.body.as_object().cloned().unwrap_or_default();
            // Scoping by parent alone is not a lookup of named resources: no matches is empty.
            let named = match meta.name {
                "DescribeListeners" => "ListenerArns",
                "DescribeRules" => "RuleArns",
                _ => "",
            };
            let lookup = named.is_empty() || fields.get(named).is_some_and(|v| !v.is_null());
            let recs = match filter_list(res, meta.name, &fields, recs) {
                Err(_) if !lookup => {
                    let (field, kind, code) = match meta.name {
                        "DescribeListeners" => {
                            ("LoadBalancerArn", "load_balancer", "LoadBalancerNotFound")
                        }
                        _ => ("ListenerArn", "listener", "ListenerNotFound"),
                    };
                    let parent_arn = fields
                        .get(field)
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !self
                        .by_arn(ctx, parent_arn)
                        .is_some_and(|r| r.resource_type == kind)
                    {
                        return Err(CloudError::not_found(format!("{parent_arn} not found"))
                            .with_code(code));
                    }
                    Vec::new()
                }
                other => other?,
            };
            return self
                .shaper
                .render(ctx, res, CrudVerb::List, CrudResult::Many(&recs));
        }
        if meta.name == "CreateLoadBalancer" {
            // VPC and zones come from the EC2 subnets.
            let subnets: Vec<String> = input.body["Subnets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            let mut zones = Vec::new();
            let mut vpc = Value::Null;
            for s in &subnets {
                if let Some(rec) = self.generic.engine().get(
                    &ctx.sandbox,
                    "subnet",
                    &format!("{}/{s}", parent(ctx)),
                ) {
                    vpc = rec.body["VpcId"].clone();
                    zones.push(json!({"ZoneName": rec.body["AvailabilityZone"], "SubnetId": s, "LoadBalancerAddresses": []}));
                }
            }
            if let Some(o) = input.body.as_object_mut() {
                o.insert("VpcId".into(), vpc);
                o.insert("AvailabilityZones".into(), json!(zones));
            }
        }
        if meta.name == "DeleteRule" {
            let is_default = input.body["RuleArn"]
                .as_str()
                .and_then(|a| self.by_arn(ctx, a))
                .is_some_and(|r| r.body["IsDefault"] == true);
            if is_default {
                return Err(CloudError::invalid("Default rule cannot be deleted")
                    .with_code("OperationNotPermitted"));
            }
        }
        if meta.name == "CreateRule" {
            let listener = input.body["ListenerArn"].as_str().unwrap_or_default();
            let known = self
                .by_arn(ctx, listener)
                .is_some_and(|r| r.resource_type == "listener");
            if !known {
                return Err(CloudError::not_found("One or more listeners not found")
                    .with_code("ListenerNotFound"));
            }
        }
        if meta.name == "CreateListener" || meta.name == "CreateTargetGroup" {
            if let (Some(lb), Some(o)) = (
                input.body.get("LoadBalancerArn").cloned(),
                input.body.as_object_mut(),
            ) {
                o.insert("LoadBalancerArn".into(), lb);
            }
        }
        let out = self.generic.serve_now(ctx, meta, input.clone())?;
        if meta.name == "DeleteListener" {
            self.drop_rules(ctx, &input.body["ListenerArn"]);
        }
        if meta.name == "CreateListener" {
            self.add_default_rule(ctx)?;
        }
        // A listener forwarding to target groups attaches them to its load balancer.
        if meta.name == "CreateListener" {
            let lb = input.body["LoadBalancerArn"].clone();
            let actions = input.body["DefaultActions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for a in actions {
                if let Some(tg) = a["TargetGroupArn"].as_str() {
                    if let Some(rec) = self.by_arn(ctx, tg) {
                        let mut body = rec.body.clone();
                        let mut lbs = body["LoadBalancerArns"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        if !lbs.contains(&lb) {
                            lbs.push(lb.clone());
                        }
                        body["LoadBalancerArns"] = json!(lbs);
                        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                    }
                }
            }
        }
        Ok(out)
    }
}
