//! Services, which say what DNS records their instances get.

use crate::{arn, error, invalid, listing, location, matches, tags_of, text, CloudMap, Record};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

fn dns_records(v: &Value) -> Result<Vec<Value>, CloudError> {
    let list = v.as_array().filter(|l| !l.is_empty() && l.len() <= 10);
    let list = list.ok_or_else(|| invalid("DnsRecords takes 1 to 10 records"))?;
    let mut types = Vec::new();
    for r in list {
        let kind = text(&r["Type"]);
        if !["A", "AAAA", "SRV", "CNAME"].contains(&kind) || types.contains(&kind) {
            return Err(invalid("a record type is A, AAAA, SRV or CNAME, each once"));
        }
        if r["TTL"].as_u64().is_none_or(|t| t > i32::MAX as u64) {
            return Err(invalid("a record needs a TTL"));
        }
        types.push(kind);
    }
    if types.contains(&"CNAME") && types.len() > 1 {
        return Err(invalid("CNAME cannot be combined with other record types"));
    }
    Ok(list.clone())
}

impl CloudMap {
    pub(crate) fn service(
        &self,
        ctx: &RequestContext,
        named: &Value,
    ) -> Result<(String, Record), CloudError> {
        let named = text(named);
        let id = named.rsplit('/').next().unwrap_or_default();
        self.get(ctx, "service", id)
            .filter(|r| !named.starts_with("arn:") || r.view["Arn"] == named)
            .map(|r| (id.to_string(), r))
            .ok_or_else(|| error("ServiceNotFound", format!("service {named} was not found")))
    }

    pub(crate) async fn create_service(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = text(&b["Name"]);
        if name.is_empty()
            || name.len() > 127
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        {
            return Err(invalid(format!("{name:?} is not a valid service name")));
        }
        let tags = tags_of(&b["Tags"])?;
        let _guard = self.lock.lock().await;
        let dns = &b["DnsConfig"];
        let named = match &b["NamespaceId"] {
            Value::Null => &dns["NamespaceId"],
            v => v,
        };
        let (namespace, parent) = self.namespace(ctx, named)?;
        let http = parent.view["Type"] == "HTTP";
        let request = b["CreatorRequestId"].as_str();
        if let Some((id, r)) = self.all(ctx, "service").into_iter().find(|(_, r)| {
            r.view["NamespaceId"] == namespace.as_str()
                && text(&r.view["Name"]).eq_ignore_ascii_case(name)
        }) {
            if request.is_some() && r.view["CreatorRequestId"].as_str() == request {
                return Ok(json!({ "Service": r.view }));
            }
            return Err(error(
                "ServiceAlreadyExists",
                format!("service {name} already exists as {id}"),
            ));
        }
        let http_only = match b["Type"].as_str() {
            None => false,
            Some("HTTP") => true,
            Some(other) => return Err(invalid(format!("Type is HTTP, not {other}"))),
        };
        let records = match dns.is_null() {
            true => None,
            false if http => return Err(invalid("an HTTP namespace takes no DnsConfig")),
            false if http_only => return Err(invalid("a service of Type HTTP takes no DnsConfig")),
            false => Some(dns_records(&dns["DnsRecords"])?),
        };
        let routing = dns["RoutingPolicy"].as_str().unwrap_or("MULTIVALUE");
        if !["MULTIVALUE", "WEIGHTED"].contains(&routing) {
            return Err(invalid("RoutingPolicy is MULTIVALUE or WEIGHTED"));
        }
        if routing != "WEIGHTED" && records.iter().flatten().any(|r| r["Type"] == "CNAME") {
            return Err(invalid("CNAME records need the WEIGHTED routing policy"));
        }
        let (checked, custom) = (&b["HealthCheckConfig"], &b["HealthCheckCustomConfig"]);
        if !checked.is_null() && !custom.is_null() {
            return Err(invalid(
                "give HealthCheckConfig or HealthCheckCustomConfig, not both",
            ));
        }
        if !checked.is_null() {
            if parent.view["Type"] == "DNS_PRIVATE" {
                return Err(invalid(
                    "a private DNS namespace takes no HealthCheckConfig",
                ));
            }
            if !["HTTP", "HTTPS", "TCP"].contains(&text(&checked["Type"])) {
                return Err(invalid("a health check Type is HTTP, HTTPS or TCP"));
            }
        }
        let id = format!("srv-{}", self.host.ids.alnum(16).to_lowercase());
        let kind = match (http, &records) {
            (true, _) => "HTTP",
            (false, Some(_)) => "DNS_HTTP",
            (false, None) if http_only => "HTTP",
            (false, None) => "DNS",
        };
        let mut view = json!({
            "Id": id, "Arn": arn(ctx, &format!("service/{id}")), "Name": name,
            "NamespaceId": namespace, "Type": kind, "CreateDate": self.now(),
            "ResourceOwner": location(ctx).0, "CreatedByAccount": location(ctx).0,
        });
        if let Some(records) = records {
            view["DnsConfig"] = json!({
                "NamespaceId": namespace, "RoutingPolicy": routing, "DnsRecords": records,
            });
        }
        for member in [
            "Description",
            "CreatorRequestId",
            "HealthCheckConfig",
            "HealthCheckCustomConfig",
        ] {
            if !b[member].is_null() {
                view[member] = b[member].clone();
            }
        }
        if !custom.is_null() {
            view["HealthCheckCustomConfig"] = json!({"FailureThreshold": 1});
        }
        let record = Record { view, tags };
        self.put(ctx, "service", &id, &record)?;
        Ok(json!({ "Service": record.view }))
    }

    fn counted(&self, ctx: &RequestContext, id: &str, mut view: Value) -> Value {
        view["InstanceCount"] = json!(self.instances(ctx, id).len());
        view
    }

    pub(crate) fn get_service(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (id, r) = self.service(ctx, &b["Id"])?;
        Ok(json!({ "Service": self.counted(ctx, &id, r.view) }))
    }

    pub(crate) fn list_services(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let mut found = Vec::new();
        'next: for (id, r) in self.all(ctx, "service") {
            for f in b["Filters"].as_array().into_iter().flatten() {
                let value = match text(&f["Name"]) {
                    "NAMESPACE_ID" => text(&r.view["NamespaceId"]),
                    other => return Err(invalid(format!("MCLE does not filter by {other}"))),
                };
                if !matches(f, value)? {
                    continue 'next;
                }
            }
            let mut view = self.counted(ctx, &id, r.view);
            if let Some(o) = view.as_object_mut() {
                o.remove("NamespaceId");
                o.remove("CreatorRequestId");
            }
            found.push((id, view));
        }
        listing(b, "Services", found)
    }

    pub(crate) async fn update_service(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().await;
        let (id, mut r) = self.service(ctx, &b["Id"])?;
        let change = &b["Service"];
        if let Some(d) = change["Description"].as_str() {
            r.view["Description"] = json!(d);
        }
        if !change["DnsConfig"].is_null() {
            let records = dns_records(&change["DnsConfig"]["DnsRecords"])?;
            let types = |v: &[Value]| {
                let mut t: Vec<String> = v.iter().map(|r| text(&r["Type"]).into()).collect();
                t.sort();
                t
            };
            let old = r.view["DnsConfig"]["DnsRecords"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if types(&old) != types(&records) {
                return Err(invalid("only the TTL of existing records can be changed"));
            }
            r.view["DnsConfig"]["DnsRecords"] = Value::Array(records);
        }
        if !change["HealthCheckConfig"].is_null() {
            if !r.view["HealthCheckCustomConfig"].is_null() {
                return Err(invalid("a custom health check cannot be replaced"));
            }
            r.view["HealthCheckConfig"] = change["HealthCheckConfig"].clone();
        }
        self.put(ctx, "service", &id, &r)?;
        for (instance, mut i) in self.instances(ctx, &id) {
            self.sync_records(ctx, &r, &instance, &mut i, true).await?;
        }
        self.operation(ctx, "UPDATE_SERVICE", json!({ "SERVICE": id }))
    }

    pub(crate) async fn delete_service(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().await;
        let (id, _) = self.service(ctx, &b["Id"])?;
        if !self.instances(ctx, &id).is_empty() {
            return Err(error(
                "ResourceInUse",
                format!("service {id} still has instances"),
            ));
        }
        self.delete(ctx, "service", &id);
        Ok(json!({}))
    }
}
