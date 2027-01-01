//! Spot Instance requests, prices and the data feed, Spot Fleets and EC2 Fleets. Nothing is
//! ever interrupted; a request is filled at once when its price reaches the synthetic market
//! price, and what a fleet or a persistent request lost is replaced when it is next described.

use crate::common::{bad, list, missing, number, opt, page, refuse, shown, tags, text, truthy};
use crate::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::{CloudError, CrudRecord, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const REQUEST: &str = "spot_instances_request";
const SPOT_FLEET: &str = "spot_fleet_request";
const FLEET: &str = "fleet";
const DATAFEED: &str = "spot_datafeed";
const DATAFEED_ID: &str = "datafeed";
const LIMIT: i64 = 100;

/// An approximate hourly on-demand price, by size.
pub(crate) fn on_demand_price(kind: &str) -> f64 {
    let (family, size) = kind.split_once('.').unwrap_or((kind, "large"));
    let base = match size {
        "nano" => 0.0052,
        "micro" => 0.0104,
        "small" => 0.0208,
        "medium" => 0.0416,
        "large" => 0.096,
        "xlarge" => 0.192,
        _ => {
            let times = size
                .strip_suffix("xlarge")
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or(48);
            0.192 * f64::from(times)
        }
    };
    match family.chars().next() {
        Some('c') => base * 0.9,
        Some('r') => base * 1.3,
        Some('p' | 'g') => base * 5.0,
        _ => base,
    }
}

fn spot_price(kind: &str) -> f64 {
    (on_demand_price(kind) * 0.3 * 1e4).round() / 1e4
}

/// Request members (query wire names) under the names responses use.
fn echoed(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| {
                    let name = match (k.as_str(), v.is_array()) {
                        ("GroupSet" | "SecurityGroupId", true) => "SecurityGroups",
                        ("NetworkInterfaceSet" | "NetworkInterface", true) => "NetworkInterfaces",
                        ("TagSpecificationSet" | "TagSpecification", true) => "TagSpecifications",
                        ("BlockDeviceMapping", true) => "BlockDeviceMappings",
                        // Not `Tags`, which renders as `tagSet`.
                        ("Tag", true) => "tag",
                        (k, _) => k,
                    };
                    (name.to_string(), echoed(v))
                })
                .collect::<Map<_, _>>(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(echoed).collect()),
        other => other.clone(),
    }
}

/// One way a fleet may launch an instance.
struct Pool {
    /// `RunInstances` members.
    launch: Value,
    weight: f64,
    max_price: Option<f64>,
    template: Value,
}

impl Pool {
    fn kind(&self) -> &str {
        self.launch["InstanceType"].as_str().unwrap_or("m1.small")
    }
}

fn live(ec2: &Ec2, ctx: &RequestContext, id: &str) -> bool {
    ec2.get(ctx, "instance", id)
        .is_some_and(|r| r.body["State"]["Name"] != "terminated")
}

fn price(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

impl Ec2 {
    fn expired(&self, until: &Value) -> bool {
        until
            .as_str()
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
            .is_some_and(|t| t < self.host.clock.now())
    }

    /// Launches one instance, marking it as a Spot instance of `request`.
    fn launch_one(
        &self,
        ctx: &RequestContext,
        launch: &Value,
        spot: Option<&str>,
        extra_tags: &Value,
    ) -> Result<String, CloudError> {
        let mut body = launch.clone();
        body["MinCount"] = json!("1");
        body["MaxCount"] = json!("1");
        let input = OpInput {
            body,
            ..OpInput::default()
        };
        let (_, instances) = self.launch(ctx, &input)?;
        let id = instances
            .first()
            .map(|i| text(i, "InstanceId"))
            .unwrap_or_default();
        let rec = self.need(ctx, "instance", &id)?;
        let mut body = rec.body.clone();
        if let Some(request) = spot {
            body["InstanceLifecycle"] = json!("spot");
            if !request.is_empty() {
                body["SpotInstanceRequestId"] = json!(request);
            }
        }
        let mut held = list(&body["Tags"]);
        held.extend(list(extra_tags));
        body["Tags"] = json!(held);
        self.save(ctx, rec, body)?;
        Ok(id)
    }

    fn terminate(&self, ctx: &RequestContext, ids: &[String]) -> Result<(), CloudError> {
        let ids: Vec<&String> = ids.iter().filter(|i| live(self, ctx, i)).collect();
        if ids.is_empty() {
            return Ok(());
        }
        let input = OpInput {
            body: json!({ "InstanceId": ids }),
            ..OpInput::default()
        };
        self.terminate_instances(ctx, &input)?;
        Ok(())
    }

    /// Brings spot requests up to date with their instances.
    fn refresh_requests(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        for rec in self.all(ctx, REQUEST) {
            if rec.body["State"] != "active" {
                continue;
            }
            let instance = text(&rec.body, "InstanceId");
            if live(self, ctx, &instance) {
                continue;
            }
            let mut body = rec.body.clone();
            if body["Type"] == "persistent" && !self.expired(&body["ValidUntil"]) {
                let launch = body["_launch"].clone();
                let id = self.launch_one(ctx, &launch, Some(&rec.name), &json!([]))?;
                body["InstanceId"] = json!(id);
            } else {
                body["State"] = json!("closed");
                body["Status"] = json!({"Code": "instance-terminated-by-user",
                    "Message": "The instance was terminated by its owner", "UpdateTime": self.now()});
            }
            self.save(ctx, rec, body)?;
        }
        Ok(())
    }

    fn spot_requests(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        match op {
            "RequestSpotInstances" => {
                refuse(
                    b,
                    &[
                        "LaunchGroup",
                        "AvailabilityZoneGroup",
                        "BlockDurationMinutes",
                        "ValidFrom",
                    ],
                )?;
                let spec = &b["LaunchSpecification"];
                if opt(spec, "ImageId").is_none() {
                    return Err(missing("LaunchSpecification.ImageId"));
                }
                if !spec["NetworkInterface"].is_null() || !spec["SecurityGroup"].is_null() {
                    return Err(bad(
                        "MCLE takes SubnetId and SecurityGroupId in a launch specification",
                    ));
                }
                let kind = opt(b, "Type").unwrap_or("one-time");
                if !matches!(kind, "one-time" | "persistent") {
                    return Err(bad("Type must be one-time or persistent"));
                }
                let count = match b.get("InstanceCount") {
                    Some(v) => number(v)
                        .filter(|n| (1..=LIMIT).contains(n))
                        .ok_or_else(|| bad("InstanceCount is out of range"))?,
                    None => 1,
                };
                let itype = opt(spec, "InstanceType").unwrap_or("m1.small");
                let max = match opt(b, "SpotPrice") {
                    Some(p) => p
                        .parse::<f64>()
                        .map_err(|_| bad("SpotPrice is not a price"))?,
                    None => on_demand_price(itype),
                };
                let mut launch = json!({});
                for k in [
                    "ImageId",
                    "InstanceType",
                    "KeyName",
                    "SubnetId",
                    "SecurityGroupId",
                    "UserData",
                    "IamInstanceProfile",
                    "BlockDeviceMapping",
                    "EbsOptimized",
                    "Monitoring",
                    "Placement",
                ] {
                    if !spec[k].is_null() {
                        launch[k] = spec[k].clone();
                    }
                }
                let filled = max >= spot_price(itype);
                let now = self.now();
                let mut out = Vec::new();
                for _ in 0..count {
                    let id = self.id("sir");
                    let mut body = json!({
                        "SpotInstanceRequestId": id, "Type": kind, "CreateTime": now,
                        "SpotPrice": format!("{max:.6}"), "ProductDescription": "Linux/UNIX",
                        "InstanceInterruptionBehavior": opt(b, "InstanceInterruptionBehavior").unwrap_or("terminate"),
                        "LaunchSpecification": echoed(&launch), "Tags": tags(input, "spot-instances-request"),
                        "_launch": launch,
                    });
                    if let Some(until) = opt(b, "ValidUntil") {
                        body["ValidUntil"] = json!(until);
                    }
                    if filled {
                        let instance = self.launch_one(ctx, &launch, Some(&id), &json!([]))?;
                        body["State"] = json!("active");
                        body["Status"] = json!({"Code": "fulfilled",
                            "Message": "Your Spot request is fulfilled.", "UpdateTime": now});
                        body["InstanceId"] = json!(instance);
                    } else {
                        body["State"] = json!("open");
                        body["Status"] = json!({"Code": "price-too-low",
                            "Message": "Your Spot request price is lower than the market price.", "UpdateTime": now});
                    }
                    self.create(ctx, REQUEST, &id, body.clone())?;
                    out.push(shown(body));
                }
                Ok(self.render(ctx, REQUEST, &json!({ "SpotInstanceRequests": out })))
            }
            "DescribeSpotInstanceRequests" => {
                self.refresh_requests(ctx)?;
                self.describe(
                    ctx,
                    input,
                    REQUEST,
                    "SpotInstanceRequestId",
                    "SpotInstanceRequestId",
                    "SpotInstanceRequests",
                    self.views(ctx, REQUEST),
                )
            }
            "CancelSpotInstanceRequests" => {
                let ids = strings(b.get("SpotInstanceRequestId"));
                if ids.is_empty() {
                    return Err(missing("SpotInstanceRequestId"));
                }
                let found = ids
                    .iter()
                    .map(|id| self.need(ctx, REQUEST, id))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut out = Vec::new();
                for rec in found {
                    let id = rec.name.clone();
                    let running = live(self, ctx, &text(&rec.body, "InstanceId"));
                    let mut body = rec.body.clone();
                    body["State"] = json!("cancelled");
                    body["Status"] = json!({
                        "Code": if running { "request-canceled-and-instance-running" } else { "canceled-before-fulfillment" },
                        "Message": "The request was cancelled", "UpdateTime": self.now(),
                    });
                    self.save(ctx, rec, body)?;
                    out.push(json!({"SpotInstanceRequestId": id, "State": "cancelled"}));
                }
                Ok(self.render(
                    ctx,
                    REQUEST,
                    &json!({ "CancelledSpotInstanceRequests": out }),
                ))
            }
            "DescribeSpotPriceHistory" => {
                let region = Self::region(ctx);
                let mut kinds = strings(b.get("InstanceType"));
                if kinds.is_empty() {
                    kinds = crate::instances::TYPES
                        .iter()
                        .map(|t| t.to_string())
                        .collect();
                }
                let products = strings(b.get("ProductDescription"));
                if !products.is_empty() && !products.iter().any(|p| p.starts_with("Linux/UNIX")) {
                    return Ok(self.render(ctx, REQUEST, &json!({"SpotPriceHistory": []})));
                }
                let at = opt(b, "StartTime")
                    .map(str::to_string)
                    .unwrap_or_else(|| self.now());
                let zones: Vec<String> = match opt(b, "AvailabilityZone") {
                    Some(z) => vec![z.to_string()],
                    None => ["a", "b", "c"]
                        .iter()
                        .map(|z| format!("{region}{z}"))
                        .collect(),
                };
                let f = filters(input);
                let items: Vec<Value> = kinds
                    .iter()
                    .flat_map(|k| {
                        let at = at.clone();
                        zones.iter().map(move |z| {
                            json!({"InstanceType": k, "AvailabilityZone": z,
                                "ProductDescription": "Linux/UNIX",
                                "SpotPrice": format!("{:.6}", spot_price(k)), "Timestamp": at})
                        })
                    })
                    .filter(|p| matches(p, &f))
                    .collect();
                Ok(self.render(ctx, REQUEST, &page(input, "SpotPriceHistory", items)?))
            }
            "CreateSpotDatafeedSubscription" => {
                let bucket = opt(b, "Bucket").ok_or_else(|| missing("Bucket"))?;
                let mut body = json!({
                    "Bucket": bucket, "OwnerId": Self::parent(ctx).0, "State": "Active",
                });
                if let Some(p) = opt(b, "Prefix") {
                    body["Prefix"] = json!(p);
                }
                if let Some(rec) = self.get(ctx, DATAFEED, DATAFEED_ID) {
                    self.save(ctx, rec, body.clone())?;
                } else {
                    self.create(ctx, DATAFEED, DATAFEED_ID, body.clone())?;
                }
                Ok(self.render(ctx, DATAFEED, &json!({ "SpotDatafeedSubscription": body })))
            }
            "DescribeSpotDatafeedSubscription" => {
                let rec = self.get(ctx, DATAFEED, DATAFEED_ID).ok_or_else(|| {
                    invalid(
                        "InvalidSpotDatafeed.NotFound",
                        "Spot datafeed subscription does not exist.",
                    )
                })?;
                Ok(self.render(
                    ctx,
                    DATAFEED,
                    &json!({ "SpotDatafeedSubscription": rec.body }),
                ))
            }
            _ => {
                if let Some(rec) = self.get(ctx, DATAFEED, DATAFEED_ID) {
                    self.remove(ctx, &rec, DATAFEED);
                }
                Ok(self.render(ctx, DATAFEED, &json!({})))
            }
        }
    }

    /// The pools of a fleet request: its launch specifications, and each override of each of its
    /// launch templates.
    fn pools(&self, ctx: &RequestContext, config: &Value) -> Result<Vec<Pool>, CloudError> {
        let mut out = Vec::new();
        for spec in list(&config["LaunchSpecifications"]) {
            if opt(&spec, "ImageId").is_none() {
                return Err(missing("ImageId"));
            }
            if !spec["NetworkInterfaceSet"].is_null() || !spec["InstanceRequirements"].is_null() {
                return Err(bad(
                    "MCLE takes an InstanceType, SubnetId and security groups in a specification",
                ));
            }
            let mut launch = json!({});
            for k in [
                "ImageId",
                "InstanceType",
                "KeyName",
                "SubnetId",
                "UserData",
                "IamInstanceProfile",
                "BlockDeviceMapping",
                "Placement",
            ] {
                if !spec[k].is_null() {
                    launch[k] = spec[k].clone();
                }
            }
            let groups: Vec<Value> = list(&spec["GroupSet"])
                .iter()
                .map(|g| g["GroupId"].clone())
                .collect();
            if !groups.is_empty() {
                launch["SecurityGroupId"] = json!(groups);
            }
            out.push(Pool {
                weight: price(&spec["WeightedCapacity"]).unwrap_or(1.0),
                max_price: price(&spec["SpotPrice"]),
                launch,
                template: Value::Null,
            });
        }
        for config in list(&config["LaunchTemplateConfigs"]) {
            let named = &config["LaunchTemplateSpecification"];
            let rec = self.template_of(ctx, named)?;
            let version = opt(named, "Version").unwrap_or("$Default");
            let data = Self::select_versions(&rec, &json!({"LaunchTemplateVersion": [version]}))?
                .first()
                .map(|v| v["LaunchTemplateData"].clone())
                .unwrap_or_default();
            let mut launch = json!({});
            for k in [
                "ImageId",
                "InstanceType",
                "KeyName",
                "UserData",
                "IamInstanceProfile",
            ] {
                if !data[k].is_null() {
                    launch[k] = data[k].clone();
                }
            }
            let interface = list(&data["NetworkInterfaces"]).into_iter().next();
            if let Some(i) = &interface {
                if !i["SubnetId"].is_null() {
                    launch["SubnetId"] = i["SubnetId"].clone();
                }
            }
            let groups = interface
                .map(|i| strings(i.get("Groups")))
                .filter(|g| !g.is_empty())
                .unwrap_or_else(|| strings(data.get("SecurityGroupIds")));
            if !groups.is_empty() {
                launch["SecurityGroupId"] = json!(groups);
            }
            let mut overrides = list(&config["Overrides"]);
            if overrides.is_empty() {
                overrides.push(json!({}));
            }
            for o in overrides {
                if !o["InstanceRequirements"].is_null() {
                    return Err(bad("MCLE does not select instance types by requirements"));
                }
                let mut launch = launch.clone();
                for k in ["InstanceType", "SubnetId", "ImageId"] {
                    if !o[k].is_null() {
                        launch[k] = o[k].clone();
                    }
                }
                if opt(&launch, "ImageId").is_none() {
                    return Err(missing("ImageId"));
                }
                out.push(Pool {
                    weight: price(&o["WeightedCapacity"]).unwrap_or(1.0),
                    max_price: price(&o["SpotPrice"]).or_else(|| price(&o["MaxPrice"])),
                    launch,
                    template: json!({"LaunchTemplateSpecification": echoed(named), "Overrides": echoed(&o)}),
                });
            }
        }
        if out.is_empty() {
            return Err(missing("LaunchSpecifications"));
        }
        if out.iter().any(|p| p.weight <= 0.0) {
            return Err(bad("WeightedCapacity must be positive"));
        }
        Ok(out)
    }

    /// Launches and terminates until the fleet's instances match its two targets. Returns whether
    /// they could be met.
    fn fill(
        &self,
        ctx: &RequestContext,
        body: &mut Value,
        on_demand: f64,
        spot: f64,
        tag: &Value,
    ) -> Result<bool, CloudError> {
        let pools = self.pools(ctx, &body["_config"])?;
        let default_max = price(&body["_maxPrice"]);
        let cheapest = body["_cheapest"] == true;
        let diversified = body["_diversified"] == true;
        let mut held = list(&body["_instances"]);
        held.retain(|i| live(self, ctx, i["InstanceId"].as_str().unwrap_or_default()));
        let mut met = true;
        for (lifecycle, target) in [("on-demand", on_demand), ("spot", spot)] {
            let is_spot = lifecycle == "spot";
            let mut eligible: Vec<&Pool> = pools
                .iter()
                .filter(|p| {
                    !is_spot
                        || p.max_price
                            .or(default_max)
                            .unwrap_or_else(|| on_demand_price(p.kind()))
                            >= spot_price(p.kind()) * p.weight.max(1.0)
                })
                .collect();
            if cheapest {
                eligible.sort_by(|a, b| {
                    let unit = |p: &Pool| on_demand_price(p.kind()) / p.weight;
                    unit(a).total_cmp(&unit(b))
                });
            }
            let mut have: f64 = held
                .iter()
                .filter(|i| i["Lifecycle"] == lifecycle)
                .filter_map(|i| i["Weight"].as_f64())
                .sum();
            let mut doomed = Vec::new();
            while let Some(at) = held.iter().rposition(|i| {
                i["Lifecycle"] == lifecycle
                    && i["Weight"].as_f64().is_some_and(|w| have - w >= target)
            }) {
                if body["_noTermination"] == true {
                    break;
                }
                let gone = held.remove(at);
                have -= gone["Weight"].as_f64().unwrap_or(1.0);
                doomed.push(text(&gone, "InstanceId"));
            }
            self.terminate(ctx, &doomed)?;
            if have < target && eligible.is_empty() {
                met = false;
                continue;
            }
            let mut next = 0;
            while have < target {
                if held.len() >= LIMIT as usize {
                    return Err(invalid(
                        "InstanceLimitExceeded",
                        "A fleet holds at most 100 instances in MCLE",
                    ));
                }
                let pool = eligible[next % eligible.len()];
                if diversified {
                    next += 1;
                }
                let id = self.launch_one(ctx, &pool.launch, is_spot.then_some(""), tag)?;
                held.push(json!({
                    "InstanceId": id, "InstanceType": pool.kind(), "Weight": pool.weight,
                    "Lifecycle": lifecycle, "Template": pool.template,
                }));
                have += pool.weight;
            }
        }
        body["_instances"] = json!(held);
        Ok(met)
    }

    /// The (on-demand, spot) targets a fleet record asks for.
    fn targets(body: &Value) -> (f64, f64) {
        let t = &body["_targets"];
        (
            t["onDemand"].as_f64().unwrap_or(0.0),
            t["spot"].as_f64().unwrap_or(0.0),
        )
    }

    /// Expires fleets past their validity and refills maintained ones.
    fn refresh_fleets(&self, ctx: &RequestContext, ty: &str) -> Result<(), CloudError> {
        let state_key = if ty == FLEET {
            "FleetState"
        } else {
            "SpotFleetRequestState"
        };
        for rec in self.all(ctx, ty) {
            if rec.body[state_key] != "active" {
                continue;
            }
            let mut body = rec.body.clone();
            if self.expired(&body["_validUntil"]) {
                let ids = self.fleet_instances(ctx, &body);
                if body["_expireTerminates"] == true {
                    self.terminate(ctx, &ids)?;
                }
                body[state_key] = json!(if ty == FLEET { "deleted" } else { "cancelled" });
            } else if body["_maintain"] == true {
                let (on_demand, spot) = Self::targets(&body);
                let tag = body["_instanceTags"].clone();
                self.fill(ctx, &mut body, on_demand, spot, &tag)?;
            }
            if body != rec.body {
                self.save(ctx, rec, body)?;
            }
        }
        Ok(())
    }

    fn fleet_instances(&self, ctx: &RequestContext, body: &Value) -> Vec<String> {
        list(&body["_instances"])
            .iter()
            .map(|i| text(i, "InstanceId"))
            .filter(|i| live(self, ctx, i))
            .collect()
    }

    fn fulfilled(&self, ctx: &RequestContext, body: &Value, lifecycle: Option<&str>) -> f64 {
        list(&body["_instances"])
            .iter()
            .filter(|i| live(self, ctx, i["InstanceId"].as_str().unwrap_or_default()))
            .filter(|i| lifecycle.is_none_or(|l| i["Lifecycle"] == l))
            .filter_map(|i| i["Weight"].as_f64())
            // An empty sum is -0.0.
            .fold(0.0, |a, b| a + b)
    }

    fn active_instances(&self, ctx: &RequestContext, body: &Value) -> Vec<Value> {
        list(&body["_instances"])
            .iter()
            .filter(|i| live(self, ctx, i["InstanceId"].as_str().unwrap_or_default()))
            .map(|i| {
                json!({"InstanceId": i["InstanceId"], "InstanceType": i["InstanceType"], "InstanceHealth": "healthy"})
            })
            .collect()
    }

    fn spot_fleet(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        const ID: &str = "SpotFleetRequestId";
        match op {
            "RequestSpotFleet" => {
                let config = &b["SpotFleetRequestConfig"];
                refuse(
                    config,
                    &[
                        "ValidFrom",
                        "LoadBalancersConfig",
                        "TargetCapacityUnitType",
                        "SpotMaintenanceStrategies",
                    ],
                )?;
                if opt(config, "IamFleetRole").is_none() {
                    return Err(missing("SpotFleetRequestConfig.IamFleetRole"));
                }
                let total = number(&config["TargetCapacity"])
                    .filter(|n| (0..=LIMIT).contains(n))
                    .ok_or_else(|| bad("TargetCapacity must be between 0 and 100"))?;
                let on_demand = number(&config["OnDemandTargetCapacity"]).unwrap_or(0);
                if !(0..=total).contains(&on_demand) {
                    return Err(bad("OnDemandTargetCapacity exceeds TargetCapacity"));
                }
                let kind = opt(config, "Type").unwrap_or("maintain");
                if !matches!(kind, "maintain" | "request") {
                    return Err(bad("A Spot Fleet is of type maintain or request"));
                }
                let id = format!("sfr-{}", self.host.ids.uuid());
                let mut shape = echoed(config);
                shape["Type"] = json!(kind);
                // The fleet's own tag specifications name their tags `Tag`, a launch
                // specification's `tag`.
                for spec in shape["TagSpecifications"]
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                {
                    if let Some(tags) = spec.as_object_mut().and_then(|o| o.remove("tag")) {
                        spec["FleetTags"] = tags;
                    }
                }
                let strategy = opt(config, "AllocationStrategy").unwrap_or("lowestPrice");
                let mut body = json!({
                    ID: id, "SpotFleetRequestState": "active", "CreateTime": self.now(),
                    "SpotFleetRequestConfig": shape, "Tags": tags(input, "spot-fleet-request"),
                    "_config": config, "_maxPrice": config["SpotPrice"],
                    "_cheapest": strategy == "lowestPrice", "_diversified": strategy == "diversified",
                    "_targets": {"onDemand": on_demand as f64, "spot": (total - on_demand) as f64},
                    "_maintain": kind == "maintain", "_validUntil": config["ValidUntil"],
                    "_expireTerminates": truthy(&config["TerminateInstancesWithExpiration"]),
                    "_instances": [],
                    "_instanceTags": [{"Key": "aws:ec2spot:fleet-request-id", "Value": id}],
                });
                let tag = body["_instanceTags"].clone();
                let met = self.fill(
                    ctx,
                    &mut body,
                    on_demand as f64,
                    (total - on_demand) as f64,
                    &tag,
                )?;
                body["ActivityStatus"] = json!(if met {
                    "fulfilled"
                } else {
                    "pending_fulfillment"
                });
                self.create(ctx, SPOT_FLEET, &id, body)?;
                Ok(self.render(ctx, SPOT_FLEET, &json!({ ID: id })))
            }
            "DescribeSpotFleetRequests" => {
                self.refresh_fleets(ctx, SPOT_FLEET)?;
                let items: Vec<Value> = self
                    .all(ctx, SPOT_FLEET)
                    .into_iter()
                    .map(|r| {
                        let mut v = shown(r.body.clone());
                        v["SpotFleetRequestConfig"]["FulfilledCapacity"] =
                            json!(self.fulfilled(ctx, &r.body, None));
                        v["SpotFleetRequestConfig"]["OnDemandFulfilledCapacity"] =
                            json!(self.fulfilled(ctx, &r.body, Some("on-demand")));
                        v
                    })
                    .collect();
                self.describe(
                    ctx,
                    input,
                    SPOT_FLEET,
                    ID,
                    ID,
                    "SpotFleetRequestConfigs",
                    items,
                )
            }
            "DescribeSpotFleetInstances" => {
                self.refresh_fleets(ctx, SPOT_FLEET)?;
                let id = text(b, ID);
                let rec = self.need(ctx, SPOT_FLEET, &id)?;
                let mut out = page(
                    input,
                    "ActiveInstances",
                    self.active_instances(ctx, &rec.body),
                )?;
                out[ID] = json!(id);
                Ok(self.render(ctx, SPOT_FLEET, &out))
            }
            "ModifySpotFleetRequest" => {
                refuse(b, &["LaunchTemplateConfig"])?;
                let rec = self.need(ctx, SPOT_FLEET, &text(b, ID))?;
                if rec.body["SpotFleetRequestState"] != "active" || rec.body["_maintain"] != true {
                    return Err(invalid(
                        "IncorrectSpotFleetRequestState",
                        "Only an active fleet of type maintain can be modified",
                    ));
                }
                let mut body = rec.body.clone();
                let (on_demand, spot) = Self::targets(&body);
                let total = match b.get("TargetCapacity") {
                    Some(v) => number(v)
                        .filter(|n| (0..=LIMIT).contains(n))
                        .ok_or_else(|| bad("TargetCapacity must be between 0 and 100"))?
                        as f64,
                    None => on_demand + spot,
                };
                let on_demand = b
                    .get("OnDemandTargetCapacity")
                    .and_then(number)
                    .map_or(on_demand, |n| n as f64);
                if !(0.0..=total).contains(&on_demand) {
                    return Err(bad("OnDemandTargetCapacity exceeds TargetCapacity"));
                }
                body["_targets"] = json!({"onDemand": on_demand, "spot": total - on_demand});
                body["_noTermination"] =
                    json!(b["ExcessCapacityTerminationPolicy"] == "noTermination");
                body["SpotFleetRequestConfig"]["TargetCapacity"] = json!(total as i64);
                body["SpotFleetRequestConfig"]["OnDemandTargetCapacity"] = json!(on_demand as i64);
                let tag = body["_instanceTags"].clone();
                let met = self.fill(ctx, &mut body, on_demand, total - on_demand, &tag)?;
                body["ActivityStatus"] = json!(if met {
                    "fulfilled"
                } else {
                    "pending_fulfillment"
                });
                self.save(ctx, rec, body)?;
                Ok(self.render(ctx, SPOT_FLEET, &json!({"Return": true})))
            }
            _ => {
                let ids = strings(b.get(ID));
                if ids.is_empty() {
                    return Err(missing(ID));
                }
                let terminate = truthy(
                    b.get("TerminateInstances")
                        .ok_or_else(|| missing("TerminateInstances"))?,
                );
                let (mut done, mut failed) = (Vec::new(), Vec::new());
                for id in ids {
                    let Some(rec) = self.get(ctx, SPOT_FLEET, &id) else {
                        failed.push(json!({ID: id, "Error": {"Code": "fleetRequestIdDoesNotExist", "Message": "No such fleet request"}}));
                        continue;
                    };
                    let previous = rec.body["SpotFleetRequestState"].clone();
                    if previous == "cancelled" {
                        failed.push(json!({ID: id, "Error": {"Code": "fleetRequestNotInCancellableState", "Message": "Already cancelled"}}));
                        continue;
                    }
                    let mut body = rec.body.clone();
                    let running = self.fleet_instances(ctx, &body);
                    let state = match (terminate, running.is_empty()) {
                        (false, false) => "cancelled_running",
                        (true, false) => "cancelled_terminating",
                        _ => "cancelled",
                    };
                    if terminate {
                        self.terminate(ctx, &running)?;
                    }
                    body["SpotFleetRequestState"] =
                        json!(if terminate { "cancelled" } else { state });
                    self.save(ctx, rec, body)?;
                    done.push(json!({ID: id, "CurrentSpotFleetRequestState": state, "PreviousSpotFleetRequestState": previous}));
                }
                Ok(self.render(
                    ctx,
                    SPOT_FLEET,
                    &json!({"SuccessfulFleetRequests": done, "UnsuccessfulFleetRequests": failed}),
                ))
            }
        }
    }

    fn fleet(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        match op {
            "CreateFleet" => {
                refuse(b, &["ValidFrom", "ReservedCapacityOptions"])?;
                let spec = &b["TargetCapacitySpecification"];
                refuse(spec, &["TargetCapacityUnitType"])?;
                let total = number(&spec["TotalTargetCapacity"])
                    .filter(|n| (0..=LIMIT).contains(n))
                    .ok_or_else(|| bad("TotalTargetCapacity must be between 0 and 100"))?;
                let default = opt(spec, "DefaultTargetCapacityType").unwrap_or("on-demand");
                if !matches!(default, "spot" | "on-demand") {
                    return Err(bad("DefaultTargetCapacityType must be spot or on-demand"));
                }
                let given_od = number(&spec["OnDemandTargetCapacity"]);
                let given_spot = number(&spec["SpotTargetCapacity"]);
                let rest = total - given_od.unwrap_or(0) - given_spot.unwrap_or(0);
                if rest < 0 {
                    return Err(bad("The targets exceed TotalTargetCapacity"));
                }
                let on_demand =
                    given_od.unwrap_or(0) + if default == "on-demand" { rest } else { 0 };
                let spot = total - on_demand;
                let kind = opt(b, "Type").unwrap_or("maintain");
                if !matches!(kind, "maintain" | "request" | "instant") {
                    return Err(bad("Type must be maintain, request or instant"));
                }
                let id = format!("fleet-{}", self.host.ids.uuid());
                let strategy = b["SpotOptions"]["AllocationStrategy"]
                    .as_str()
                    .unwrap_or("lowest-price");
                let mut body = json!({
                    "FleetId": id, "FleetState": "active", "CreateTime": self.now(), "Type": kind,
                    "TargetCapacitySpecification": {
                        "TotalTargetCapacity": total, "OnDemandTargetCapacity": on_demand,
                        "SpotTargetCapacity": spot, "DefaultTargetCapacityType": default,
                    },
                    "ExcessCapacityTerminationPolicy": opt(b, "ExcessCapacityTerminationPolicy").unwrap_or("termination"),
                    "TerminateInstancesWithExpiration": truthy(&b["TerminateInstancesWithExpiration"]),
                    "ReplaceUnhealthyInstances": truthy(&b["ReplaceUnhealthyInstances"]),
                    "LaunchTemplateConfigs": echoed(&b["LaunchTemplateConfigs"]),
                    "Tags": tags(input, "fleet"),
                    "_config": {"LaunchTemplateConfigs": b["LaunchTemplateConfigs"]},
                    "_cheapest": strategy == "lowest-price", "_diversified": strategy == "diversified",
                    "_targets": {"onDemand": on_demand as f64, "spot": spot as f64},
                    "_maintain": kind == "maintain", "_validUntil": b["ValidUntil"],
                    "_expireTerminates": truthy(&b["TerminateInstancesWithExpiration"]),
                    "_instances": [], "_instanceTags": list(&tags(input, "instance")),
                });
                let mut extra = list(&body["_instanceTags"]);
                extra.push(json!({"Key": "aws:ec2:fleet-id", "Value": id}));
                body["_instanceTags"] = json!(extra);
                let tag = body["_instanceTags"].clone();
                let met = self.fill(ctx, &mut body, on_demand as f64, spot as f64, &tag)?;
                body["ActivityStatus"] = json!(if met {
                    "fulfilled"
                } else {
                    "pending_fulfillment"
                });
                let launched: Vec<Value> = list(&body["_instances"])
                    .iter()
                    .map(|i| {
                        json!({"Lifecycle": i["Lifecycle"], "InstanceIds": [i["InstanceId"]],
                            "InstanceType": i["InstanceType"], "LaunchTemplateAndOverrides": i["Template"]})
                    })
                    .collect();
                self.create(ctx, FLEET, &id, body)?;
                let mut out = json!({ "FleetId": id });
                if kind == "instant" {
                    out["Instances"] = json!(launched);
                    out["Errors"] = json!([]);
                }
                Ok(self.render(ctx, FLEET, &out))
            }
            "DescribeFleets" => {
                self.refresh_fleets(ctx, FLEET)?;
                let named = strings(b.get("FleetId"));
                let items: Vec<Value> = self
                    .all(ctx, FLEET)
                    .into_iter()
                    // Instant fleets are listed only when asked for by id.
                    .filter(|r| r.body["Type"] != "instant" || named.contains(&r.name))
                    .map(|r| {
                        let mut v = shown(r.body.clone());
                        v["FulfilledCapacity"] = json!(self.fulfilled(ctx, &r.body, None));
                        v["FulfilledOnDemandCapacity"] =
                            json!(self.fulfilled(ctx, &r.body, Some("on-demand")));
                        v
                    })
                    .collect();
                self.describe(ctx, input, FLEET, "FleetId", "FleetId", "Fleets", items)
            }
            "DescribeFleetInstances" => {
                self.refresh_fleets(ctx, FLEET)?;
                let id = text(b, "FleetId");
                let rec = self.need(ctx, FLEET, &id)?;
                if rec.body["Type"] == "instant" {
                    return Err(crate::common::unsupported(
                        "An instant fleet's instances are returned by DescribeFleets",
                    ));
                }
                let mut out = page(
                    input,
                    "ActiveInstances",
                    self.active_instances(ctx, &rec.body),
                )?;
                out["FleetId"] = json!(id);
                Ok(self.render(ctx, FLEET, &out))
            }
            _ => {
                let ids = strings(b.get("FleetId"));
                if ids.is_empty() {
                    return Err(missing("FleetId"));
                }
                let terminate = truthy(
                    b.get("TerminateInstances")
                        .ok_or_else(|| missing("TerminateInstances"))?,
                );
                let (mut done, mut failed) = (Vec::new(), Vec::new());
                for id in ids {
                    let fail = |code: &str, message: &str| json!({"FleetId": id, "Error": {"Code": code, "Message": message}});
                    let Some(rec): Option<CrudRecord> = self.get(ctx, FLEET, &id) else {
                        failed.push(fail("fleetIdDoesNotExist", "No such fleet"));
                        continue;
                    };
                    let previous = rec.body["FleetState"].clone();
                    if previous == "deleted" || (rec.body["Type"] == "instant" && !terminate) {
                        failed.push(fail(
                            "fleetNotInDeletableState",
                            "The fleet cannot be deleted",
                        ));
                        continue;
                    }
                    let mut body = rec.body.clone();
                    let running = self.fleet_instances(ctx, &body);
                    let state = match (terminate, running.is_empty()) {
                        (false, false) => "deleted_running",
                        (true, false) => "deleted_terminating",
                        _ => "deleted",
                    };
                    if terminate {
                        self.terminate(ctx, &running)?;
                    }
                    body["FleetState"] = json!(if terminate { "deleted" } else { state });
                    self.save(ctx, rec, body)?;
                    done.push(json!({"FleetId": id, "CurrentFleetState": state, "PreviousFleetState": previous}));
                }
                Ok(self.render(
                    ctx,
                    FLEET,
                    &json!({"SuccessfulFleetDeletions": done, "UnsuccessfulFleetDeletions": failed}),
                ))
            }
        }
    }

    pub(crate) fn spot(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if op.contains("SpotFleet") {
            self.spot_fleet(ctx, op, input)
        } else if op.contains("Fleet") {
            self.fleet(ctx, op, input)
        } else {
            self.spot_requests(ctx, op, input)
        }
    }
}
