//! RDS Proxy: proxies, their default target group, targets and extra endpoints. The control
//! plane only; no connections are pooled or forwarded.

use crate::extras::page;
use crate::more::untagged;
use crate::*;

pub(crate) const PROXY: Kind = Kind {
    ty: "db-proxy",
    id_field: "DBProxyName",
    arn_field: "DBProxyArn",
    arn_segment: "db-proxy",
    not_found: "DBProxyNotFoundFault",
    exists: "DBProxyAlreadyExistsFault",
};
pub(crate) const PROXY_ENDPOINT: Kind = Kind {
    ty: "db-proxy-endpoint",
    id_field: "DBProxyEndpointName",
    arn_field: "DBProxyEndpointArn",
    arn_segment: "db-proxy-endpoint",
    not_found: "DBProxyEndpointNotFoundFault",
    exists: "DBProxyEndpointAlreadyExistsFault",
};

const POOL: [&str; 5] = [
    "MaxConnectionsPercent",
    "MaxIdleConnectionsPercent",
    "ConnectionBorrowTimeout",
    "SessionPinningFilters",
    "InitQuery",
];

fn default_group_arn(proxy: &Value) -> String {
    str_of(proxy, "DBProxyArn")
        .replace(":db-proxy:", ":target-group:")
        .replacen("prx-", "prx-tg-", 1)
}

fn family_of(engine: &str) -> Option<&'static str> {
    match engine {
        "mysql" | "mariadb" | "aurora-mysql" => Some("MYSQL"),
        "postgres" | "aurora-postgresql" => Some("POSTGRESQL"),
        e if e.starts_with("sqlserver") => Some("SQLSERVER"),
        _ => None,
    }
}

impl Rds {
    /// Stores a resource whose ARN ends in a generated id, not in its name.
    fn insert_with_id(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        prefix: &str,
        name: &str,
        body: Value,
        b: &Value,
    ) -> Result<Value, CloudError> {
        self.insert(ctx, kind, name, body, b)?;
        let rec = self.find(ctx, kind, name)?;
        let mut body = rec.body.clone();
        let id = format!("{prefix}-{}", self.host.ids.alnum(17).to_ascii_lowercase());
        body[kind.arn_field] = json!(Self::arn(ctx, kind, &id));
        self.update(ctx, rec, body)
    }

    fn proxy_view(v: Value) -> Value {
        untagged(public(v))
    }

    pub(crate) fn proxies(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "DBProxyName");
        match op {
            "CreateDBProxy" => {
                let family = str_of(b, "EngineFamily");
                if !matches!(family, "MYSQL" | "POSTGRESQL" | "SQLSERVER") {
                    return Err(invalid(format!("Invalid EngineFamily: {family}")));
                }
                let subnets = strings(b.get("VpcSubnetIds"));
                if subnets.len() < 2 {
                    return Err(fault(
                        "InvalidSubnet",
                        400,
                        "A DB proxy needs subnets in at least two Availability Zones.",
                    ));
                }
                let scheme = opt_str(b, "DefaultAuthScheme").unwrap_or("NONE");
                let auth = items(b.get("Auth"));
                if auth.is_empty() && scheme == "NONE" {
                    return Err(invalid(
                        "Auth is required unless DefaultAuthScheme is IAM_AUTH.",
                    ));
                }
                let idle = int_of(b, "IdleClientTimeout").unwrap_or(1800);
                if !(1..=28800).contains(&idle) {
                    return Err(invalid("IdleClientTimeout must be between 1 and 28800."));
                }
                let (vpc, _) = self.subnets(ctx, &subnets);
                let (_, region) = account_region(ctx);
                let lower = name.to_ascii_lowercase();
                let groups = strings(b.get("VpcSecurityGroupIds"));
                let body = json!({
                    "Status": "available", "EngineFamily": family, "VpcId": vpc,
                    "VpcSecurityGroupIds": if groups.is_empty() { vec!["sg-default".to_string()] } else { groups },
                    "VpcSubnetIds": subnets, "DefaultAuthScheme": scheme, "Auth": auth,
                    "RoleArn": b["RoleArn"],
                    "Endpoint": format!("{lower}.proxy-{}.{region}.rds.amazonaws.com", self.suffix()),
                    "RequireTLS": bool_of(b, "RequireTLS").unwrap_or(false),
                    "IdleClientTimeout": idle,
                    "DebugLogging": bool_of(b, "DebugLogging").unwrap_or(false),
                    "CreatedDate": self.now(), "UpdatedDate": self.now(),
                    "_targets": [],
                    "_pool": {"MaxConnectionsPercent": 100, "MaxIdleConnectionsPercent": 50,
                              "ConnectionBorrowTimeout": 120, "SessionPinningFilters": []},
                });
                let v = self.insert_with_id(ctx, PROXY, "prx", name, body, b)?;
                Ok(json!({ "DBProxy": untagged(v) }))
            }
            "DeleteDBProxy" => {
                let mut body = self.remove(ctx, PROXY, name)?;
                for e in self.all(ctx, PROXY_ENDPOINT) {
                    if e.body["DBProxyName"] == body["DBProxyName"] {
                        self.engine.delete(&ctx.sandbox, PROXY_ENDPOINT.ty, &e.id);
                    }
                }
                body["Status"] = json!("deleting");
                Ok(json!({ "DBProxy": Self::proxy_view(body) }))
            }
            _ => {
                let list = self.describe(ctx, PROXY, opt_str(b, "DBProxyName"), |_| true)?;
                page(
                    list.into_iter().map(untagged).collect(),
                    "DBProxies",
                    b,
                    100,
                )
            }
        }
    }

    fn target_group_view(proxy: &Value) -> Value {
        json!({
            "DBProxyName": proxy["DBProxyName"], "TargetGroupName": "default",
            "TargetGroupArn": default_group_arn(proxy), "IsDefault": true, "Status": "available",
            "ConnectionPoolConfig": proxy["_pool"],
            "CreatedDate": proxy["CreatedDate"], "UpdatedDate": proxy["UpdatedDate"],
        })
    }

    fn target_group(b: &Value) -> Result<(), CloudError> {
        match opt_str(b, "TargetGroupName") {
            None | Some("default") => Ok(()),
            Some(other) => Err(fault(
                "DBProxyTargetGroupNotFoundFault",
                404,
                format!("Target group {other} not found."),
            )),
        }
    }

    /// The targets a client sees: each registered instance or cluster, a cluster with its
    /// members.
    fn targets_view(&self, ctx: &RequestContext, proxy: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        let healthy = json!({"State": "AVAILABLE"});
        for t in items(proxy.get("_targets")) {
            let id = str_of(&t, "id");
            if t["type"] == "RDS_INSTANCE" {
                if let Some(i) = self.get(ctx, INSTANCE, id) {
                    out.push(json!({
                        "TargetArn": i.body["DBInstanceArn"], "Type": "RDS_INSTANCE",
                        "RdsResourceId": i.body["DBInstanceIdentifier"],
                        "Endpoint": i.body["Endpoint"]["Address"], "Port": i.body["Endpoint"]["Port"],
                        "TargetHealth": healthy,
                    }));
                }
            } else if let Some(c) = self.get(ctx, CLUSTER, id) {
                out.push(json!({
                    "TargetArn": c.body["DBClusterArn"], "Type": "TRACKED_CLUSTER",
                    "RdsResourceId": c.body["DBClusterIdentifier"],
                }));
                for m in items(c.body.get("DBClusterMembers")) {
                    if let Some(i) = self.get(ctx, INSTANCE, str_of(&m, "DBInstanceIdentifier")) {
                        out.push(json!({
                            "TargetArn": i.body["DBInstanceArn"], "Type": "RDS_INSTANCE",
                            "RdsResourceId": i.body["DBInstanceIdentifier"],
                            "TrackedClusterId": c.body["DBClusterIdentifier"],
                            "Endpoint": i.body["Endpoint"]["Address"], "Port": i.body["Endpoint"]["Port"],
                            "Role": if m["IsClusterWriter"] == true { "READ_WRITE" } else { "READ_ONLY" },
                            "TargetHealth": healthy,
                        }));
                    }
                }
            }
        }
        out
    }

    pub(crate) fn proxy_targets(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let rec = self.find(ctx, PROXY, str_of(b, "DBProxyName"))?;
        Self::target_group(b)?;
        let mut body = rec.body.clone();
        match op {
            "DescribeDBProxyTargetGroups" => {
                page(vec![Self::target_group_view(&body)], "TargetGroups", b, 100)
            }
            "DescribeDBProxyTargets" => page(self.targets_view(ctx, &body), "Targets", b, 100),
            "ModifyDBProxyTargetGroup" => {
                if opt_str(b, "NewName").is_some_and(|n| n != "default") {
                    return Err(invalid("The default target group cannot be renamed."));
                }
                if let Some(c) = b.get("ConnectionPoolConfig") {
                    for k in POOL {
                        let v = match (k, c.get(k)) {
                            (_, None | Some(Value::Null)) => continue,
                            ("SessionPinningFilters", v) => json!(strings(v)),
                            ("InitQuery", Some(v)) => v.clone(),
                            (_, _) => json!(int_of(c, k)
                                .ok_or_else(|| invalid(format!("{k} must be a number.")))?),
                        };
                        body["_pool"][k] = v;
                    }
                }
                let pct = |k: &str| body["_pool"][k].as_i64().unwrap_or(0);
                if !(1..=100).contains(&pct("MaxConnectionsPercent"))
                    || !(0..=pct("MaxConnectionsPercent"))
                        .contains(&pct("MaxIdleConnectionsPercent"))
                {
                    return Err(invalid("The connection pool percentages are out of range."));
                }
                body["UpdatedDate"] = json!(self.now());
                let view = Self::target_group_view(&body);
                self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "DBProxyTargetGroup": view }))
            }
            _ => {
                let family = str_of(&body, "EngineFamily").to_string();
                let mut wanted = Vec::new();
                for (key, kind, ty) in [
                    ("DBInstanceIdentifiers", INSTANCE, "RDS_INSTANCE"),
                    ("DBClusterIdentifiers", CLUSTER, "TRACKED_CLUSTER"),
                ] {
                    for id in strings(b.get(key)) {
                        wanted.push((kind, ty, id.to_ascii_lowercase()));
                    }
                }
                if wanted.is_empty() {
                    return Err(invalid(
                        "A DB instance or DB cluster identifier is required.",
                    ));
                }
                let mut targets = items(body.get("_targets"));
                if op == "RegisterDBProxyTargets" {
                    for (kind, ty, id) in &wanted {
                        let found = self.find(ctx, *kind, id)?.body;
                        if family_of(str_of(&found, "Engine")) != Some(family.as_str()) {
                            return Err(invalid(format!(
                                "{id} is not of the proxy's engine family {family}."
                            )));
                        }
                        if targets
                            .iter()
                            .any(|t| t["id"] == id.as_str() && t["type"] == *ty)
                        {
                            return Err(fault(
                                "DBProxyTargetAlreadyRegisteredFault",
                                400,
                                format!("{id} is already registered."),
                            ));
                        }
                        targets.push(json!({"type": ty, "id": id}));
                    }
                } else {
                    for (_, ty, id) in &wanted {
                        let at = targets
                            .iter()
                            .position(|t| t["id"] == id.as_str() && t["type"] == *ty);
                        let Some(at) = at else {
                            return Err(fault(
                                "DBProxyTargetNotFoundFault",
                                404,
                                format!("{id} is not a target of the proxy."),
                            ));
                        };
                        targets.remove(at);
                    }
                }
                body["_targets"] = json!(targets);
                let view = self.targets_view(ctx, &body);
                self.engine.replace(&ctx.sandbox, rec, body)?;
                if op == "RegisterDBProxyTargets" {
                    let added: Vec<Value> = view
                        .into_iter()
                        .filter(|t| {
                            wanted.iter().any(|(_, _, id)| {
                                t["RdsResourceId"] == id.as_str()
                                    || t["TrackedClusterId"] == id.as_str()
                            })
                        })
                        .collect();
                    Ok(json!({ "DBProxyTargets": added }))
                } else {
                    Ok(json!({}))
                }
            }
        }
    }

    pub(crate) fn proxy_endpoints(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "DBProxyEndpointName");
        match op {
            "CreateDBProxyEndpoint" => {
                let proxy = self.find(ctx, PROXY, str_of(b, "DBProxyName"))?.body;
                let subnets = strings(b.get("VpcSubnetIds"));
                if subnets.len() < 2 {
                    return Err(fault(
                        "InvalidSubnet",
                        400,
                        "A DB proxy endpoint needs subnets in at least two Availability Zones.",
                    ));
                }
                let role = opt_str(b, "TargetRole").unwrap_or("READ_WRITE");
                if !matches!(role, "READ_WRITE" | "READ_ONLY") {
                    return Err(invalid(format!("Invalid TargetRole: {role}")));
                }
                let (vpc, _) = self.subnets(ctx, &subnets);
                let (_, region) = account_region(ctx);
                let lower = name.to_ascii_lowercase();
                let groups = strings(b.get("VpcSecurityGroupIds"));
                let body = json!({
                    "DBProxyName": proxy["DBProxyName"], "Status": "available", "VpcId": vpc,
                    "VpcSecurityGroupIds": if groups.is_empty() { vec!["sg-default".to_string()] } else { groups },
                    "VpcSubnetIds": subnets, "TargetRole": role, "IsDefault": false,
                    "Endpoint": format!("{lower}.endpoint.proxy-{}.{region}.rds.amazonaws.com", self.suffix()),
                    "CreatedDate": self.now(),
                });
                let v = self.insert_with_id(ctx, PROXY_ENDPOINT, "prx-endpoint", name, body, b)?;
                Ok(json!({ "DBProxyEndpoint": untagged(v) }))
            }
            "DeleteDBProxyEndpoint" => {
                let mut body = self.remove(ctx, PROXY_ENDPOINT, name)?;
                body["Status"] = json!("deleting");
                Ok(json!({ "DBProxyEndpoint": Self::proxy_view(body) }))
            }
            _ => {
                let proxy = opt_str(b, "DBProxyName").map(str::to_ascii_lowercase);
                let list = self.describe(
                    ctx,
                    PROXY_ENDPOINT,
                    opt_str(b, "DBProxyEndpointName"),
                    |e| proxy.as_deref().is_none_or(|p| e["DBProxyName"] == p),
                )?;
                page(
                    list.into_iter().map(untagged).collect(),
                    "DBProxyEndpoints",
                    b,
                    100,
                )
            }
        }
    }
}
