//! Instances, their health, their DNS records and discovery.

use crate::{error, invalid, listing, location, text, CloudMap, Record, Tags};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Map, Value};
use std::net::{Ipv4Addr, Ipv6Addr};

const MAX_INSTANCES: usize = 1000;

/// An instance is stored as its attributes, its health and the record sets it owns.
fn instance_kind(service: &str) -> String {
    format!("instance/{service}")
}

fn attributes(v: &Value) -> Result<Map<String, Value>, CloudError> {
    let map = v
        .as_object()
        .filter(|m| m.len() <= 30)
        .ok_or_else(|| invalid("Attributes takes at most 30 entries"))?;
    for (k, v) in map {
        let v = v.as_str().unwrap_or_default();
        if k.is_empty() || k.len() > 255 || v.len() > 1024 {
            return Err(invalid(format!("attribute {k} is not valid")));
        }
    }
    for refused in ["AWS_ALIAS_DNS_NAME", "AWS_EC2_INSTANCE_ID"] {
        if map.contains_key(refused) {
            return Err(invalid(format!("MCLE does not support {refused}")));
        }
    }
    if let Some(ip) = map.get("AWS_INSTANCE_IPV4") {
        if text(ip).parse::<Ipv4Addr>().is_err() {
            return Err(invalid("AWS_INSTANCE_IPV4 is not an IPv4 address"));
        }
    }
    if let Some(ip) = map.get("AWS_INSTANCE_IPV6") {
        if text(ip).parse::<Ipv6Addr>().is_err() {
            return Err(invalid("AWS_INSTANCE_IPV6 is not an IPv6 address"));
        }
    }
    if let Some(port) = map.get("AWS_INSTANCE_PORT") {
        if text(port).parse::<u16>().is_err() {
            return Err(invalid("AWS_INSTANCE_PORT is not a port"));
        }
    }
    Ok(map.clone())
}

impl CloudMap {
    pub(crate) fn instances(&self, ctx: &RequestContext, service: &str) -> Vec<(String, Record)> {
        self.all(ctx, &instance_kind(service))
    }

    /// The record sets a healthy instance of the service has.
    fn wanted_records(
        &self,
        ctx: &RequestContext,
        service: &Record,
        instance: &str,
        a: &Value,
    ) -> Result<(String, Vec<Value>), CloudError> {
        let Some(records) = service.view["DnsConfig"]["DnsRecords"].as_array() else {
            return Ok((String::new(), Vec::new()));
        };
        let (_, namespace) = self.namespace(ctx, &service.view["NamespaceId"])?;
        let zone = text(&namespace.view["Properties"]["DnsProperties"]["HostedZoneId"]);
        let domain = text(&namespace.view["Name"]);
        let name = match text(&service.view["Name"]) {
            "." => domain.to_string(),
            s => format!("{s}.{domain}"),
        };
        let weighted = service.view["DnsConfig"]["RoutingPolicy"] == "WEIGHTED";
        let set = |name: &str, kind: &str, ttl: &Value, value: String| {
            let mut set = json!({
                "Name": name, "Type": kind, "TTL": ttl, "SetIdentifier": instance,
                "ResourceRecords": {"ResourceRecord": [{"Value": value}]},
            });
            match weighted {
                true => set["Weight"] = json!(1),
                false => set["MultiValueAnswer"] = json!(true),
            }
            set
        };
        let need = |key: &str, kind: &str| {
            a[key]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid(format!("{key} is required for a {kind} record")))
        };
        let mut out = Vec::new();
        for r in records {
            let ttl = &r["TTL"];
            match text(&r["Type"]) {
                "A" => out.push(set(&name, "A", ttl, need("AWS_INSTANCE_IPV4", "A")?)),
                "AAAA" => out.push(set(&name, "AAAA", ttl, need("AWS_INSTANCE_IPV6", "AAAA")?)),
                "CNAME" => out.push(set(
                    &name,
                    "CNAME",
                    ttl,
                    need("AWS_INSTANCE_CNAME", "CNAME")?,
                )),
                _ => {
                    let port = need("AWS_INSTANCE_PORT", "SRV")?;
                    let target = format!("{instance}.{name}");
                    let mut addressed = false;
                    for (key, kind) in [("AWS_INSTANCE_IPV4", "A"), ("AWS_INSTANCE_IPV6", "AAAA")] {
                        if let Some(ip) = a[key].as_str() {
                            // The A or AAAA record of the service name is a different set.
                            out.push(set(&target, kind, ttl, ip.into()));
                            addressed = true;
                        }
                    }
                    if !addressed {
                        return Err(invalid("an SRV record needs an instance address"));
                    }
                    out.push(set(&name, "SRV", ttl, format!("1 1 {port} {target}")));
                }
            }
        }
        Ok((zone.to_string(), out))
    }

    /// Replaces the instance's record sets with what its attributes and health call for.
    pub(crate) async fn sync_records(
        &self,
        ctx: &RequestContext,
        service: &Record,
        instance: &str,
        r: &mut Record,
        present: bool,
    ) -> Result<(), CloudError> {
        let (zone, sets) = match present && r.view["health"] != "UNHEALTHY" {
            true => self.wanted_records(ctx, service, instance, &r.view["attributes"])?,
            false => (text(&r.view["zone"]).to_string(), Vec::new()),
        };
        let old = r.view["records"].as_array().cloned().unwrap_or_default();
        let mut changes: Vec<(&str, Value)> = old.into_iter().map(|s| ("DELETE", s)).collect();
        changes.extend(sets.iter().map(|s| ("CREATE", s.clone())));
        if !zone.is_empty() {
            self.change_records(ctx, &zone, changes).await?;
        }
        r.view["records"] = Value::Array(sets);
        r.view["zone"] = json!(zone);
        let id = text(&service.view["Id"]).to_string();
        if present {
            self.put(ctx, &instance_kind(&id), instance, r)?;
        }
        Ok(())
    }

    fn bump_revision(&self, ctx: &RequestContext, service: &str) -> Result<(), CloudError> {
        let next = self.revision(ctx, service) + 1;
        let record = Record {
            view: json!(next),
            tags: Tags::new(),
        };
        self.put(ctx, "revision", service, &record)
    }

    fn revision(&self, ctx: &RequestContext, service: &str) -> u64 {
        self.get(ctx, "revision", service)
            .and_then(|r| r.view.as_u64())
            .unwrap_or(0)
    }

    pub(crate) async fn register(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let instance = text(&b["InstanceId"]);
        if instance.is_empty()
            || instance.len() > 64
            || !instance
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_/:.@-".contains(&c))
        {
            return Err(invalid(format!("{instance:?} is not a valid instance ID")));
        }
        let attributes = attributes(&b["Attributes"])?;
        let _guard = self.lock.lock().await;
        let (id, service) = self.service(ctx, &b["ServiceId"])?;
        let existing = self.get(ctx, &instance_kind(&id), instance);
        if existing.is_none() && self.instances(ctx, &id).len() >= MAX_INSTANCES {
            return Err(error(
                "ResourceLimitExceeded",
                format!("at most {MAX_INSTANCES} instances"),
            ));
        }
        let health = match attributes.get("AWS_INIT_HEALTH_STATUS").map(text) {
            _ if !service.view["HealthCheckConfig"].is_null() => "UNKNOWN",
            Some("UNHEALTHY") if !service.view["HealthCheckCustomConfig"].is_null() => "UNHEALTHY",
            _ => "HEALTHY",
        };
        let mut r = existing.unwrap_or_default();
        r.view["attributes"] = Value::Object(attributes);
        r.view["health"] = json!(health);
        self.sync_records(ctx, &service, instance, &mut r, true)
            .await?;
        self.bump_revision(ctx, &id)?;
        self.operation(
            ctx,
            "REGISTER_INSTANCE",
            json!({"SERVICE": id, "INSTANCE": instance}),
        )
    }

    fn instance(
        &self,
        ctx: &RequestContext,
        service: &str,
        instance: &str,
    ) -> Result<Record, CloudError> {
        self.get(ctx, &instance_kind(service), instance)
            .ok_or_else(|| {
                error(
                    "InstanceNotFound",
                    format!("instance {instance} was not found in service {service}"),
                )
            })
    }

    pub(crate) async fn deregister(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().await;
        let (id, service) = self.service(ctx, &b["ServiceId"])?;
        let instance = text(&b["InstanceId"]);
        let mut r = self.instance(ctx, &id, instance)?;
        self.sync_records(ctx, &service, instance, &mut r, false)
            .await?;
        self.delete(ctx, &instance_kind(&id), instance);
        self.bump_revision(ctx, &id)?;
        self.operation(
            ctx,
            "DEREGISTER_INSTANCE",
            json!({"SERVICE": id, "INSTANCE": instance}),
        )
    }

    pub(crate) fn get_instance(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (id, _) = self.service(ctx, &b["ServiceId"])?;
        let instance = text(&b["InstanceId"]);
        let r = self.instance(ctx, &id, instance)?;
        Ok(json!({
            "ResourceOwner": location(ctx).0,
            "Instance": {"Id": instance, "Attributes": r.view["attributes"]},
        }))
    }

    pub(crate) fn list_instances(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (id, _) = self.service(ctx, &b["ServiceId"])?;
        let items = self
            .instances(ctx, &id)
            .into_iter()
            .map(|(instance, r)| {
                let v = json!({"Id": instance, "Attributes": r.view["attributes"]});
                (instance, v)
            })
            .collect();
        let mut out = listing(b, "Instances", items)?;
        out["ResourceOwner"] = json!(location(ctx).0);
        Ok(out)
    }

    pub(crate) fn health_status(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (id, _) = self.service(ctx, &b["ServiceId"])?;
        let wanted = b["Instances"].as_array();
        for i in wanted.into_iter().flatten() {
            self.instance(ctx, &id, text(i))?;
        }
        let items = self
            .instances(ctx, &id)
            .into_iter()
            .filter(|(i, _)| wanted.is_none_or(|w| w.iter().any(|x| x == i.as_str())))
            .map(|(i, r)| (i, r.view["health"].clone()))
            .collect();
        let size = b["MaxResults"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
        let after = text(&b["NextToken"]);
        let mut rest = Vec::into_iter(items).filter(|(k, _): &(String, Value)| k.as_str() > after);
        let page: Vec<(String, Value)> = rest.by_ref().take(size).collect();
        let next = rest.next().and(page.last().map(|p| p.0.clone()));
        let mut out = json!({"Status": page.into_iter().collect::<Map<String, Value>>()});
        if let Some(n) = next {
            out["NextToken"] = json!(n);
        }
        Ok(out)
    }

    pub(crate) async fn set_health(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let status = text(&b["Status"]);
        if status != "HEALTHY" && status != "UNHEALTHY" {
            return Err(invalid("Status is HEALTHY or UNHEALTHY"));
        }
        let _guard = self.lock.lock().await;
        let (id, service) = self.service(ctx, &b["ServiceId"])?;
        if service.view["HealthCheckCustomConfig"].is_null() {
            return Err(error(
                "CustomHealthNotFound",
                format!("service {id} has no custom health check"),
            ));
        }
        let instance = text(&b["InstanceId"]);
        let mut r = self.instance(ctx, &id, instance)?;
        r.view["health"] = json!(status);
        self.sync_records(ctx, &service, instance, &mut r, true)
            .await?;
        self.bump_revision(ctx, &id)?;
        Ok(json!({}))
    }

    /// The service a discovery names, by the names of it and its namespace.
    fn discovered(&self, ctx: &RequestContext, b: &Value) -> Result<String, CloudError> {
        let (namespace, service) = (text(&b["NamespaceName"]), text(&b["ServiceName"]));
        let namespaces: Vec<String> = self
            .all(ctx, "namespace")
            .into_iter()
            .filter(|(_, r)| r.view["Name"] == namespace)
            .map(|(id, _)| id)
            .collect();
        if namespaces.is_empty() {
            return Err(error(
                "NamespaceNotFound",
                format!("namespace {namespace} was not found"),
            ));
        }
        self.all(ctx, "service")
            .into_iter()
            .find(|(_, r)| {
                r.view["Name"] == service
                    && namespaces
                        .iter()
                        .any(|n| r.view["NamespaceId"] == n.as_str())
            })
            .map(|(id, _)| id)
            .ok_or_else(|| {
                error(
                    "ServiceNotFound",
                    format!("service {service} was not found"),
                )
            })
    }

    pub(crate) fn discover(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let size = match &b["MaxResults"] {
            Value::Null => 100,
            v => v
                .as_u64()
                .filter(|n| (1..=1000).contains(n))
                .ok_or_else(|| invalid("MaxResults must be between 1 and 1000"))?,
        };
        let id = self.discovered(ctx, b)?;
        let all = self.instances(ctx, &id);
        let has = |r: &Record, query: &Value| {
            query
                .as_object()
                .into_iter()
                .flatten()
                .all(|(k, v)| r.view["attributes"][k] == *v)
        };
        let mut found: Vec<&(String, Record)> = all
            .iter()
            .filter(|(_, r)| has(r, &b["QueryParameters"]))
            .collect();
        // Optional parameters narrow the result only when something matches them.
        let narrowed: Vec<&(String, Record)> = found
            .iter()
            .filter(|(_, r)| has(r, &b["OptionalParameters"]))
            .copied()
            .collect();
        if !narrowed.is_empty() {
            found = narrowed;
        }
        let health = |r: &Record| text(&r.view["health"]).to_string();
        match b["HealthStatus"].as_str().unwrap_or("HEALTHY_OR_ELSE_ALL") {
            "ALL" => {}
            "HEALTHY" => found.retain(|(_, r)| health(r) != "UNHEALTHY"),
            "UNHEALTHY" => found.retain(|(_, r)| health(r) == "UNHEALTHY"),
            "HEALTHY_OR_ELSE_ALL" => {
                if found.iter().any(|(_, r)| health(r) != "UNHEALTHY") {
                    found.retain(|(_, r)| health(r) != "UNHEALTHY");
                }
            }
            other => return Err(invalid(format!("{other} is not a HealthStatus filter"))),
        }
        let instances: Vec<Value> = found
            .into_iter()
            .take(size as usize)
            .map(|(instance, r)| {
                json!({
                    "InstanceId": instance, "NamespaceName": b["NamespaceName"],
                    "ServiceName": b["ServiceName"], "HealthStatus": r.view["health"],
                    "Attributes": r.view["attributes"],
                })
            })
            .collect();
        Ok(json!({"Instances": instances, "InstancesRevision": self.revision(ctx, &id)}))
    }

    pub(crate) fn discover_revision(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let id = self.discovered(ctx, b)?;
        Ok(json!({"InstancesRevision": self.revision(ctx, &id)}))
    }
}
