//! Launch configurations, instance operations, warm pools, instance refreshes and the static
//! account data.

use crate::{
    account_region, int_of, list, names, parent, str_of, validation, AutoScaling, GROUP, HOOK,
    MAX_INSTANCES,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, RequestContext};
use serde_json::{json, Value};

const LAUNCH_CONFIG: &str = "autoscaling-launch-configuration";
const REFRESH: &str = "autoscaling-instance-refresh";
const WARM: &str = "autoscaling-warm-pool";

fn flag(v: &Value, k: &str) -> bool {
    v[k] == true || v[k] == "true"
}

fn typed(mut v: Value) -> Value {
    for k in ["AssociatePublicIpAddress", "EbsOptimized"] {
        if v[k].is_string() {
            v[k] = json!(v[k] == "true");
        }
    }
    v
}

impl AutoScaling {
    fn create_config(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "LaunchConfigurationName");
        let key = Self::key(ctx, name);
        if self.engine.get(&ctx.sandbox, LAUNCH_CONFIG, &key).is_some() {
            return Err(CloudError::new(ErrorKind::AlreadyExists, format!("Launch Configuration by this name already exists - A launch configuration already exists with the name {name}"))
                .with_code("AlreadyExists")
                .with_status(400));
        }
        if str_of(b, "InstanceId").is_empty()
            && (str_of(b, "ImageId").is_empty() || str_of(b, "InstanceType").is_empty())
        {
            return Err(validation("Valid requests must contain either the InstanceID parameter or both the ImageId and InstanceType parameters."));
        }
        let (account, region) = account_region(ctx);
        let mut config = typed(b.clone());
        config["LaunchConfigurationARN"] = json!(format!(
            "arn:aws:autoscaling:{region}:{account}:launchConfiguration:{}:launchConfigurationName/{name}",
            self.host.ids.uuid()
        ));
        config["CreatedTime"] = json!(self.now());
        for k in [
            "SecurityGroups",
            "ClassicLinkVPCSecurityGroups",
            "BlockDeviceMappings",
        ] {
            if config.get(k).is_none() {
                config[k] = json!([]);
            }
        }
        if config.get("InstanceMonitoring").is_none() {
            config["InstanceMonitoring"] = json!({"Enabled": true});
        }
        if config.get("EbsOptimized").is_none() {
            config["EbsOptimized"] = json!(false);
        }
        for k in ["KernelId", "RamdiskId"] {
            if config.get(k).is_none() {
                config[k] = json!("");
            }
        }
        self.put(ctx, LAUNCH_CONFIG, key, name, config)?;
        Ok(json!({}))
    }

    /// The group's instances that are not on standby make up its desired capacity.
    fn terminate(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let id = str_of(b, "InstanceId");
        let lower = flag(b, "ShouldDecrementDesiredCapacity");
        let rec = self.holding(ctx, id)?;
        let mut body = rec.body.clone();
        let desired = int_of(&body, "DesiredCapacity").unwrap_or(0);
        if lower {
            if desired <= int_of(&body, "MinSize").unwrap_or(0) {
                return Err(validation("Currently, desiredSize equals minSize. Terminating instance without replacement will violate group's min size constraint."));
            }
            body["DesiredCapacity"] = json!(desired - 1);
        }
        let mut instances = list(&body, "Instances");
        instances.retain(|i| i["InstanceId"] != id);
        body["Instances"] = json!(instances);
        self.reconcile(&mut body);
        self.engine.replace(&ctx.sandbox, rec, body.clone())?;
        let name = str_of(&body, "AutoScalingGroupName");
        let activity = self.note(ctx, name, &body, &format!("Terminating EC2 instance: {id}"));
        Ok(json!({ "Activity": activity }))
    }

    /// One scaling activity, returned to the caller and kept in the group's history.
    fn note(&self, ctx: &RequestContext, name: &str, group: &Value, what: &str) -> Value {
        let id = self.host.ids.uuid().to_string();
        let now = self.now();
        let body = json!({"ActivityId": id, "AutoScalingGroupName": name,
            "AutoScalingGroupARN": group["AutoScalingGroupARN"], "Description": what, "Cause": what,
            "StartTime": now, "EndTime": now, "StatusCode": "Successful", "Progress": 100, "Details": "{}"});
        let _ = self.put(
            ctx,
            crate::ACTIVITY,
            format!("{}#{id}", Self::key(ctx, name)),
            &id,
            body.clone(),
        );
        body
    }

    fn holding(&self, ctx: &RequestContext, instance: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .list(&ctx.sandbox, GROUP, &parent(ctx))
            .into_iter()
            .find(|r| {
                list(&r.body, "Instances")
                    .iter()
                    .any(|i| i["InstanceId"] == instance)
            })
            .ok_or_else(|| {
                validation(format!(
                    "Instance Id not found - No managed instance found for instance ID: {instance}"
                ))
            })
    }

    /// `AttachInstances`, `DetachInstances`, `EnterStandby` and `ExitStandby`.
    fn membership(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let rec = self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
        let ids = names(b, "InstanceIds");
        let mut body = rec.body.clone();
        let mut instances = list(&body, "Instances");
        let lower = flag(b, "ShouldDecrementDesiredCapacity");
        let mut desired = int_of(&body, "DesiredCapacity").unwrap_or(0);
        let count = ids.len() as i64;
        if op != "AttachInstances" {
            for id in &ids {
                if !instances.iter().any(|i| i["InstanceId"] == id.as_str()) {
                    return Err(validation(format!(
                        "The instance {id} is not part of Auto Scaling group {}.",
                        rec.name
                    )));
                }
            }
        }
        match op {
            "AttachInstances" => {
                if desired + count > int_of(&body, "MaxSize").unwrap_or(0) {
                    return Err(validation(
                        "Updating desired capacity would exceed the group's max size",
                    ));
                }
                if ids.iter().any(|id| self.holding(ctx, id).is_ok()) {
                    return Err(validation(
                        "Instance is already part of an Auto Scaling group",
                    ));
                }
                let zones = list(&body, "AvailabilityZones");
                for id in &ids {
                    instances.push(json!({"InstanceId": id, "InstanceType": "t3.micro",
                        "AvailabilityZone": zones.first().cloned().unwrap_or(Value::Null),
                        "LifecycleState": "InService", "HealthStatus": "Healthy",
                        "ProtectedFromScaleIn": body["NewInstancesProtectedFromScaleIn"] == true}));
                }
                desired += count;
            }
            "ExitStandby" => {
                for i in instances
                    .iter_mut()
                    .filter(|i| ids.iter().any(|id| i["InstanceId"] == id.as_str()))
                {
                    if i["LifecycleState"] != "Standby" {
                        return Err(validation("The instance is not in Standby"));
                    }
                    i["LifecycleState"] = json!("InService");
                }
                desired += count;
            }
            _ => {
                if lower {
                    if desired - count < int_of(&body, "MinSize").unwrap_or(0) {
                        return Err(validation(
                            "Updating desired capacity would violate the group's min size",
                        ));
                    }
                    desired -= count;
                }
                if op == "DetachInstances" {
                    instances.retain(|i| !ids.iter().any(|id| i["InstanceId"] == id.as_str()));
                } else {
                    for i in instances
                        .iter_mut()
                        .filter(|i| ids.iter().any(|id| i["InstanceId"] == id.as_str()))
                    {
                        i["LifecycleState"] = json!("Standby");
                    }
                }
            }
        }
        body["DesiredCapacity"] = json!(desired);
        body["Instances"] = json!(instances);
        self.reconcile(&mut body);
        self.engine
            .replace(&ctx.sandbox, rec.clone(), body.clone())?;
        let activities: Vec<Value> = ids
            .iter()
            .map(|id| self.note(ctx, &rec.name, &body, &format!("{op}: {id}")))
            .collect();
        Ok(match op {
            "AttachInstances" => json!({}),
            _ => json!({ "Activities": activities }),
        })
    }

    /// An instance reported unhealthy is replaced at once.
    fn health(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let id = str_of(b, "InstanceId");
        match str_of(b, "HealthStatus") {
            "Healthy" => self.holding(ctx, id).map(|_| json!({})),
            "Unhealthy" => {
                let rec = self.holding(ctx, id)?;
                let mut body = rec.body.clone();
                let mut instances = list(&body, "Instances");
                instances.retain(|i| i["InstanceId"] != id);
                body["Instances"] = json!(instances);
                self.reconcile(&mut body);
                self.engine
                    .replace(&ctx.sandbox, rec.clone(), body.clone())?;
                self.note(
                    ctx,
                    &rec.name,
                    &body,
                    &format!("Replacing unhealthy instance {id}"),
                );
                Ok(json!({}))
            }
            other => Err(validation(format!("Invalid health status: {other}"))),
        }
    }

    /// Every instance is replaced as the refresh starts, so it is already complete.
    fn refresh(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let rec = self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
        let name = rec.name.clone();
        match op {
            "StartInstanceRefresh" => {
                let mut body = rec.body.clone();
                self.apply_fields(ctx, &mut body, &b["DesiredConfiguration"]);
                let mut kept = list(&body, "Instances");
                kept.retain(|i| i["LifecycleState"] == "Standby");
                body["Instances"] = json!(kept);
                self.reconcile(&mut body);
                self.engine.replace(&ctx.sandbox, rec, body)?;
                let id = self.host.ids.uuid().to_string();
                let now = self.now();
                let mut refresh = json!({"InstanceRefreshId": id, "AutoScalingGroupName": name,
                    "Status": "Successful", "StartTime": now, "EndTime": now,
                    "PercentageComplete": 100, "InstancesToUpdate": 0,
                    "Strategy": b.get("Strategy").cloned().unwrap_or(json!("Rolling"))});
                for k in ["Preferences", "DesiredConfiguration"] {
                    if let Some(v) = b.get(k) {
                        refresh[k] = v.clone();
                    }
                }
                self.put(
                    ctx,
                    REFRESH,
                    format!("{}#{id}", Self::key(ctx, &name)),
                    &id,
                    refresh,
                )?;
                Ok(json!({ "InstanceRefreshId": id }))
            }
            "DescribeInstanceRefreshes" => {
                let mut found = self.describe_children(
                    ctx,
                    REFRESH,
                    b,
                    "InstanceRefreshIds",
                    "InstanceRefreshId",
                );
                found.reverse();
                Ok(json!({ "InstanceRefreshes": found }))
            }
            _ => Err(CloudError::new(
                ErrorKind::InvalidArgument,
                "No in progress or pending Instance Refresh found for this group",
            )
            .with_code("ActiveInstanceRefreshNotFound")
            .with_status(400)),
        }
    }

    fn warm(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let group = self.group(ctx, str_of(b, "AutoScalingGroupName"))?;
        let key = Self::key(ctx, &group.name);
        match op {
            "PutWarmPool" => {
                let size = int_of(b, "MinSize").unwrap_or(0);
                if !(0..=MAX_INSTANCES).contains(&size) {
                    return Err(validation(format!(
                        "MinSize must be between 0 and {MAX_INSTANCES}"
                    )));
                }
                let state = match str_of(b, "PoolState") {
                    "" => "Stopped",
                    s => s,
                };
                let zones = list(&group.body, "AvailabilityZones");
                let instances: Vec<Value> = (0..size)
                    .map(|n| {
                        json!({"InstanceId": format!("i-{}", self.host.ids.alnum(17).to_ascii_lowercase()),
                            "InstanceType": "t3.micro",
                            "AvailabilityZone": zones.get(n as usize % zones.len().max(1)).cloned().unwrap_or(Value::Null),
                            "LifecycleState": format!("Warmed:{state}"), "HealthStatus": "Healthy",
                            "ProtectedFromScaleIn": false})
                    })
                    .collect();
                let mut config = json!({"MinSize": size, "PoolState": state});
                if let Some(v) = int_of(b, "MaxGroupPreparedCapacity") {
                    config["MaxGroupPreparedCapacity"] = json!(v);
                }
                if let Some(v) = b.get("InstanceReusePolicy") {
                    config["InstanceReusePolicy"] = v.clone();
                }
                self.put(
                    ctx,
                    WARM,
                    key,
                    &group.name,
                    json!({"WarmPoolConfiguration": config, "Instances": instances}),
                )?;
                Ok(json!({}))
            }
            "DeleteWarmPool" => {
                self.engine
                    .delete(&ctx.sandbox, WARM, &key)
                    .ok_or_else(|| validation("No warm pool found for the Auto Scaling group"))?;
                Ok(json!({}))
            }
            _ => Ok(self
                .engine
                .get(&ctx.sandbox, WARM, &key)
                .map_or(json!({ "Instances": [] }), |r| r.body)),
        }
    }

    fn execute_policy(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "PolicyName");
        let group = str_of(b, "AutoScalingGroupName");
        let policy = self
            .engine
            .list(&ctx.sandbox, crate::POLICY, &parent(ctx))
            .into_iter()
            .find(|p| {
                (p.body["PolicyARN"] == name || p.body["PolicyName"] == name)
                    && (group.is_empty() || p.body["AutoScalingGroupName"] == group)
            })
            .ok_or_else(|| validation(format!("No scaling policy found with name {name}")))?
            .body;
        let rec = self.group(ctx, str_of(&policy, "AutoScalingGroupName"))?;
        let desired = int_of(&rec.body, "DesiredCapacity").unwrap_or(0);
        let adjustment = match str_of(&policy, "PolicyType") {
            "SimpleScaling" => int_of(&policy, "ScalingAdjustment"),
            "StepScaling" => {
                let number =
                    |v: &Value, k: &str| v[k].as_f64().or_else(|| v[k].as_str()?.parse().ok());
                let (Some(metric), Some(breach)) =
                    (number(b, "MetricValue"), number(b, "BreachThreshold"))
                else {
                    return Err(validation(
                        "MetricValue and BreachThreshold are required for step scaling policies",
                    ));
                };
                let delta = metric - breach;
                list(&policy, "StepAdjustments")
                    .iter()
                    .find(|s| {
                        number(s, "MetricIntervalLowerBound").is_none_or(|l| delta >= l)
                            && number(s, "MetricIntervalUpperBound").is_none_or(|u| delta < u)
                    })
                    .and_then(|s| int_of(s, "ScalingAdjustment"))
            }
            other => {
                return Err(validation(format!(
                    "ExecutePolicy is not supported for {other} policies"
                )))
            }
        }
        .ok_or_else(|| validation("The policy has no adjustment for this request"))?;
        let target = match str_of(&policy, "AdjustmentType") {
            "ExactCapacity" => adjustment,
            "PercentChangeInCapacity" => {
                let change = desired as f64 * adjustment as f64 / 100.0;
                // A fractional change of less than one still moves by one instance.
                let whole = if change.abs() > 0.0 && change.abs() < 1.0 {
                    change.signum()
                } else {
                    change.trunc()
                };
                desired + whole as i64
            }
            _ => desired + adjustment,
        };
        let target = target.clamp(
            int_of(&rec.body, "MinSize").unwrap_or(0),
            int_of(&rec.body, "MaxSize").unwrap_or(0),
        );
        self.set_capacity(
            ctx,
            &json!({"AutoScalingGroupName": rec.name, "DesiredCapacity": target}),
        )
    }

    /// `None` when `op` is not one of these.
    pub(crate) fn extra(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "CreateLaunchConfiguration" => self.create_config(ctx, b),
            "DescribeLaunchConfigurations" => {
                let wanted = names(b, "LaunchConfigurationNames");
                let mut recs = self.engine.list(&ctx.sandbox, LAUNCH_CONFIG, &parent(ctx));
                recs.sort_by_key(|r| r.created);
                let found: Vec<Value> = recs
                    .into_iter()
                    .filter(|r| wanted.is_empty() || wanted.contains(&r.name))
                    .map(|r| r.body)
                    .collect();
                Ok(json!({ "LaunchConfigurations": found }))
            }
            "DeleteLaunchConfiguration" => {
                let name = str_of(b, "LaunchConfigurationName");
                let used = self
                    .engine
                    .list(&ctx.sandbox, GROUP, &parent(ctx))
                    .iter()
                    .any(|g| g.body["LaunchConfigurationName"] == name);
                if used {
                    Err(CloudError::new(ErrorKind::Conflict, format!("Cannot delete launch configuration {name} because it is attached to an AutoScalingGroup"))
                        .with_code("ResourceInUse")
                        .with_status(400))
                } else if self
                    .engine
                    .delete(&ctx.sandbox, LAUNCH_CONFIG, &Self::key(ctx, name))
                    .is_none()
                {
                    Err(validation(format!("Launch configuration name not found - Launch configuration {name} not found")))
                } else {
                    Ok(json!({}))
                }
            }
            "TerminateInstanceInAutoScalingGroup" => self.terminate(ctx, b),
            "AttachInstances" | "DetachInstances" | "EnterStandby" | "ExitStandby" => {
                self.membership(ctx, op, b)
            }
            "SetInstanceHealth" => self.health(ctx, b),
            "StartInstanceRefresh"
            | "DescribeInstanceRefreshes"
            | "CancelInstanceRefresh"
            | "RollbackInstanceRefresh" => self.refresh(ctx, op, b),
            "PutWarmPool" | "DescribeWarmPool" | "DeleteWarmPool" => self.warm(ctx, op, b),
            "ExecutePolicy" => self.execute_policy(ctx, b),
            "CompleteLifecycleAction" | "RecordLifecycleActionHeartbeat" => {
                let group = str_of(b, "AutoScalingGroupName");
                let hook = str_of(b, "LifecycleHookName");
                match self.engine.get(
                    &ctx.sandbox,
                    HOOK,
                    &format!("{}#{hook}", Self::key(ctx, group)),
                ) {
                    None => Err(validation(format!(
                        "No Lifecycle Hook found with name {hook}"
                    ))),
                    Some(_) => Err(validation(format!(
                        "No active Lifecycle Action found with instance ID {}",
                        str_of(b, "InstanceId")
                    ))),
                }
            }
            "BatchPutScheduledUpdateGroupAction" => {
                for mut action in list(b, "ScheduledUpdateGroupActions") {
                    action["AutoScalingGroupName"] = b["AutoScalingGroupName"].clone();
                    if let Err(e) = self.put_scheduled(ctx, &action) {
                        return Some(Err(e));
                    }
                }
                Ok(json!({ "FailedScheduledUpdateGroupActions": [] }))
            }
            "BatchDeleteScheduledAction" => {
                let failed: Vec<Value> = names(b, "ScheduledActionNames")
                    .into_iter()
                    .filter_map(|n| {
                        let one = json!({"AutoScalingGroupName": b["AutoScalingGroupName"], "ScheduledActionName": n});
                        self.delete_child(ctx, crate::SCHEDULED, &one, "ScheduledActionName")
                            .err()
                            .map(|e| json!({"ScheduledActionName": n, "ErrorCode": "ValidationError", "ErrorMessage": e.message}))
                    })
                    .collect();
                Ok(json!({ "FailedScheduledActions": failed }))
            }
            "DescribeAccountLimits" => {
                let count = |ty| self.engine.list(&ctx.sandbox, ty, &parent(ctx)).len();
                Ok(
                    json!({"MaxNumberOfAutoScalingGroups": 500, "MaxNumberOfLaunchConfigurations": 200,
                    "NumberOfAutoScalingGroups": count(GROUP), "NumberOfLaunchConfigurations": count(LAUNCH_CONFIG)}),
                )
            }
            "DescribeMetricCollectionTypes" => {
                let metrics: Vec<Value> = [
                    "GroupMinSize",
                    "GroupMaxSize",
                    "GroupDesiredCapacity",
                    "GroupInServiceInstances",
                    "GroupPendingInstances",
                    "GroupStandbyInstances",
                    "GroupTerminatingInstances",
                    "GroupTotalInstances",
                    "GroupInServiceCapacity",
                    "GroupPendingCapacity",
                    "GroupStandbyCapacity",
                    "GroupTerminatingCapacity",
                    "GroupTotalCapacity",
                    "WarmPoolDesiredCapacity",
                    "WarmPoolWarmedCapacity",
                    "WarmPoolPendingCapacity",
                    "WarmPoolTerminatingCapacity",
                    "WarmPoolTotalCapacity",
                    "GroupAndWarmPoolDesiredCapacity",
                    "GroupAndWarmPoolTotalCapacity",
                ]
                .iter()
                .map(|m| json!({"Metric": m}))
                .collect();
                Ok(json!({"Metrics": metrics, "Granularities": [{"Granularity": "1Minute"}]}))
            }
            "DescribeAdjustmentTypes" => {
                let types: Vec<Value> = [
                    "ChangeInCapacity",
                    "ExactCapacity",
                    "PercentChangeInCapacity",
                ]
                .iter()
                .map(|t| json!({"AdjustmentType": t}))
                .collect();
                Ok(json!({ "AdjustmentTypes": types }))
            }
            "DescribeTerminationPolicyTypes" => Ok(json!({"TerminationPolicyTypes": [
                "AllocationStrategy", "ClosestToNextInstanceHour", "Default", "NewestInstance",
                "OldestInstance", "OldestLaunchConfiguration", "OldestLaunchTemplate"]})),
            "DescribeScalingProcessTypes" => {
                let processes: Vec<Value> = [
                    "AZRebalance",
                    "AddToLoadBalancer",
                    "AlarmNotification",
                    "HealthCheck",
                    "InstanceRefresh",
                    "Launch",
                    "ReplaceUnhealthy",
                    "ScheduledActions",
                    "Terminate",
                ]
                .iter()
                .map(|p| json!({"ProcessName": p}))
                .collect();
                Ok(json!({ "Processes": processes }))
            }
            "DescribeLifecycleHookTypes" => Ok(json!({"LifecycleHookTypes": [
                "autoscaling:EC2_INSTANCE_LAUNCHING", "autoscaling:EC2_INSTANCE_TERMINATING"]})),
            "DescribeAutoScalingNotificationTypes" => Ok(json!({"AutoScalingNotificationTypes": [
                "autoscaling:EC2_INSTANCE_LAUNCH", "autoscaling:EC2_INSTANCE_LAUNCH_ERROR",
                "autoscaling:EC2_INSTANCE_TERMINATE", "autoscaling:EC2_INSTANCE_TERMINATE_ERROR",
                "autoscaling:TEST_NOTIFICATION"]})),
            _ => return None,
        })
    }
}
