//! Health checks, reusable delegation sets, query logging, VPC associations and account limits.

use crate::{err, fqdn, items, respond, strip_id, Route53};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, Store};
use serde_json::{json, Value};

fn invalid(code: &str, msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, code, msg)
}

fn missing(code: &str, msg: impl Into<String>) -> CloudError {
    err(ErrorKind::NotFound, code, msg)
}

fn conflict(code: &str, msg: impl Into<String>) -> CloudError {
    err(ErrorKind::Conflict, code, msg)
}

fn request<'a>(input: &'a OpInput, op: &str) -> &'a Value {
    input
        .body
        .get(format!("{op}Request"))
        .unwrap_or(&input.body)
}

fn is_private(zone: &Value) -> bool {
    let p = &zone["HostedZone"]["Config"]["PrivateZone"];
    p == &json!(true) || p == "true"
}

impl Route53 {
    pub(crate) fn owned(&self, ctx: &RequestContext, ns: &'static str) -> (Store<Value>, String) {
        (
            Store::new(self.host.state.clone(), ns),
            format!("{}/", Self::account(ctx)),
        )
    }

    fn all(&self, ctx: &RequestContext, ns: &'static str) -> Vec<Value> {
        let (store, prefix) = self.owned(ctx, ns);
        store
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn one(
        &self,
        ctx: &RequestContext,
        ns: &'static str,
        id: &str,
        code: &str,
    ) -> Result<Value, CloudError> {
        let (store, prefix) = self.owned(ctx, ns);
        store
            .get(&ctx.sandbox, &format!("{prefix}{}", strip_id(id)))
            .ok_or_else(|| missing(code, format!("No resource found with ID: {id}")))
    }

    fn keep(
        &self,
        ctx: &RequestContext,
        ns: &'static str,
        id: &str,
        v: &Value,
    ) -> Result<(), CloudError> {
        let (store, prefix) = self.owned(ctx, ns);
        store.put(&ctx.sandbox, &format!("{prefix}{}", strip_id(id)), v)
    }

    fn forget(&self, ctx: &RequestContext, ns: &'static str, id: &str) {
        let (store, prefix) = self.owned(ctx, ns);
        store.delete(&ctx.sandbox, &format!("{prefix}{}", strip_id(id)));
    }

    fn zones_of(&self, ctx: &RequestContext) -> Vec<Value> {
        self.all(ctx, "aws-route53-zones")
    }

    fn list_by_name(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        // Zones are ordered by their labels from the root.
        let key = |name: &str, id: &str| {
            let labels: Vec<String> = name
                .trim_end_matches('.')
                .split('.')
                .rev()
                .map(str::to_string)
                .collect();
            (labels, strip_id(id).to_string())
        };
        let max: usize = input
            .query("maxitems")
            .and_then(|m| m.parse().ok())
            .unwrap_or(100)
            .clamp(1, 100);
        let start = input
            .query("dnsname")
            .map(|n| key(&fqdn(n), input.query("hostedzoneid").unwrap_or_default()));
        let mut zones: Vec<Value> = self
            .zones_of(ctx)
            .iter()
            .map(|z| self.zone_view(ctx, z)["HostedZone"].clone())
            .collect();
        let of = |z: &Value| {
            key(
                z["Name"].as_str().unwrap_or_default(),
                z["Id"].as_str().unwrap_or_default(),
            )
        };
        zones.sort_by_key(|z| of(z));
        zones.retain(|z| start.as_ref().is_none_or(|s| of(z) >= *s));
        let truncated = zones.len() > max;
        let mut out = json!({
            "HostedZones": { "HostedZone": zones.iter().take(max).cloned().collect::<Vec<_>>() },
            "IsTruncated": truncated,
            "MaxItems": max.to_string(),
        });
        if let Some(n) = input.query("dnsname") {
            out["DNSName"] = json!(fqdn(n));
        }
        if let Some(next) = zones.get(max) {
            out["NextDNSName"] = next["Name"].clone();
            out["NextHostedZoneId"] = json!(strip_id(next["Id"].as_str().unwrap_or_default()));
        }
        Ok(respond(200, "ListHostedZonesByNameResponse", &out))
    }

    fn checks(&self, ctx: &RequestContext) -> Vec<Value> {
        let mut all = self.all(ctx, "aws-route53-healthchecks");
        for h in &mut all {
            if let Some(o) = h.as_object_mut() {
                o.remove("Tags");
            }
        }
        all
    }

    fn health_check(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const NS: &str = "aws-route53-healthchecks";
        let get = || {
            self.checks(ctx)
                .into_iter()
                .find(|h| h["Id"] == id)
                .ok_or_else(|| {
                    missing(
                        "NoSuchHealthCheck",
                        format!("No health check found with ID: {id}"),
                    )
                })
        };
        match name {
            "CreateHealthCheck" => {
                let req = request(input, name);
                let reference = req["CallerReference"].as_str().unwrap_or_default();
                let config = req["HealthCheckConfig"].clone();
                if config["Type"].as_str().is_none() {
                    return Err(invalid(
                        "InvalidInput",
                        "HealthCheckConfig.Type is required",
                    ));
                }
                let found = self
                    .checks(ctx)
                    .into_iter()
                    .find(|h| h["CallerReference"] == reference);
                let check = match found {
                    Some(h) if h["HealthCheckConfig"] == config => h,
                    Some(_) => {
                        return Err(conflict(
                            "HealthCheckAlreadyExists",
                            "A health check with this caller reference already exists",
                        ))
                    }
                    None => {
                        let id = self.host.ids.uuid().to_string();
                        let h = json!({"Id": id, "CallerReference": reference,
                            "HealthCheckConfig": config, "HealthCheckVersion": 1});
                        self.keep(ctx, NS, &id, &h)?;
                        h
                    }
                };
                let location = format!(
                    "{}/2013-04-01/healthcheck/{}",
                    ctx.public_base_url,
                    check["Id"].as_str().unwrap_or_default()
                );
                Ok(respond(
                    201,
                    "CreateHealthCheckResponse",
                    &json!({ "HealthCheck": check }),
                )
                .with_header("location", location))
            }
            "GetHealthCheck" => Ok(respond(
                200,
                "GetHealthCheckResponse",
                &json!({ "HealthCheck": get()? }),
            )),
            "UpdateHealthCheck" => {
                let mut check = get()?;
                let req = request(input, name);
                let version = check["HealthCheckVersion"].as_i64().unwrap_or(1);
                let given = &req["HealthCheckVersion"];
                let given = given.as_i64().or_else(|| given.as_str()?.parse().ok());
                if given.is_some_and(|v| v != version) {
                    return Err(conflict(
                        "HealthCheckVersionMismatch",
                        "The health check was changed since that version",
                    ));
                }
                if let (Some(changes), Some(config)) =
                    (req.as_object(), check["HealthCheckConfig"].as_object_mut())
                {
                    for (k, v) in changes {
                        if !matches!(k.as_str(), "HealthCheckVersion" | "ResetElements")
                            && !k.starts_with('@')
                            && k != "xmlns"
                        {
                            config.insert(k.clone(), v.clone());
                        }
                    }
                    for reset in items(req.get("ResetElements"), "ResettableElementName") {
                        config.remove(reset.as_str().unwrap_or_default());
                    }
                }
                check["HealthCheckVersion"] = json!(version + 1);
                let mut stored = self.one(ctx, NS, id, "NoSuchHealthCheck")?;
                stored["HealthCheckConfig"] = check["HealthCheckConfig"].clone();
                stored["HealthCheckVersion"] = check["HealthCheckVersion"].clone();
                self.keep(ctx, NS, id, &stored)?;
                Ok(respond(
                    200,
                    "UpdateHealthCheckResponse",
                    &json!({ "HealthCheck": check }),
                ))
            }
            "DeleteHealthCheck" => {
                get()?;
                self.forget(ctx, NS, id);
                Ok(respond(200, "DeleteHealthCheckResponse", &json!({})))
            }
            "GetHealthCheckCount" => Ok(respond(
                200,
                "GetHealthCheckCountResponse",
                &json!({ "HealthCheckCount": self.all(ctx, NS).len() }),
            )),
            _ => Ok(respond(
                200,
                "ListHealthChecksResponse",
                &json!({"HealthChecks": {"HealthCheck": self.checks(ctx)},
                    "Marker": "", "IsTruncated": false, "MaxItems": "1000"}),
            )),
        }
    }

    fn delegation_set(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const NS: &str = "aws-route53-delegationsets";
        let get = || self.one(ctx, NS, id, "NoSuchDelegationSet");
        match name {
            "CreateReusableDelegationSet" => {
                let req = request(input, name);
                let reference = req["CallerReference"].as_str().unwrap_or_default();
                if req["HostedZoneId"].as_str().is_some() {
                    return Err(invalid(
                        "InvalidInput",
                        "Making a delegation set from a hosted zone is not supported",
                    ));
                }
                if self
                    .all(ctx, NS)
                    .iter()
                    .any(|d| d["CallerReference"] == reference)
                {
                    return Err(conflict(
                        "DelegationSetAlreadyCreated",
                        "A delegation set with this caller reference already exists",
                    ));
                }
                let id = format!("N{}", self.host.ids.alnum(20).to_ascii_uppercase());
                let servers: Vec<String> = (1..=4)
                    .map(|i| {
                        format!(
                            "ns-{}.awsdns-{:02}.mcle.test",
                            self.host.ids.alnum(4).to_ascii_lowercase(),
                            i
                        )
                    })
                    .collect();
                let set = json!({"Id": format!("/delegationset/{id}"), "CallerReference": reference,
                    "NameServers": {"NameServer": servers}});
                self.keep(ctx, NS, &id, &set)?;
                Ok(respond(
                    201,
                    "CreateReusableDelegationSetResponse",
                    &json!({ "DelegationSet": set }),
                )
                .with_header(
                    "location",
                    format!("{}/2013-04-01/delegationset/{id}", ctx.public_base_url),
                ))
            }
            "GetReusableDelegationSet" => Ok(respond(
                200,
                "GetReusableDelegationSetResponse",
                &json!({ "DelegationSet": get()? }),
            )),
            "DeleteReusableDelegationSet" => {
                let set = get()?;
                if self
                    .zones_of(ctx)
                    .iter()
                    .any(|z| z["DelegationSetId"] == set["Id"])
                {
                    return Err(conflict(
                        "DelegationSetInUse",
                        "The delegation set is in use by a hosted zone",
                    ));
                }
                self.forget(ctx, NS, id);
                Ok(respond(
                    200,
                    "DeleteReusableDelegationSetResponse",
                    &json!({}),
                ))
            }
            _ => Ok(respond(
                200,
                "ListReusableDelegationSetsResponse",
                &json!({"DelegationSets": {"DelegationSet": self.all(ctx, NS)},
                    "Marker": "", "IsTruncated": false, "MaxItems": "100"}),
            )),
        }
    }

    pub(crate) fn delegation_of(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<Value, CloudError> {
        self.one(ctx, "aws-route53-delegationsets", id, "NoSuchDelegationSet")
    }

    fn query_logging(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const NS: &str = "aws-route53-querylogs";
        let get = || self.one(ctx, NS, id, "NoSuchQueryLoggingConfig");
        match name {
            "CreateQueryLoggingConfig" => {
                let req = request(input, name);
                let zone_id =
                    strip_id(req["HostedZoneId"].as_str().unwrap_or_default()).to_string();
                let zone = self.zone(ctx, &zone_id)?;
                let group = req["CloudWatchLogsLogGroupArn"]
                    .as_str()
                    .unwrap_or_default();
                if is_private(&zone) || !group.starts_with("arn:aws:logs:us-east-1:") {
                    return Err(invalid(
                        "InvalidInput",
                        "Query logging takes a public hosted zone and a log group in us-east-1",
                    ));
                }
                if self
                    .all(ctx, NS)
                    .iter()
                    .any(|c| c["HostedZoneId"] == zone_id.as_str())
                {
                    return Err(conflict(
                        "QueryLoggingConfigAlreadyExists",
                        "The hosted zone already has a query logging configuration",
                    ));
                }
                let id = self.host.ids.uuid().to_string();
                let config =
                    json!({"Id": id, "HostedZoneId": zone_id, "CloudWatchLogsLogGroupArn": group});
                self.keep(ctx, NS, &id, &config)?;
                Ok(respond(
                    201,
                    "CreateQueryLoggingConfigResponse",
                    &json!({ "QueryLoggingConfig": config }),
                )
                .with_header(
                    "location",
                    format!("{}/2013-04-01/queryloggingconfig/{id}", ctx.public_base_url),
                ))
            }
            "GetQueryLoggingConfig" => Ok(respond(
                200,
                "GetQueryLoggingConfigResponse",
                &json!({ "QueryLoggingConfig": get()? }),
            )),
            "DeleteQueryLoggingConfig" => {
                get()?;
                self.forget(ctx, NS, id);
                Ok(respond(200, "DeleteQueryLoggingConfigResponse", &json!({})))
            }
            _ => {
                let zone = input.query("hostedzoneid").map(strip_id);
                let found: Vec<Value> = self
                    .all(ctx, NS)
                    .into_iter()
                    .filter(|c| zone.is_none_or(|z| c["HostedZoneId"] == z))
                    .collect();
                Ok(respond(
                    200,
                    "ListQueryLoggingConfigsResponse",
                    &json!({"QueryLoggingConfigs": {"QueryLoggingConfig": found}}),
                ))
            }
        }
    }

    fn vpc(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut zone = self.zone(ctx, id)?;
        let vpc = request(input, name)["VPC"].clone();
        let mut vpcs = items(zone.get("VPCs"), "VPC");
        let at = vpcs.iter().position(|v| v["VPCId"] == vpc["VPCId"]);
        let status = json!({ "ChangeInfo": self.change_info("INSYNC") });
        match name {
            "AssociateVPCWithHostedZone" => {
                if !is_private(&zone) {
                    return Err(invalid(
                        "PublicZoneVPCAssociation",
                        "A VPC cannot be associated with a public hosted zone",
                    ));
                }
                if at.is_none() {
                    vpcs.push(vpc);
                }
            }
            _ => {
                let at = at.ok_or_else(|| {
                    missing(
                        "VPCAssociationNotFound",
                        "The VPC is not associated with the hosted zone",
                    )
                })?;
                if vpcs.len() == 1 {
                    return Err(invalid(
                        "LastVPCAssociation",
                        "The only VPC of a private hosted zone cannot be removed",
                    ));
                }
                vpcs.remove(at);
            }
        }
        zone["VPCs"] = json!({ "VPC": vpcs });
        self.zones
            .put(&ctx.sandbox, &Self::zone_key(ctx, id), &zone)?;
        Ok(respond(200, &format!("{name}Response"), &status))
    }

    /// `None` when `name` is not one of these.
    pub(crate) fn extra(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        let param = |k: &str| input.param(k).unwrap_or_default();
        Some(match name {
            "ListHostedZonesByName" => self.list_by_name(ctx, input),
            "GetHostedZoneCount" => Ok(respond(
                200,
                "GetHostedZoneCountResponse",
                &json!({ "HostedZoneCount": self.zones_of(ctx).len() }),
            )),
            "ListHostedZonesByVPC" => {
                let vpc = input.query("vpcid").unwrap_or_default();
                let found: Vec<Value> = self
                    .zones_of(ctx)
                    .iter()
                    .filter(|z| items(z.get("VPCs"), "VPC").iter().any(|v| v["VPCId"] == vpc))
                    .map(|z| {
                        json!({"HostedZoneId": strip_id(z["HostedZone"]["Id"].as_str().unwrap_or_default()),
                            "Name": z["HostedZone"]["Name"], "Owner": {"OwningAccount": Self::account(ctx)}})
                    })
                    .collect();
                Ok(respond(
                    200,
                    "ListHostedZonesByVPCResponse",
                    &json!({"HostedZoneSummaries": {"HostedZoneSummary": found}, "MaxItems": "100"}),
                ))
            }
            "CreateHealthCheck"
            | "GetHealthCheck"
            | "ListHealthChecks"
            | "UpdateHealthCheck"
            | "DeleteHealthCheck"
            | "GetHealthCheckCount" => self.health_check(ctx, name, param("HealthCheckId"), input),
            "CreateReusableDelegationSet"
            | "GetReusableDelegationSet"
            | "ListReusableDelegationSets"
            | "DeleteReusableDelegationSet" => self.delegation_set(ctx, name, param("Id"), input),
            "CreateQueryLoggingConfig"
            | "GetQueryLoggingConfig"
            | "ListQueryLoggingConfigs"
            | "DeleteQueryLoggingConfig" => self.query_logging(ctx, name, param("Id"), input),
            "AssociateVPCWithHostedZone" | "DisassociateVPCFromHostedZone" => {
                self.vpc(ctx, name, param("HostedZoneId"), input)
            }
            "GetAccountLimit" => {
                let kind = param("Type");
                let count = match kind {
                    "MAX_HOSTED_ZONES_BY_OWNER" => (500, self.zones_of(ctx).len()),
                    "MAX_HEALTH_CHECKS_BY_OWNER" => {
                        (200, self.all(ctx, "aws-route53-healthchecks").len())
                    }
                    _ => (100, self.all(ctx, "aws-route53-delegationsets").len()),
                };
                Ok(respond(
                    200,
                    "GetAccountLimitResponse",
                    &json!({"Limit": {"Type": kind, "Value": count.0}, "Count": count.1}),
                ))
            }
            "GetHostedZoneLimit" => {
                let zone = param("HostedZoneId");
                let kind = param("Type");
                self.zone(ctx, zone).map(|z| {
                    let (limit, count) = match kind {
                        "MAX_VPCS_ASSOCIATED_BY_ZONE" => (300, items(z.get("VPCs"), "VPC").len()),
                        _ => (10_000, self.record_sets(ctx, zone).len()),
                    };
                    respond(
                        200,
                        "GetHostedZoneLimitResponse",
                        &json!({"Limit": {"Type": kind, "Value": limit}, "Count": count}),
                    )
                })
            }
            _ => return None,
        })
    }
}
