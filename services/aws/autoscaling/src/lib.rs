#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::query;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const NS: &str = "http://autoscaling.amazonaws.com/doc/2011-01-01/";
const GROUP: &str = "autoscaling-group";
const POLICY: &str = "autoscaling-policy";
const HOOK: &str = "autoscaling-lifecycle-hook";
const SCHEDULED: &str = "autoscaling-scheduled-action";
const NOTIFICATION: &str = "autoscaling-notification";
const ACTIVITY: &str = "autoscaling-scaling-activity";
/// EC2's launch template records, read to report both id and name of a group's template.
const LAUNCH_TEMPLATE: &str = "launch_template";

/// Auto Scaling groups with synthetic in-service instances that track the desired capacity,
/// so capacity waiters complete; plus policies, lifecycle hooks, scheduled actions,
/// notifications, tags and target group attachments.
pub struct AutoScaling {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(AutoScaling {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

const MAX_INSTANCES: i64 = 1000;

fn validation(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg)
        .with_code("ValidationError")
        .with_status(400)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn int_of(v: &Value, k: &str) -> Option<i64> {
    match v.get(k)? {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

fn list(v: &Value, k: &str) -> Vec<Value> {
    match v.get(k) {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::Null) | None => vec![],
        Some(other) => vec![other.clone()],
    }
}

fn names(v: &Value, k: &str) -> Vec<String> {
    list(v, k)
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

fn account_region(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn parent(ctx: &RequestContext) -> String {
    let (a, r) = account_region(ctx);
    format!("{a}/{r}")
}

fn group_missing(name: &str) -> CloudError {
    validation(format!(
        "AutoScalingGroup name not found - AutoScalingGroup {name} not found"
    ))
}

/// Request members that are stored as given on the group.
const GROUP_FIELDS: [&str; 22] = [
    "LaunchConfigurationName",
    "MixedInstancesPolicy",
    "MinSize",
    "MaxSize",
    "DesiredCapacity",
    "DefaultCooldown",
    "HealthCheckType",
    "HealthCheckGracePeriod",
    "PlacementGroup",
    "VPCZoneIdentifier",
    "TerminationPolicies",
    "NewInstancesProtectedFromScaleIn",
    "ServiceLinkedRoleARN",
    "MaxInstanceLifetime",
    "CapacityRebalance",
    "Context",
    "DesiredCapacityType",
    "DefaultInstanceWarmup",
    "InstanceMaintenancePolicy",
    "AvailabilityZoneDistribution",
    "AvailabilityZoneImpairmentPolicy",
    "CapacityReservationSpecification",
];

impl AutoScaling {
    fn now(&self) -> String {
        self.host
            .clock
            .now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    }

    fn key(ctx: &RequestContext, name: &str) -> String {
        format!("{}/{name}", parent(ctx))
    }

    fn group(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, GROUP, &Self::key(ctx, name))
            .ok_or_else(|| group_missing(name))
    }

    fn put(
        &self,
        ctx: &RequestContext,
        ty: &str,
        key: String,
        name: &str,
        body: Value,
    ) -> Result<(), CloudError> {
        match self.engine.get(&ctx.sandbox, ty, &key) {
            Some(rec) => {
                self.engine.replace(&ctx.sandbox, rec, body)?;
            }
            None => {
                let t = CrudTarget {
                    id: key,
                    name: name.to_string(),
                    parent: parent(ctx),
                };
                self.engine.create(&ctx.sandbox, ty, &t, body)?;
            }
        }
        Ok(())
    }

    fn children(&self, ctx: &RequestContext, ty: &str, group: &str) -> Vec<CrudRecord> {
        let mut recs: Vec<CrudRecord> = self
            .engine
            .list(&ctx.sandbox, ty, &parent(ctx))
            .into_iter()
            .filter(|r| r.body["AutoScalingGroupName"] == group)
            .collect();
        recs.sort_by_key(|r| r.created);
        recs
    }

    /// The template reference with both id and name, as Auto Scaling reports it.
    fn template_ref(&self, ctx: &RequestContext, spec: &Value) -> Value {
        let mut out = spec.clone();
        let records = self
            .engine
            .list(&ctx.sandbox, LAUNCH_TEMPLATE, &parent(ctx));
        let found = records.iter().find(|r| {
            r.body["LaunchTemplateId"] == spec["LaunchTemplateId"]
                || r.body["LaunchTemplateName"] == spec["LaunchTemplateName"]
        });
        if let Some(r) = found {
            out["LaunchTemplateId"] = r.body["LaunchTemplateId"].clone();
            out["LaunchTemplateName"] = r.body["LaunchTemplateName"].clone();
        }
        if out.get("Version").is_none_or(Value::is_null) {
            out["Version"] = json!("$Default");
        }
        out
    }

    fn zones(ctx: &RequestContext, body: &Value) -> Vec<Value> {
        let given = list(body, "AvailabilityZones");
        if !given.is_empty() {
            return given;
        }
        let (_, region) = account_region(ctx);
        let subnets = str_of(body, "VPCZoneIdentifier")
            .split(',')
            .filter(|s| !s.is_empty())
            .count()
            .max(1);
        ["a", "b", "c", "d", "e", "f"]
            .iter()
            .take(subnets)
            .map(|z| json!(format!("{region}{z}")))
            .collect()
    }

    /// Resizes the synthetic instance list to the desired capacity.
    fn reconcile(&self, body: &mut Value) {
        let desired = int_of(body, "DesiredCapacity").unwrap_or(0).max(0) as usize;
        let mut instances = list(body, "Instances");
        instances.truncate(desired);
        let zones = list(body, "AvailabilityZones");
        let template = body.get("LaunchTemplate").cloned();
        let protected = str_of(body, "NewInstancesProtectedFromScaleIn") == "true"
            || body["NewInstancesProtectedFromScaleIn"] == true;
        while instances.len() < desired {
            let n = instances.len();
            let mut i = json!({
                "InstanceId": format!("i-{}", self.host.ids.alnum(17).to_ascii_lowercase()),
                "InstanceType": "t3.micro",
                "AvailabilityZone": zones.get(n % zones.len().max(1)).cloned().unwrap_or(json!("us-east-1a")),
                "LifecycleState": "InService",
                "HealthStatus": "Healthy",
                "ProtectedFromScaleIn": protected,
            });
            if let Some(t) = &template {
                i["LaunchTemplate"] = t.clone();
            }
            if let Some(lc) = body.get("LaunchConfigurationName") {
                i["LaunchConfigurationName"] = lc.clone();
            }
            instances.push(i);
        }
        body["Instances"] = json!(instances);
    }

    /// Records a scaling activity when a group's instance count changes.
    fn record_activity(&self, ctx: &RequestContext, group: &Value, before: usize, cause: &str) {
        let after = list(group, "Instances").len();
        if before == after {
            return;
        }
        let name = str_of(group, "AutoScalingGroupName");
        let id = self.host.ids.uuid().to_string();
        let now = self.now();
        let (verb, detail) = if after > before {
            (
                "Launching",
                format!("{} new EC2 instance(s)", after - before),
            )
        } else {
            ("Terminating", format!("{} EC2 instance(s)", before - after))
        };
        let body = json!({
            "ActivityId": id,
            "AutoScalingGroupName": name,
            "AutoScalingGroupARN": group["AutoScalingGroupARN"],
            "Description": format!("{verb} {detail}"),
            "Cause": cause,
            "StartTime": now,
            "EndTime": now,
            "StatusCode": "Successful",
            "Progress": 100,
            "Details": "{}",
        });
        let t = CrudTarget {
            id: format!("{}#{id}", Self::key(ctx, name)),
            name: id,
            parent: parent(ctx),
        };
        let _ = self.engine.create(&ctx.sandbox, ACTIVITY, &t, body);
    }

    fn describe_activities(&self, ctx: &RequestContext, b: &Value) -> Value {
        let group = str_of(b, "AutoScalingGroupName");
        let ids = names(b, "ActivityIds");
        let include_deleted =
            b["IncludeDeletedGroups"] == true || b["IncludeDeletedGroups"] == "true";
        let live: std::collections::HashSet<String> = self
            .engine
            .list(&ctx.sandbox, GROUP, &parent(ctx))
            .iter()
            .filter_map(|g| g.body["AutoScalingGroupARN"].as_str().map(String::from))
            .collect();
        let mut recs = self.engine.list(&ctx.sandbox, ACTIVITY, &parent(ctx));
        recs.sort_by_key(|r| std::cmp::Reverse(r.created));
        let acts: Vec<Value> = recs
            .into_iter()
            .filter(|r| group.is_empty() || r.body["AutoScalingGroupName"] == group)
            .filter(|r| ids.is_empty() || ids.iter().any(|i| r.body["ActivityId"] == i.as_str()))
            .filter(|r| {
                include_deleted
                    || r.body["AutoScalingGroupARN"]
                        .as_str()
                        .is_some_and(|a| live.contains(a))
            })
            .map(|r| r.body)
            .collect();
        let max = int_of(b, "MaxRecords").filter(|n| *n > 0).unwrap_or(100) as usize;
        let start = b
            .get("NextToken")
            .and_then(Value::as_str)
            .and_then(|t| t.parse::<usize>().ok())
            .unwrap_or(0)
            .min(acts.len());
        let end = (start + max).min(acts.len());
        let mut out = json!({ "Activities": acts[start..end] });
        if end < acts.len() {
            out["NextToken"] = json!(end.to_string());
        }
        out
    }

    fn apply_fields(&self, ctx: &RequestContext, body: &mut Value, input: &Value) {
        for k in GROUP_FIELDS {
            if let Some(v) = input.get(k).filter(|v| !v.is_null()) {
                body[k] = v.clone();
            }
        }
        if let Some(t) = input.get("LaunchTemplate").filter(|v| v.is_object()) {
            body["LaunchTemplate"] = self.template_ref(ctx, t);
            if let Some(o) = body.as_object_mut() {
                o.remove("LaunchConfigurationName");
                o.remove("MixedInstancesPolicy");
            }
        }
        if input.get("AvailabilityZones").is_some() || input.get("VPCZoneIdentifier").is_some() {
            body["AvailabilityZones"] = json!(Self::zones(ctx, body));
        }
        if let (Some(min), Some(desired)) =
            (int_of(body, "MinSize"), int_of(body, "DesiredCapacity"))
        {
            if desired < min {
                body["DesiredCapacity"] = json!(min);
            }
        }
        if let (Some(max), Some(desired)) =
            (int_of(body, "MaxSize"), int_of(body, "DesiredCapacity"))
        {
            if desired > max {
                body["DesiredCapacity"] = json!(max);
            }
        }
    }

    fn tag(name: &str, t: &Value) -> Value {
        json!({
            "ResourceId": name,
            "ResourceType": "auto-scaling-group",
            "Key": t["Key"],
            "Value": t.get("Value").cloned().unwrap_or(json!("")),
            "PropagateAtLaunch": t.get("PropagateAtLaunch").cloned().unwrap_or(json!(false)),
        })
    }

    fn create_group(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "AutoScalingGroupName");
        if name.is_empty() {
            return Err(validation("AutoScalingGroupName is required"));
        }
        if self
            .engine
            .get(&ctx.sandbox, GROUP, &Self::key(ctx, name))
            .is_some()
        {
            return Err(CloudError::new(ErrorKind::AlreadyExists, format!("AutoScalingGroup by this name already exists - A group with the name {name} already exists"))
                .with_code("AlreadyExists")
                .with_status(400));
        }
        if b.get("LaunchTemplate").is_none()
            && b.get("LaunchConfigurationName").is_none()
            && b.get("MixedInstancesPolicy").is_none()
            && b.get("InstanceId").is_none()
        {
            return Err(validation("Valid requests must contain either LaunchTemplate, LaunchConfigurationName, InstanceId or MixedInstancesPolicy parameter."));
        }
        let (account, region) = account_region(ctx);
        let mut body = json!({
            "AutoScalingGroupName": name,
            "AutoScalingGroupARN": format!("arn:aws:autoscaling:{region}:{account}:autoScalingGroup:{}:autoScalingGroupName/{name}", self.host.ids.uuid()),
            "DefaultCooldown": 300,
            "HealthCheckType": "EC2",
            "HealthCheckGracePeriod": 300,
            "CreatedTime": self.now(),
            "TerminationPolicies": ["Default"],
            "NewInstancesProtectedFromScaleIn": false,
            "ServiceLinkedRoleARN": format!("arn:aws:iam::{account}:role/aws-service-role/autoscaling.amazonaws.com/AWSServiceRoleForAutoScaling"),
            "CapacityRebalance": false,
            "LoadBalancerNames": list(b, "LoadBalancerNames"),
            "TargetGroupARNs": list(b, "TargetGroupARNs"),
            "TrafficSources": list(b, "TrafficSources"),
            "SuspendedProcesses": [],
            "EnabledMetrics": [],
            "VPCZoneIdentifier": "",
        });
        self.apply_fields(ctx, &mut body, b);
        if body.get("DesiredCapacity").is_none() {
            body["DesiredCapacity"] = body["MinSize"].clone();
        }
        if body.get("AvailabilityZones").is_none() {
            body["AvailabilityZones"] = json!(Self::zones(ctx, &body));
        }
        body["Tags"] = json!(list(b, "Tags")
            .iter()
            .map(|t| Self::tag(name, t))
            .collect::<Vec<_>>());
        self.reconcile(&mut body);
        for h in list(b, "LifecycleHookSpecificationList") {
            let mut hook = h.clone();
            hook["AutoScalingGroupName"] = json!(name);
            self.put_hook(ctx, &hook)?;
        }
        let t = CrudTarget {
            id: Self::key(ctx, name),
            name: name.to_string(),
            parent: parent(ctx),
        };
        self.engine.create(&ctx.sandbox, GROUP, &t, body.clone())?;
        self.record_activity(ctx, &body, 0, "At creation the group set desired capacity.");
        Ok(json!({}))
    }

    fn update_group(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
        let mut body = rec.body.clone();
        let before = list(&body, "Instances").len();
        self.apply_fields(ctx, &mut body, b);
        self.reconcile(&mut body);
        self.engine.replace(&ctx.sandbox, rec, body.clone())?;
        self.record_activity(
            ctx,
            &body,
            before,
            "An update to the group changed its desired capacity.",
        );
        Ok(json!({}))
    }

    fn delete_group(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "AutoScalingGroupName");
        let rec = self.group(ctx, name)?;
        let force = b["ForceDelete"] == "true" || b["ForceDelete"] == true;
        if !force && !list(&rec.body, "Instances").is_empty() {
            return Err(CloudError::new(ErrorKind::Conflict, "You cannot delete an AutoScalingGroup while there are instances still in the group.")
                .with_code("ResourceInUse")
                .with_status(400));
        }
        for ty in [POLICY, HOOK, SCHEDULED, NOTIFICATION] {
            for r in self.children(ctx, ty, name) {
                self.engine.delete(&ctx.sandbox, ty, &r.id);
            }
        }
        self.engine.delete(&ctx.sandbox, GROUP, &rec.id);
        Ok(json!({}))
    }

    fn describe_groups(&self, ctx: &RequestContext, b: &Value) -> Value {
        let wanted = names(b, "AutoScalingGroupNames");
        let filters = list(b, "Filters");
        let mut recs = self.engine.list(&ctx.sandbox, GROUP, &parent(ctx));
        recs.sort_by_key(|r| r.created);
        let groups: Vec<Value> = recs
            .into_iter()
            .filter(|r| wanted.is_empty() || wanted.contains(&r.name))
            .filter(|r| {
                filters.iter().all(|f| {
                    let values = names(f, "Values");
                    let tags = list(&r.body, "Tags");
                    match str_of(f, "Name") {
                        "tag-key" => tags
                            .iter()
                            .any(|t| values.iter().any(|v| t["Key"] == v.as_str())),
                        "tag-value" => tags
                            .iter()
                            .any(|t| values.iter().any(|v| t["Value"] == v.as_str())),
                        n if n.starts_with("tag:") => tags.iter().any(|t| {
                            t["Key"] == n[4..] && values.iter().any(|v| t["Value"] == v.as_str())
                        }),
                        _ => true,
                    }
                })
            })
            .map(|r| r.body)
            .collect();
        json!({ "AutoScalingGroups": groups })
    }

    fn tags(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        for t in list(b, "Tags") {
            let rec = self.group(ctx, str_of(&t, "ResourceId"))?;
            let mut body = rec.body.clone();
            let mut tags = list(&body, "Tags");
            tags.retain(|x| x["Key"] != t["Key"]);
            if op == "CreateOrUpdateTags" {
                tags.push(Self::tag(&rec.name, &t));
            }
            body["Tags"] = json!(tags);
            self.engine.replace(&ctx.sandbox, rec, body)?;
        }
        Ok(json!({}))
    }

    fn describe_tags(&self, ctx: &RequestContext, b: &Value) -> Value {
        let filters = list(b, "Filters");
        let mut out = Vec::new();
        let mut recs = self.engine.list(&ctx.sandbox, GROUP, &parent(ctx));
        recs.sort_by_key(|r| r.created);
        for r in recs {
            for t in list(&r.body, "Tags") {
                let keep = filters.iter().all(|f| {
                    let values = names(f, "Values");
                    let field = match str_of(f, "Name") {
                        "auto-scaling-group" => "ResourceId",
                        "key" => "Key",
                        "value" => "Value",
                        "propagate-at-launch" => "PropagateAtLaunch",
                        _ => return true,
                    };
                    let actual = match &t[field] {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    values.contains(&actual)
                });
                if keep {
                    out.push(t);
                }
            }
        }
        json!({ "Tags": out })
    }

    fn attachments(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let rec = self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
        let (field, input) = if op.contains("TrafficSource") {
            ("TrafficSources", "TrafficSources")
        } else if op.contains("TargetGroups") {
            ("TargetGroupARNs", "TargetGroupARNs")
        } else {
            ("LoadBalancerNames", "LoadBalancerNames")
        };
        if op.starts_with("Describe") {
            let items = list(&rec.body, field);
            return Ok(match field {
                "TargetGroupARNs" => {
                    json!({ "LoadBalancerTargetGroups": items.iter().map(|a| json!({"LoadBalancerTargetGroupARN": a, "State": "InService"})).collect::<Vec<_>>() })
                }
                "TrafficSources" => {
                    json!({ "TrafficSources": items.iter().map(|s| { let mut s = s.clone(); s["State"] = json!("InService"); s }).collect::<Vec<_>>() })
                }
                _ => {
                    json!({ "LoadBalancers": items.iter().map(|n| json!({"LoadBalancerName": n, "State": "InService"})).collect::<Vec<_>>() })
                }
            });
        }
        let mut body = rec.body.clone();
        let mut current = list(&body, field);
        for item in list(b, input) {
            current.retain(|c| *c != item);
            if op.starts_with("Attach") {
                current.push(item);
            }
        }
        body[field] = json!(current);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    fn put_hook(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let group = str_of(b, "AutoScalingGroupName");
        let name = str_of(b, "LifecycleHookName");
        let key = format!("{}#{name}", Self::key(ctx, group));
        let mut hook = self
            .engine
            .get(&ctx.sandbox, HOOK, &key)
            .map(|r| r.body)
            .unwrap_or_else(|| json!({"HeartbeatTimeout": 3600, "DefaultResult": "ABANDON", "GlobalTimeout": 172800}));
        if let (Some(h), Some(input)) = (hook.as_object_mut(), b.as_object()) {
            for (k, v) in input {
                h.insert(k.clone(), v.clone());
            }
        }
        self.put(ctx, HOOK, key, name, hook)?;
        Ok(json!({}))
    }

    fn put_policy(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let group = str_of(b, "AutoScalingGroupName");
        self.group(ctx, group)?;
        let name = str_of(b, "PolicyName");
        let key = format!("{}#{name}", Self::key(ctx, group));
        let (account, region) = account_region(ctx);
        let existing = self.engine.get(&ctx.sandbox, POLICY, &key);
        let arn = existing.as_ref().map_or_else(
            || format!("arn:aws:autoscaling:{region}:{account}:scalingPolicy:{}:autoScalingGroupName/{group}:policyName/{name}", self.host.ids.uuid()),
            |r| str_of(&r.body, "PolicyARN").to_string(),
        );
        let mut policy = b.clone();
        if policy.get("PolicyType").is_none() {
            policy["PolicyType"] = json!("SimpleScaling");
        }
        policy["PolicyARN"] = json!(arn);
        policy["Enabled"] = policy.get("Enabled").cloned().unwrap_or(json!(true));
        let alarms: Vec<Value> = if policy["PolicyType"] == "TargetTrackingScaling" {
            ["AlarmHigh", "AlarmLow"]
                .iter()
                .map(|s| {
                    let n = format!("TargetTracking-{group}-{s}-{}", self.host.ids.uuid());
                    json!({"AlarmName": n, "AlarmARN": format!("arn:aws:cloudwatch:{region}:{account}:alarm:{n}")})
                })
                .collect()
        } else {
            vec![]
        };
        policy["Alarms"] = json!(alarms);
        self.put(ctx, POLICY, key, name, policy)?;
        Ok(json!({ "PolicyARN": arn, "Alarms": alarms }))
    }

    fn put_scheduled(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let group = str_of(b, "AutoScalingGroupName");
        self.group(ctx, group)?;
        let name = str_of(b, "ScheduledActionName");
        let key = format!("{}#{name}", Self::key(ctx, group));
        let (account, region) = account_region(ctx);
        let mut action = b.clone();
        action["ScheduledActionARN"] = json!(format!(
            "arn:aws:autoscaling:{region}:{account}:scheduledUpdateGroupAction:{}:autoScalingGroupName/{group}:scheduledActionName/{name}",
            self.host.ids.uuid()
        ));
        if action.get("StartTime").is_none() {
            action["StartTime"] = json!(self.now());
        }
        if action.get("Time").is_none() {
            action["Time"] = action["StartTime"].clone();
        }
        self.put(ctx, SCHEDULED, key, name, action)?;
        Ok(json!({}))
    }

    fn delete_child(
        &self,
        ctx: &RequestContext,
        ty: &str,
        b: &Value,
        field: &str,
    ) -> Result<Value, CloudError> {
        let group = str_of(b, "AutoScalingGroupName");
        let name = str_of(b, field);
        let key = format!("{}#{name}", Self::key(ctx, group));
        if self.engine.delete(&ctx.sandbox, ty, &key).is_none() {
            return Err(validation(format!(
                "{field} {name} not found for group {group}"
            )));
        }
        Ok(json!({}))
    }

    fn describe_children(
        &self,
        ctx: &RequestContext,
        ty: &str,
        b: &Value,
        names_field: &str,
        name_field: &str,
    ) -> Vec<Value> {
        let group = str_of(b, "AutoScalingGroupName");
        let wanted = names(b, names_field);
        let mut recs = self.engine.list(&ctx.sandbox, ty, &parent(ctx));
        recs.sort_by_key(|r| r.created);
        recs.into_iter()
            .filter(|r| group.is_empty() || r.body["AutoScalingGroupName"] == group)
            .filter(|r| {
                wanted.is_empty() || wanted.iter().any(|w| r.body[name_field] == w.as_str())
            })
            .map(|r| r.body)
            .collect()
    }

    fn set_capacity(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
        let desired = int_of(b, "DesiredCapacity").unwrap_or(0);
        let (min, max) = (
            int_of(&rec.body, "MinSize").unwrap_or(0),
            int_of(&rec.body, "MaxSize").unwrap_or(0),
        );
        if desired < min || desired > max {
            return Err(validation(format!("New SetDesiredCapacity value {desired} is outside of the group's min size {min} and max size {max}.")));
        }
        let mut body = rec.body.clone();
        let before = list(&body, "Instances").len();
        body["DesiredCapacity"] = json!(desired);
        self.reconcile(&mut body);
        self.engine.replace(&ctx.sandbox, rec, body.clone())?;
        self.record_activity(
            ctx,
            &body,
            before,
            "A user request explicitly set group desired capacity.",
        );
        Ok(json!({}))
    }

    fn processes(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let rec = self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
        let mut body = rec.body.clone();
        let (field, item_key, input) = if op.contains("Metrics") {
            ("EnabledMetrics", "Metric", "Metrics")
        } else {
            ("SuspendedProcesses", "ProcessName", "ScalingProcesses")
        };
        let all: &[&str] = if op.contains("Metrics") {
            &[
                "GroupMinSize",
                "GroupMaxSize",
                "GroupDesiredCapacity",
                "GroupInServiceInstances",
                "GroupPendingInstances",
                "GroupStandbyInstances",
                "GroupTerminatingInstances",
                "GroupTotalInstances",
            ]
        } else {
            &[
                "Launch",
                "Terminate",
                "AddToLoadBalancer",
                "AlarmNotification",
                "AZRebalance",
                "HealthCheck",
                "InstanceRefresh",
                "ReplaceUnhealthy",
                "ScheduledActions",
            ]
        };
        let mut given = names(b, input);
        if given.is_empty() {
            given = all.iter().map(|s| s.to_string()).collect();
        }
        let mut current = list(&body, field);
        for g in &given {
            current.retain(|c| c[item_key] != g.as_str());
            if op == "SuspendProcesses" {
                current.push(json!({"ProcessName": g, "SuspensionReason": "User suspended"}));
            } else if op == "EnableMetricsCollection" {
                current.push(json!({"Metric": g, "Granularity": b.get("Granularity").cloned().unwrap_or(json!("1Minute"))}));
            }
        }
        body[field] = json!(current);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    fn notifications(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let group = str_of(b, "AutoScalingGroupName");
        let topic = str_of(b, "TopicARN");
        let key = format!("{}#{topic}", Self::key(ctx, group));
        match op {
            "PutNotificationConfiguration" => {
                self.group(ctx, group)?;
                let body = json!({"AutoScalingGroupName": group, "TopicARN": topic, "NotificationTypes": list(b, "NotificationTypes")});
                self.put(ctx, NOTIFICATION, key, topic, body)?;
                Ok(json!({}))
            }
            "DeleteNotificationConfiguration" => {
                self.engine.delete(&ctx.sandbox, NOTIFICATION, &key);
                Ok(json!({}))
            }
            _ => {
                let groups = names(b, "AutoScalingGroupNames");
                let mut recs = self.engine.list(&ctx.sandbox, NOTIFICATION, &parent(ctx));
                recs.sort_by_key(|r| r.created);
                let mut out = Vec::new();
                for r in recs {
                    if !groups.is_empty()
                        && !groups
                            .iter()
                            .any(|g| r.body["AutoScalingGroupName"] == g.as_str())
                    {
                        continue;
                    }
                    for t in list(&r.body, "NotificationTypes") {
                        out.push(json!({"AutoScalingGroupName": r.body["AutoScalingGroupName"], "TopicARN": r.body["TopicARN"], "NotificationType": t}));
                    }
                }
                Ok(json!({ "NotificationConfigurations": out }))
            }
        }
    }

    fn instances(&self, ctx: &RequestContext, b: &Value) -> Value {
        let ids = names(b, "InstanceIds");
        let mut out = Vec::new();
        for r in self.engine.list(&ctx.sandbox, GROUP, &parent(ctx)) {
            for i in list(&r.body, "Instances") {
                if ids.is_empty() || ids.iter().any(|id| i["InstanceId"] == id.as_str()) {
                    let mut i = i.clone();
                    i["AutoScalingGroupName"] = json!(r.name);
                    i["HealthStatus"] = json!("HEALTHY");
                    i["LifecycleState"] = json!("InService");
                    out.push(i);
                }
            }
        }
        json!({ "AutoScalingInstances": out })
    }

    fn protection(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
        let ids = names(b, "InstanceIds");
        let on = b["ProtectedFromScaleIn"] == "true" || b["ProtectedFromScaleIn"] == true;
        let mut body = rec.body.clone();
        if let Some(a) = body["Instances"].as_array_mut() {
            for i in a
                .iter_mut()
                .filter(|i| ids.iter().any(|id| i["InstanceId"] == id.as_str()))
            {
                i["ProtectedFromScaleIn"] = json!(on);
            }
        }
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    fn custom(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let empty = |field: &str| {
            let mut m = Map::new();
            m.insert(field.to_string(), json!([]));
            Ok(Value::Object(m))
        };
        // One record is kept per instance, so the sizes a request may ask for are bounded.
        for k in ["MinSize", "MaxSize", "DesiredCapacity"] {
            if int_of(b, k).is_some_and(|n| n > MAX_INSTANCES) {
                return Err(validation(format!(
                    "{k} must be at most {MAX_INSTANCES} in this emulator."
                )));
            }
        }
        match op {
            "CreateAutoScalingGroup" => self.create_group(ctx, b),
            "UpdateAutoScalingGroup" => self.update_group(ctx, b),
            "DeleteAutoScalingGroup" => self.delete_group(ctx, b),
            "DescribeAutoScalingGroups" => Ok(self.describe_groups(ctx, b)),
            "DescribeAutoScalingInstances" => Ok(self.instances(ctx, b)),
            "SetDesiredCapacity" => self.set_capacity(ctx, b),
            "SetInstanceProtection" => self.protection(ctx, b),
            "CreateOrUpdateTags" | "DeleteTags" => self.tags(ctx, op, b),
            "DescribeTags" => Ok(self.describe_tags(ctx, b)),
            "AttachLoadBalancerTargetGroups"
            | "DetachLoadBalancerTargetGroups"
            | "DescribeLoadBalancerTargetGroups"
            | "AttachLoadBalancers"
            | "DetachLoadBalancers"
            | "DescribeLoadBalancers"
            | "AttachTrafficSources"
            | "DetachTrafficSources"
            | "DescribeTrafficSources" => self.attachments(ctx, op, b),
            "SuspendProcesses"
            | "ResumeProcesses"
            | "EnableMetricsCollection"
            | "DisableMetricsCollection" => self.processes(ctx, op, b),
            "PutScalingPolicy" => self.put_policy(ctx, b),
            "DeletePolicy" => self.delete_child(ctx, POLICY, b, "PolicyName"),
            "DescribePolicies" => Ok(
                json!({ "ScalingPolicies": self.describe_children(ctx, POLICY, b, "PolicyNames", "PolicyName") }),
            ),
            "PutLifecycleHook" => {
                self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
                self.put_hook(ctx, b)
            }
            "DeleteLifecycleHook" => self.delete_child(ctx, HOOK, b, "LifecycleHookName"),
            "DescribeLifecycleHooks" => Ok(
                json!({ "LifecycleHooks": self.describe_children(ctx, HOOK, b, "LifecycleHookNames", "LifecycleHookName") }),
            ),
            "PutScheduledUpdateGroupAction" => self.put_scheduled(ctx, b),
            "DeleteScheduledAction" => self.delete_child(ctx, SCHEDULED, b, "ScheduledActionName"),
            "DescribeScheduledActions" => Ok(
                json!({ "ScheduledUpdateGroupActions": self.describe_children(ctx, SCHEDULED, b, "ScheduledActionNames", "ScheduledActionName") }),
            ),
            "PutNotificationConfiguration"
            | "DeleteNotificationConfiguration"
            | "DescribeNotificationConfigurations" => self.notifications(ctx, op, b),
            "DescribeScalingActivities" => Ok(self.describe_activities(ctx, b)),
            "DescribeInstanceRefreshes" => {
                self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
                empty("InstanceRefreshes")
            }
            "DescribeWarmPool" => {
                self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
                Ok(json!({ "Instances": [] }))
            }
            other => Err(CloudError::not_implemented("autoscaling", other)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for AutoScaling {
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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let value = self.custom(ctx, meta.name, &input.body)?;
        Ok(query::render(meta.name, NS, &ctx.request_id, &value))
    }
}
