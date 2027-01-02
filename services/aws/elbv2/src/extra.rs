//! Modifications, listener certificates, trust stores and the static account data.

use crate::turn;
use crate::{parent, Elbv2};
use mcle_cloud_aws::targets::{self, Call};
use mcle_sdk::crud::CrudResult;
use mcle_sdk::{CloudError, CrudRecord, CrudVerb, OpInput, OpOutput, RequestContext, Store};
use serde_json::{json, Value};

fn err(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message.into()).with_code(code)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn list(v: &Value, k: &str) -> Vec<Value> {
    v[k].as_array().cloned().unwrap_or_default()
}

const TRUST: &str = "elbv2-trust-stores";

/// Security policies and the protocols each one negotiates.
const POLICIES: [(&str, &str); 12] = [
    ("ELBSecurityPolicy-2016-08", "TLSv1,TLSv1.1,TLSv1.2"),
    ("ELBSecurityPolicy-TLS-1-0-2015-04", "TLSv1,TLSv1.1,TLSv1.2"),
    ("ELBSecurityPolicy-TLS-1-1-2017-01", "TLSv1.1,TLSv1.2"),
    ("ELBSecurityPolicy-TLS-1-2-2017-01", "TLSv1.2"),
    ("ELBSecurityPolicy-TLS-1-2-Ext-2018-06", "TLSv1.2"),
    ("ELBSecurityPolicy-FS-2018-06", "TLSv1,TLSv1.1,TLSv1.2"),
    ("ELBSecurityPolicy-FS-1-2-2019-08", "TLSv1.2"),
    ("ELBSecurityPolicy-FS-1-2-Res-2020-10", "TLSv1.2"),
    (
        "ELBSecurityPolicy-TLS13-1-0-2021-06",
        "TLSv1,TLSv1.1,TLSv1.2,TLSv1.3",
    ),
    ("ELBSecurityPolicy-TLS13-1-2-2021-06", "TLSv1.2,TLSv1.3"),
    ("ELBSecurityPolicy-TLS13-1-2-Res-2021-06", "TLSv1.2,TLSv1.3"),
    ("ELBSecurityPolicy-TLS13-1-3-2021-06", "TLSv1.3"),
];

const LIMITS: [(&str, &str); 10] = [
    ("application-load-balancers", "50"),
    ("network-load-balancers", "50"),
    ("target-groups", "3000"),
    ("targets-per-application-load-balancer", "1000"),
    ("listeners-per-application-load-balancer", "50"),
    ("rules-per-application-load-balancer", "100"),
    ("certificates-per-application-load-balancer", "25"),
    ("target-groups-per-application-load-balancer", "100"),
    ("trust-stores", "20"),
    ("listeners-per-network-load-balancer", "50"),
];

impl Elbv2 {
    fn found(
        &self,
        ctx: &RequestContext,
        input: &Value,
        ty: &str,
    ) -> Result<CrudRecord, CloudError> {
        let (field, code) = match ty {
            "load_balancer" => ("LoadBalancerArn", "LoadBalancerNotFound"),
            "target_group" => ("TargetGroupArn", "TargetGroupNotFound"),
            "listener" => ("ListenerArn", "ListenerNotFound"),
            _ => ("RuleArn", "RuleNotFound"),
        };
        let arn = text(input, field);
        self.by_arn(ctx, arn)
            .filter(|r| r.resource_type == ty)
            .ok_or_else(|| err(code, format!("{arn} not found")))
    }

    fn record(
        &self,
        ctx: &RequestContext,
        ty: &str,
        rec: &CrudRecord,
    ) -> Result<OpOutput, CloudError> {
        let res = crate::gen::CRUD_RESOURCES
            .iter()
            .find(|r| r.type_name == ty)
            .ok_or_else(|| CloudError::internal("undeclared resource"))?;
        self.shaper.render(
            ctx,
            res,
            CrudVerb::Read,
            CrudResult::One {
                record: rec,
                created: false,
            },
        )
    }

    fn save(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<CrudRecord, CloudError> {
        self.generic.engine().replace(&ctx.sandbox, rec, body)
    }

    fn modify(
        &self,
        ctx: &RequestContext,
        ty: &str,
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.found(ctx, input, ty)?;
        let allowed: &[&str] = match ty {
            "listener" => &[
                "Port",
                "Protocol",
                "SslPolicy",
                "Certificates",
                "DefaultActions",
                "AlpnPolicy",
                "MutualAuthentication",
            ],
            "target_group" => &[
                "HealthCheckProtocol",
                "HealthCheckPort",
                "HealthCheckPath",
                "HealthCheckEnabled",
                "HealthCheckIntervalSeconds",
                "HealthCheckTimeoutSeconds",
                "HealthyThresholdCount",
                "UnhealthyThresholdCount",
                "Matcher",
            ],
            _ => &["Conditions", "Actions", "Transforms"],
        };
        if ty == "rule" && rec.body["IsDefault"] == true && input.get("Conditions").is_some() {
            return Err(err(
                "OperationNotPermitted",
                "Default rule conditions cannot be modified",
            ));
        }
        let mut body = rec.body.clone();
        for k in allowed {
            if let Some(v) = input.get(*k).filter(|v| !v.is_null()) {
                body[*k] = v.clone();
            }
        }
        let rec = self.save(ctx, rec, body)?;
        if ty == "listener" && input.get("DefaultActions").is_some() {
            let engine = self.generic.engine();
            for rule in engine.list(&ctx.sandbox, "rule", &parent(ctx)) {
                if rule.body["IsDefault"] == true
                    && rule.body["_ListenerArn"] == rec.body["ListenerArn"]
                {
                    let mut body = rule.body.clone();
                    body["Actions"] = rec.body["DefaultActions"].clone();
                    self.save(ctx, rule, body)?;
                }
            }
        }
        self.record(ctx, ty, &rec)
    }

    fn priorities(&self, ctx: &RequestContext, input: &Value) -> Result<OpOutput, CloudError> {
        let mut changes = Vec::new();
        for p in list(input, "RulePriorities") {
            let rule = self.found(ctx, &p, "rule")?;
            if rule.body["IsDefault"] == true {
                return Err(err(
                    "OperationNotPermitted",
                    "Default rule priority cannot be modified",
                ));
            }
            let priority = match &p["Priority"] {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            changes.push((rule, priority));
        }
        let all = self
            .generic
            .engine()
            .list(&ctx.sandbox, "rule", &parent(ctx));
        for (rule, priority) in &changes {
            let taken = changes
                .iter()
                .filter(|(other, p)| {
                    p == priority && other.body["_ListenerArn"] == rule.body["_ListenerArn"]
                })
                .count()
                > 1
                || all.iter().any(|r| {
                    r.body["_ListenerArn"] == rule.body["_ListenerArn"]
                        && !changes.iter().any(|(c, _)| c.id == r.id)
                        && (r.body["Priority"] == priority.as_str()
                            || r.body["Priority"].as_i64().map(|n| n.to_string()).as_ref()
                                == Some(priority))
                });
            if taken {
                return Err(err(
                    "PriorityInUse",
                    format!("Priority {priority} is already in use"),
                ));
            }
        }
        let mut shown = Vec::new();
        for (rule, priority) in changes {
            let mut body = rule.body.clone();
            body["Priority"] = json!(priority);
            let mut saved = self.save(ctx, rule, body)?.body;
            if let Some(o) = saved.as_object_mut() {
                o.retain(|k, _| !k.starts_with('_') && k != "Tags");
            }
            shown.push(saved);
        }
        Ok(self.render(ctx, &json!({ "Rules": shown })))
    }

    fn network(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.found(ctx, input, "load_balancer")?;
        let mut body = rec.body.clone();
        let out = match op {
            "SetSecurityGroups" => {
                body["SecurityGroups"] = json!(list(input, "SecurityGroups"));
                json!({"SecurityGroupIds": body["SecurityGroups"]})
            }
            "SetIpAddressType" => {
                body["IpAddressType"] = input["IpAddressType"].clone();
                json!({"IpAddressType": input["IpAddressType"]})
            }
            _ => {
                let mut ids: Vec<Value> = list(input, "Subnets");
                ids.extend(
                    list(input, "SubnetMappings")
                        .iter()
                        .map(|m| m["SubnetId"].clone()),
                );
                if ids.is_empty() {
                    return Err(err("ValidationError", "You must specify subnets"));
                }
                let zones: Vec<Value> = ids
                    .iter()
                    .filter_map(|id| {
                        let s = id.as_str()?;
                        let subnet = self.generic.engine().get(
                            &ctx.sandbox,
                            "subnet",
                            &format!("{}/{s}", parent(ctx)),
                        )?;
                        Some(json!({"ZoneName": subnet.body["AvailabilityZone"], "SubnetId": s, "LoadBalancerAddresses": []}))
                    })
                    .collect();
                if zones.len() != ids.len() {
                    return Err(err("SubnetNotFound", "The specified subnet does not exist"));
                }
                body["AvailabilityZones"] = json!(zones);
                json!({"AvailabilityZones": zones})
            }
        };
        self.save(ctx, rec, body)?;
        Ok(self.render(ctx, &out))
    }

    fn certificates(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.found(ctx, input, "listener")?;
        let mut extra = list(&rec.body, "_Certificates");
        let named = list(input, "Certificates");
        match op {
            "AddListenerCertificates" => {
                for c in &named {
                    let arn = c["CertificateArn"].clone();
                    if !extra.contains(&arn) {
                        extra.push(arn);
                    }
                }
            }
            "RemoveListenerCertificates" => {
                extra.retain(|a| !named.iter().any(|c| c["CertificateArn"] == *a));
            }
            _ => {
                let mut all: Vec<Value> = list(&rec.body, "Certificates")
                    .iter()
                    .map(|c| json!({"CertificateArn": c["CertificateArn"], "IsDefault": true}))
                    .collect();
                all.extend(
                    extra
                        .iter()
                        .map(|a| json!({"CertificateArn": a, "IsDefault": false})),
                );
                return Ok(self.render(ctx, &json!({ "Certificates": all })));
            }
        }
        let shown: Vec<Value> = extra.iter().map(|a| json!({"CertificateArn": a})).collect();
        let mut body = rec.body.clone();
        body["_Certificates"] = json!(extra);
        self.save(ctx, rec, body)?;
        Ok(match op {
            "AddListenerCertificates" => self.render(ctx, &json!({ "Certificates": shown })),
            _ => self.render(ctx, &json!({})),
        })
    }

    /// The CA bundle is read from S3 as the caller; only its certificate count is kept.
    async fn bundle(&self, ctx: &RequestContext, input: &Value) -> Result<usize, CloudError> {
        let bucket = text(input, "CaCertificatesBundleS3Bucket");
        let key = text(input, "CaCertificatesBundleS3Key");
        let missing = || {
            err(
                "CaCertificatesBundleNotFound",
                format!("The specified bundle s3://{bucket}/{key} was not found"),
            )
        };
        let mut call = Call::new("s3", "GetObject", Value::Null);
        call.path.push(("Bucket".into(), bucket.into()));
        call.path.push(("Key".into(), key.into()));
        if let Some(v) = input["CaCertificatesBundleS3ObjectVersion"].as_str() {
            call.query.push(("versionId".into(), v.into()));
        }
        let arn = format!("arn:aws:s3:::{bucket}/{key}");
        let who = targets::As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: targets::resource_id(&arn),
            depth: 1,
        };
        let out = targets::invoke(&self.host, who, &self.trust_arn(ctx, "x"), call)
            .await
            .map_err(|_| missing())?;
        let data = targets::response_bytes(&out);
        let count = String::from_utf8_lossy(&data)
            .matches("-----BEGIN CERTIFICATE-----")
            .count();
        if count == 0 {
            return Err(err(
                "InvalidCaCertificatesBundle",
                "The specified bundle contains no certificates",
            ));
        }
        Ok(count)
    }

    fn trust_arn(&self, ctx: &RequestContext, name: &str) -> String {
        let (account, region) = parent(ctx)
            .split_once('/')
            .map(|(a, r)| (a.to_string(), r.to_string()))
            .unwrap_or_default();
        let id = self.host.ids.alnum(16).to_ascii_lowercase();
        format!("arn:aws:elasticloadbalancing:{region}:{account}:truststore/{name}/{id}")
    }

    fn store(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), TRUST)
    }

    fn associations(&self, ctx: &RequestContext, arn: &Value) -> Vec<Value> {
        self.generic
            .engine()
            .list(&ctx.sandbox, "listener", &parent(ctx))
            .into_iter()
            .filter(|l| &l.body["MutualAuthentication"]["TrustStoreArn"] == arn)
            .map(|l| json!({"ResourceArn": l.body["ListenerArn"]}))
            .collect()
    }

    pub(crate) fn trust_tags(
        &self,
        ctx: &RequestContext,
        op: &str,
        arn: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let store = self.store();
        let key = format!("{}/{arn}", parent(ctx));
        let mut found = store.get(&ctx.sandbox, &key).ok_or_else(|| {
            err(
                "TrustStoreNotFound",
                "The specified trust store does not exist",
            )
        })?;
        let mut tags = list(&found, "_Tags");
        match op {
            "AddTags" => {
                for t in list(&input.body, "Tags") {
                    tags.retain(|x| x["Key"] != t["Key"]);
                    tags.push(t);
                }
            }
            "RemoveTags" => {
                let keys = list(&input.body, "TagKeys");
                tags.retain(|x| !keys.contains(&x["Key"]));
            }
            _ => {}
        }
        if op != "DescribeTags" {
            found["_Tags"] = json!(tags);
            store.put(&ctx.sandbox, &key, &found)?;
        }
        Ok(json!({"ResourceArn": arn, "Tags": tags}))
    }

    fn trust_view(&self, ctx: &RequestContext, store: &Value) -> Value {
        let mut out = store.clone();
        out["NumberOfAssociatedListeners"] =
            json!(self.associations(ctx, &store["TrustStoreArn"]).len());
        if let Some(o) = out.as_object_mut() {
            o.retain(|k, _| !k.starts_with('_'));
        }
        out
    }

    pub(crate) async fn trust(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &Value,
    ) -> Result<OpOutput, CloudError> {
        let store = self.store();
        let region = parent(ctx);
        let all: Vec<Value> = store
            .list(&ctx.sandbox, &format!("{region}/"))
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        if op == "DescribeTrustStores" {
            let arns = list(input, "TrustStoreArns");
            let names = list(input, "Names");
            let found: Vec<Value> = all
                .iter()
                .filter(|s| arns.is_empty() || arns.contains(&s["TrustStoreArn"]))
                .filter(|s| names.is_empty() || names.contains(&s["Name"]))
                .map(|s| self.trust_view(ctx, s))
                .collect();
            if found.len() < arns.len().max(names.len()) {
                return Err(err(
                    "TrustStoreNotFound",
                    "One or more trust stores not found",
                ));
            }
            return Ok(self.render(ctx, &json!({ "TrustStores": found })));
        }
        if op == "CreateTrustStore" {
            let name = text(input, "Name");
            if all.iter().any(|s| s["Name"] == name) {
                return Err(duplicate_store());
            }
            let count = self.bundle(ctx, input).await?;
            let _turn = turn();
            if store
                .list(&ctx.sandbox, &format!("{region}/"))
                .iter()
                .any(|(_, s)| s["Name"] == name)
            {
                return Err(duplicate_store());
            }
            let arn = self.trust_arn(ctx, name);
            let made = json!({"Name": name, "TrustStoreArn": arn, "Status": "ACTIVE",
                "NumberOfCaCertificates": count, "TotalRevokedEntries": 0, "_Tags": list(input, "Tags")});
            store.put(&ctx.sandbox, &format!("{region}/{arn}"), &made)?;
            return Ok(self.render(ctx, &json!({"TrustStores": [self.trust_view(ctx, &made)]})));
        }
        let arn = text(input, "TrustStoreArn");
        let key = format!("{region}/{arn}");
        let missing = || {
            err(
                "TrustStoreNotFound",
                "The specified trust store does not exist",
            )
        };
        let found = store.get(&ctx.sandbox, &key).ok_or_else(missing)?;
        match op {
            "ModifyTrustStore" => {
                let count = self.bundle(ctx, input).await?;
                let _turn = turn();
                let mut found = store.get(&ctx.sandbox, &key).ok_or_else(missing)?;
                found["NumberOfCaCertificates"] = json!(count);
                store.put(&ctx.sandbox, &key, &found)?;
                Ok(self.render(ctx, &json!({"TrustStores": [self.trust_view(ctx, &found)]})))
            }
            "DescribeTrustStoreAssociations" => Ok(self.render(
                ctx,
                &json!({"TrustStoreAssociations": self.associations(ctx, &found["TrustStoreArn"])}),
            )),
            _ => {
                let _turn = turn();
                if !self.associations(ctx, &found["TrustStoreArn"]).is_empty() {
                    return Err(err(
                        "TrustStoreInUse",
                        "The specified trust store is currently in use",
                    ));
                }
                store.delete(&ctx.sandbox, &key);
                Ok(self.render(ctx, &json!({})))
            }
        }
    }

    fn listener_attributes(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let arn = body["ListenerArn"].as_str().unwrap_or_default();
        let rec = self
            .by_arn(ctx, arn)
            .filter(|r| r.resource_type == "listener")
            .ok_or_else(|| err("ListenerNotFound", "Listener not found"))?;
        let given = list(body, "Attributes");
        if given.is_empty() {
            return Err(err("ValidationError", "Attributes is required"));
        }
        let mut held = rec.body["Attributes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for a in given {
            let (key, value) = (
                a["Key"].as_str().unwrap_or_default(),
                a["Value"].as_str().unwrap_or_default(),
            );
            let valid = match key {
                "tcp.idle_timeout.seconds" => {
                    value.parse::<u32>().is_ok_and(|n| (60..=6000).contains(&n))
                }
                "routing.http.response.server.enabled" => matches!(value, "true" | "false"),
                k => {
                    k.starts_with("routing.http.request.")
                        || k.starts_with("routing.http.response.")
                }
            };
            if !valid {
                return Err(err(
                    "InvalidConfigurationRequest",
                    "The listener attribute or its value is not valid",
                ));
            }
            held.retain(|h| h["Key"] != key);
            held.push(json!({"Key": key, "Value": value}));
        }
        let mut record = rec.body.clone();
        record["Attributes"] = json!(held);
        self.generic.engine().replace(&ctx.sandbox, rec, record)?;
        Ok(self.render(ctx, &json!({ "Attributes": held })))
    }

    /// Load balancer capacity reservations, which are recorded and provision nothing.
    fn capacity(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let arn = body["LoadBalancerArn"].as_str().unwrap_or_default();
        let rec = self
            .by_arn(ctx, arn)
            .filter(|r| r.resource_type == "load_balancer")
            .ok_or_else(|| err("LoadBalancerNotFound", "Load balancer not found"))?;
        let mut held = rec.body["_Capacity"].clone();
        if op == "ModifyCapacityReservation" {
            if rec.body["Type"] == "gateway" {
                return Err(err(
                    "OperationNotPermitted",
                    "Gateway Load Balancers take no capacity reservation",
                ));
            }
            let reset = matches!(&body["ResetCapacityReservation"], Value::Bool(true))
                || body["ResetCapacityReservation"] == "true";
            let units = &body["MinimumLoadBalancerCapacity"]["CapacityUnits"];
            let units = units
                .as_u64()
                .or_else(|| units.as_str().and_then(|u| u.parse().ok()));
            if reset == units.is_some() {
                return Err(err(
                    "InvalidConfigurationRequest",
                    "Give MinimumLoadBalancerCapacity or ResetCapacityReservation",
                ));
            }
            if units == Some(0) {
                return Err(err("ValidationError", "CapacityUnits must be positive"));
            }
            let now = self.host.clock.now();
            let today = now.date().to_string();
            let mut decreases = match held["day"] == today.as_str() {
                true => held["decreases"].as_u64().unwrap_or(0),
                false => 0,
            };
            if units.unwrap_or(0) < held["units"].as_u64().unwrap_or(0) {
                if decreases >= 2 {
                    return Err(err(
                        "CapacityDecreaseRequestLimitExceeded",
                        "Capacity can be decreased twice a day",
                    ));
                }
                decreases += 1;
            }
            let modified = now
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            held =
                json!({"units": units, "day": today, "decreases": decreases, "modified": modified});
            let mut record = rec.body.clone();
            record["_Capacity"] = held.clone();
            self.generic
                .engine()
                .replace(&ctx.sandbox, rec.clone(), record)?;
        }
        let today = self.host.clock.now().date().to_string();
        let used = match held["day"] == today.as_str() {
            true => held["decreases"].as_u64().unwrap_or(0),
            false => 0,
        };
        let mut out = json!({
            "DecreaseRequestsRemaining": 2 - used.min(2),
            "CapacityReservationState": [],
        });
        if !held["modified"].is_null() {
            out["LastModifiedTime"] = held["modified"].clone();
        }
        if let Some(units) = held["units"].as_u64() {
            out["MinimumLoadBalancerCapacity"] = json!({ "CapacityUnits": units });
            let zones = rec.body["AvailabilityZones"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let count = zones.len().max(1) as f64;
            out["CapacityReservationState"] =
                json!(zones
                .iter()
                .map(|z| json!({"State": {"Code": "provisioned"}, "AvailabilityZone": z["ZoneName"],
                    "EffectiveCapacityUnits": units as f64 / count}))
                .collect::<Vec<_>>());
        }
        Ok(self.render(ctx, &out))
    }

    /// `None` when `op` is not one of these.
    pub(crate) fn extra(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        let body = &input.body;
        Some(match op {
            "ModifyListener" => self.modify(ctx, "listener", body),
            "ModifyTargetGroup" => self.modify(ctx, "target_group", body),
            "ModifyRule" => self.modify(ctx, "rule", body),
            "ModifyListenerAttributes" => self.listener_attributes(ctx, body),
            "DescribeCapacityReservation" | "ModifyCapacityReservation" => {
                self.capacity(ctx, op, body)
            }
            "SetRulePriorities" => self.priorities(ctx, body),
            "SetSecurityGroups" | "SetSubnets" | "SetIpAddressType" => self.network(ctx, op, body),
            "AddListenerCertificates"
            | "RemoveListenerCertificates"
            | "DescribeListenerCertificates" => self.certificates(ctx, op, body),
            "DescribeAccountLimits" => Ok(self.render(
                ctx,
                &json!({"Limits": LIMITS.map(|(n, m)| json!({"Name": n, "Max": m}))}),
            )),
            "DescribeSSLPolicies" => {
                let names = list(body, "Names");
                let found: Vec<Value> = POLICIES
                    .iter()
                    .filter(|(n, _)| names.is_empty() || names.contains(&json!(n)))
                    .map(|(n, protocols)| {
                        json!({"Name": n, "SslProtocols": protocols.split(',').collect::<Vec<_>>(),
                            "SupportedLoadBalancerTypes": ["application", "network"]})
                    })
                    .collect();
                if found.len() < names.len() {
                    Err(err(
                        "SSLPolicyNotFound",
                        "One or more SSL policies not found",
                    ))
                } else {
                    Ok(self.render(ctx, &json!({ "SslPolicies": found })))
                }
            }
            _ => return None,
        })
    }
}

fn duplicate_store() -> CloudError {
    err(
        "DuplicateTrustStoreName",
        "A trust store with the same name already exists",
    )
}
