//! Namespaces: HTTP ones, and DNS ones with a hosted zone.

use crate::{arn, error, invalid, listing, location, matches, tags_of, text, CloudMap, Record};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

const MAX_NAMESPACES: usize = 50;

fn kind_of(v: &Value) -> &str {
    text(&v["Type"])
}

impl CloudMap {
    pub(crate) fn namespace(
        &self,
        ctx: &RequestContext,
        named: &Value,
    ) -> Result<(String, Record), CloudError> {
        let named = text(named);
        let id = named.rsplit('/').next().unwrap_or_default();
        self.get(ctx, "namespace", id)
            .filter(|r| !named.starts_with("arn:") || r.view["Arn"] == named)
            .map(|r| (id.to_string(), r))
            .ok_or_else(|| {
                error(
                    "NamespaceNotFound",
                    format!("namespace {named} was not found"),
                )
            })
    }

    fn with_count(&self, ctx: &RequestContext, mut view: Value) -> Value {
        let count = self
            .all(ctx, "service")
            .iter()
            .filter(|(_, s)| s.view["NamespaceId"] == view["Id"])
            .count();
        view["ServiceCount"] = json!(count);
        view
    }

    pub(crate) async fn create_namespace(
        &self,
        ctx: &RequestContext,
        b: &Value,
        kind: &str,
    ) -> Result<Value, CloudError> {
        let name = text(&b["Name"]);
        let limit = if kind == "HTTP" { 1024 } else { 253 };
        if name.is_empty()
            || name.len() > limit
            || name.starts_with("arn:")
            || !name.bytes().all(|c| c.is_ascii_graphic())
        {
            return Err(invalid(format!("{name:?} is not a valid namespace name")));
        }
        let vpc = match kind {
            "DNS_PRIVATE" => Some(
                Some(text(&b["Vpc"]))
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| invalid("Vpc is required"))?,
            ),
            _ => None,
        };
        let tags = tags_of(&b["Tags"])?;
        let _guard = self.lock.lock().await;
        let request = b["CreatorRequestId"].as_str();
        let all = self.all(ctx, "namespace");
        if let Some((_, r)) = all
            .iter()
            .find(|(_, r)| request.is_some() && r.view["CreatorRequestId"].as_str() == request)
        {
            return Err(error(
                "DuplicateRequest",
                format!("namespace {} was made by this request", text(&r.view["Id"])),
            ));
        }
        if let Some((id, _)) = all.iter().find(|(_, r)| {
            r.view["Name"] == name
                && match kind {
                    // The same name can be private in two VPCs.
                    "DNS_PRIVATE" => kind_of(&r.view) != kind || r.view["Vpc"].as_str() == vpc,
                    _ => true,
                }
        }) {
            return Err(error(
                "NamespaceAlreadyExists",
                format!("namespace {name} already exists as {id}"),
            ));
        }
        if all.len() >= MAX_NAMESPACES {
            return Err(error(
                "ResourceLimitExceeded",
                format!("at most {MAX_NAMESPACES} namespaces"),
            ));
        }
        let id = format!("ns-{}", self.host.ids.alnum(16).to_lowercase());
        let mut properties = json!({"HttpProperties": {"HttpName": name}});
        if kind != "HTTP" {
            let zone = self.create_zone(ctx, name, &id, vpc).await?;
            let ttl = b["Properties"]["DnsProperties"]["SOA"]["TTL"]
                .as_u64()
                .unwrap_or(15);
            properties["DnsProperties"] = json!({"HostedZoneId": zone, "SOA": {"TTL": ttl}});
        }
        let mut view = json!({
            "Id": id, "Arn": arn(ctx, &format!("namespace/{id}")),
            "ResourceOwner": location(ctx).0, "Name": name, "Type": kind,
            "Properties": properties, "CreateDate": self.now(),
        });
        for member in ["Description", "CreatorRequestId"] {
            if let Some(v) = b[member].as_str() {
                view[member] = json!(v);
            }
        }
        if let Some(v) = vpc {
            view["Vpc"] = json!(v);
        }
        self.put(ctx, "namespace", &id, &Record { view, tags })?;
        self.operation(ctx, "CREATE_NAMESPACE", json!({ "NAMESPACE": id }))
    }

    /// `Vpc` is kept to tell private namespaces apart and is not part of the resource.
    fn public_view(&self, ctx: &RequestContext, mut view: Value) -> Value {
        if let Some(o) = view.as_object_mut() {
            o.remove("Vpc");
        }
        self.with_count(ctx, view)
    }

    pub(crate) fn get_namespace(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (_, r) = self.namespace(ctx, &b["Id"])?;
        Ok(json!({ "Namespace": self.public_view(ctx, r.view) }))
    }

    pub(crate) fn list_namespaces(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let mut found = Vec::new();
        'next: for (id, r) in self.all(ctx, "namespace") {
            for f in b["Filters"].as_array().into_iter().flatten() {
                let value = match text(&f["Name"]) {
                    "TYPE" => kind_of(&r.view),
                    "NAME" => text(&r.view["Name"]),
                    "HTTP_NAME" => text(&r.view["Properties"]["HttpProperties"]["HttpName"]),
                    other => return Err(invalid(format!("MCLE does not filter by {other}"))),
                };
                if !matches(f, value)? {
                    continue 'next;
                }
            }
            found.push((id, self.public_view(ctx, r.view)));
        }
        listing(b, "Namespaces", found)
    }

    pub(crate) async fn update_namespace(
        &self,
        ctx: &RequestContext,
        b: &Value,
        kind: &str,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().await;
        let (id, mut r) = self.namespace(ctx, &b["Id"])?;
        if kind_of(&r.view) != kind {
            return Err(invalid(format!("namespace {id} is not of type {kind}")));
        }
        let change = &b["Namespace"];
        if let Some(d) = change["Description"].as_str() {
            r.view["Description"] = json!(d);
        }
        if let Some(ttl) = change["Properties"]["DnsProperties"]["SOA"]["TTL"].as_u64() {
            r.view["Properties"]["DnsProperties"]["SOA"]["TTL"] = json!(ttl);
        }
        self.put(ctx, "namespace", &id, &r)?;
        self.operation(ctx, "UPDATE_NAMESPACE", json!({ "NAMESPACE": id }))
    }

    pub(crate) async fn delete_namespace(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().await;
        let (id, r) = self.namespace(ctx, &b["Id"])?;
        if self
            .all(ctx, "service")
            .iter()
            .any(|(_, s)| s.view["NamespaceId"] == id.as_str())
        {
            return Err(error(
                "ResourceInUse",
                format!("namespace {id} still has services"),
            ));
        }
        let zone = text(&r.view["Properties"]["DnsProperties"]["HostedZoneId"]);
        if !zone.is_empty() {
            self.delete_zone(ctx, zone).await?;
        }
        self.delete(ctx, "namespace", &id);
        self.operation(ctx, "DELETE_NAMESPACE", json!({ "NAMESPACE": id }))
    }
}
