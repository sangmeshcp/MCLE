#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::{digits, ts};
use mcle_engine_crud::CrudEngine;
use mcle_engine_dns::{DnsEngine, RecordSet};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const ZONE: &str = "dns_zone";
const RRSET: &str = "dns_rrset";
const CHANGE: &str = "dns_change";

/// Cloud DNS managed zones, record sets and changes. A new zone carries its SOA and NS sets.
pub struct Dns {
    engine: CrudEngine,
    dns: DnsEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Dns {
        engine: CrudEngine::new(host),
        dns: DnsEngine::new(host),
        host: host.clone(),
    })
}

fn error(kind: ErrorKind, reason: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(reason)
}

fn name_servers(zone_id: &str) -> Vec<String> {
    let shard = zone_id.bytes().last().map_or(1, |b| (b % 9) + 1);
    ["a", "b", "c", "d"]
        .iter()
        .map(|l| format!("ns-cloud-{l}{shard}.googledomains.com."))
        .collect()
}

fn rrset_key(zone: &str, name: &str, ty: &str) -> String {
    format!("{zone}/rrsets/{name}/{ty}")
}

impl Dns {
    /// Publishes every managed zone to the DNS server and drops deleted ones.
    fn publish(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let zones = self.engine.list(sb, ZONE, "");
        let keys: Vec<String> = zones.iter().map(|z| format!("gcp/{}", z.id)).collect();
        for (k, _) in self.dns.zones(sb) {
            if k.starts_with("gcp/") && !keys.contains(&k) {
                self.dns.delete_zone(sb, &k);
            }
        }
        for (z, key) in zones.iter().zip(keys) {
            let records = self
                .rrsets(ctx, &z.id)
                .iter()
                .filter_map(|r| {
                    let b = &r.body;
                    let ttl = b["ttl"]
                        .as_u64()
                        .and_then(|t| u32::try_from(t).ok())
                        .unwrap_or(300);
                    let values = b["rrdatas"]
                        .as_array()?
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect();
                    Some(RecordSet::new(
                        b["name"].as_str()?,
                        b["type"].as_str()?,
                        ttl,
                        values,
                    ))
                })
                .collect();
            self.dns.put_zone(
                sb,
                &key,
                z.body["dnsName"].as_str().unwrap_or_default(),
                z.body["visibility"] == "private",
                records,
            )?;
        }
        Ok(())
    }

    fn zone(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        let key = format!(
            "projects/{}/managedZones/{}",
            input.param("project").unwrap_or_default(),
            input.param("managedZone").unwrap_or_default()
        );
        self.engine.get(&ctx.sandbox, ZONE, &key).ok_or_else(|| {
            error(
                ErrorKind::NotFound,
                "notFound",
                format!(
                    "The 'parameters.managedZone' resource named '{}' does not exist.",
                    input.param("managedZone").unwrap_or_default()
                ),
            )
        })
    }

    fn rrsets(&self, ctx: &RequestContext, zone: &str) -> Vec<CrudRecord> {
        let parent = format!("{zone}/rrsets/");
        let mut v: Vec<_> = self
            .engine
            .list(&ctx.sandbox, RRSET, &parent)
            .into_iter()
            .filter(|r| r.parent == parent)
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    fn put_rrset(&self, ctx: &RequestContext, zone: &str, set: &Value) -> Result<(), CloudError> {
        let (name, ty) = (
            set["name"].as_str().unwrap_or_default(),
            set["type"].as_str().unwrap_or_default(),
        );
        let mut body = set.clone();
        body["kind"] = json!("dns#resourceRecordSet");
        let key = rrset_key(zone, name, ty);
        match self.engine.get(&ctx.sandbox, RRSET, &key) {
            Some(r) => {
                self.engine.replace(&ctx.sandbox, r, body)?;
            }
            None => {
                let t = CrudTarget {
                    id: key,
                    name: format!("{name}/{ty}"),
                    parent: format!("{zone}/rrsets/"),
                };
                self.engine.create(&ctx.sandbox, RRSET, &t, body)?;
            }
        }
        Ok(())
    }

    fn create_zone(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let project = input.param("project").unwrap_or_default();
        let name = input.body["name"].as_str().unwrap_or_default().to_string();
        let dns_name = input.body["dnsName"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if !dns_name.ends_with('.') {
            return Err(error(
                ErrorKind::InvalidArgument,
                "invalidDnsName",
                format!("Invalid value for 'entity.managedZone.dnsName': '{dns_name}'"),
            ));
        }
        let key = format!("projects/{project}/managedZones/{name}");
        let id = digits(&self.host, 19);
        let mut body = input.body.clone();
        body["kind"] = json!("dns#managedZone");
        body["id"] = json!(id);
        body["creationTime"] = json!(ts(self.host.clock.now()));
        body["nameServers"] = json!(name_servers(&id));
        if body["visibility"].is_null() {
            body["visibility"] = json!("public");
        }
        if body["visibility"] == "public" {
            body.as_object_mut()
                .map(|o| o.remove("privateVisibilityConfig"));
        }
        if body["description"].is_null() {
            body["description"] = json!("");
        }
        let t = CrudTarget {
            id: key.clone(),
            name: name.clone(),
            parent: format!("projects/{project}/managedZones/"),
        };
        let rec = self
            .engine
            .create(&ctx.sandbox, ZONE, &t, body)?
            .ok_or_else(|| {
                error(
                    ErrorKind::Conflict,
                    "alreadyExists",
                    format!("The resource 'entity.managedZone' named '{name}' already exists"),
                )
            })?;
        let ns = name_servers(&id);
        self.put_rrset(
            ctx,
            &key,
            &json!({"name": dns_name, "type": "SOA", "ttl": 21600,
                    "rrdatas": [format!("{} cloud-dns-hostmaster.google.com. 1 21600 3600 259200 300", ns[0])]}),
        )?;
        self.put_rrset(
            ctx,
            &key,
            &json!({"name": dns_name, "type": "NS", "ttl": 21600, "rrdatas": ns}),
        )?;
        Ok(rec.body)
    }

    fn change(
        &self,
        ctx: &RequestContext,
        zone: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let additions = input.body["additions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let deletions = input.body["deletions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for d in &deletions {
            let key = rrset_key(
                zone,
                d["name"].as_str().unwrap_or_default(),
                d["type"].as_str().unwrap_or_default(),
            );
            if self.engine.get(&ctx.sandbox, RRSET, &key).is_none() {
                return Err(error(
                    ErrorKind::NotFound,
                    "notFound",
                    format!(
                        "The 'entity.change.deletions[{}]' resource named '{}' does not exist.",
                        d["name"], d["type"]
                    ),
                ));
            }
        }
        for a in &additions {
            let key = rrset_key(
                zone,
                a["name"].as_str().unwrap_or_default(),
                a["type"].as_str().unwrap_or_default(),
            );
            let replaced = deletions
                .iter()
                .any(|d| d["name"] == a["name"] && d["type"] == a["type"]);
            if !replaced && self.engine.get(&ctx.sandbox, RRSET, &key).is_some() {
                return Err(error(
                    ErrorKind::Conflict,
                    "alreadyExists",
                    format!(
                        "The resource 'entity.change.additions[{}]' named '{} ({})' already exists",
                        0,
                        a["name"].as_str().unwrap_or_default(),
                        a["type"].as_str().unwrap_or_default()
                    ),
                ));
            }
        }
        for d in &deletions {
            let key = rrset_key(
                zone,
                d["name"].as_str().unwrap_or_default(),
                d["type"].as_str().unwrap_or_default(),
            );
            self.engine.delete(&ctx.sandbox, RRSET, &key);
        }
        for a in &additions {
            self.put_rrset(ctx, zone, a)?;
        }
        let n = self
            .engine
            .list(&ctx.sandbox, CHANGE, &format!("{zone}/changes/"))
            .len()
            + 1;
        let body = json!({
            "kind": "dns#change",
            "id": n.to_string(),
            "startTime": ts(self.host.clock.now()),
            "status": "done",
            "additions": additions,
            "deletions": deletions,
        });
        let t = CrudTarget {
            id: format!("{zone}/changes/{n}"),
            name: n.to_string(),
            parent: format!("{zone}/changes/"),
        };
        self.engine.create(&ctx.sandbox, CHANGE, &t, body.clone())?;
        Ok(body)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        if op == "managedZones.create" {
            return Ok(OpOutput::json(self.create_zone(ctx, input)?));
        }
        if op == "managedZones.list" {
            let prefix = format!(
                "projects/{}/managedZones/",
                input.param("project").unwrap_or_default()
            );
            let zones: Vec<Value> = self
                .engine
                .list(sb, ZONE, &prefix)
                .into_iter()
                .map(|r| r.body)
                .filter(|z| input.query("dnsName").is_none_or(|d| z["dnsName"] == d))
                .collect();
            return Ok(OpOutput::json(
                json!({"kind": "dns#managedZonesListResponse", "managedZones": zones}),
            ));
        }
        let zone = self.zone(ctx, input)?;
        let key = zone.id.clone();
        Ok(OpOutput::json(match op {
            "managedZones.get" => zone.body,
            "managedZones.patch" | "managedZones.update" => {
                let mut body = zone.body.clone();
                for (k, v) in input.body.as_object().into_iter().flatten() {
                    if !matches!(
                        k.as_str(),
                        "id" | "name" | "dnsName" | "nameServers" | "creationTime" | "kind"
                    ) {
                        body[k] = v.clone();
                    }
                }
                self.engine.replace(sb, zone, body)?;
                json!({"kind": "dns#operation", "id": self.host.ids.hex(8), "status": "done", "type": "UPDATE"})
            }
            "managedZones.delete" => {
                let blocking = self.rrsets(ctx, &key).iter().any(|r| {
                    !matches!(r.body["type"].as_str(), Some("SOA" | "NS"))
                        || r.body["name"] != zone.body["dnsName"]
                });
                if blocking {
                    return Err(error(
                        ErrorKind::Conflict,
                        "containerNotEmpty",
                        format!(
                            "The resource named '{}' cannot be deleted because it is not empty",
                            zone.name
                        ),
                    ));
                }
                for r in self.rrsets(ctx, &key) {
                    self.engine.delete(sb, RRSET, &r.id);
                }
                self.engine.delete(sb, ZONE, &key);
                return Ok(OpOutput::empty(204));
            }
            "resourceRecordSets.list" => {
                let sets: Vec<Value> = self
                    .rrsets(ctx, &key)
                    .into_iter()
                    .map(|r| r.body)
                    .filter(|s| input.query("name").is_none_or(|n| s["name"] == n))
                    .filter(|s| input.query("type").is_none_or(|t| s["type"] == t))
                    .collect();
                json!({"kind": "dns#resourceRecordSetsListResponse", "rrsets": sets})
            }
            "resourceRecordSets.create" => {
                let k = rrset_key(
                    &key,
                    input.body["name"].as_str().unwrap_or_default(),
                    input.body["type"].as_str().unwrap_or_default(),
                );
                if self.engine.get(sb, RRSET, &k).is_some() {
                    return Err(error(
                        ErrorKind::Conflict,
                        "alreadyExists",
                        "The resource record set already exists",
                    ));
                }
                self.put_rrset(ctx, &key, &input.body)?;
                self.engine
                    .get(sb, RRSET, &k)
                    .map(|r| r.body)
                    .unwrap_or_default()
            }
            "resourceRecordSets.get" | "resourceRecordSets.patch" | "resourceRecordSets.delete" => {
                let k = rrset_key(
                    &key,
                    input.param("name").unwrap_or_default(),
                    input.param("type").unwrap_or_default(),
                );
                let rec = self.engine.get(sb, RRSET, &k).ok_or_else(|| {
                    error(
                        ErrorKind::NotFound,
                        "notFound",
                        format!(
                            "The 'parameters.name' resource named '{}' does not exist.",
                            input.param("name").unwrap_or_default()
                        ),
                    )
                })?;
                match op {
                    "resourceRecordSets.get" => rec.body,
                    "resourceRecordSets.delete" => {
                        self.engine.delete(sb, RRSET, &k);
                        json!({})
                    }
                    _ => {
                        let mut body = rec.body.clone();
                        for f in ["ttl", "rrdatas", "routingPolicy", "signatureRrdatas"] {
                            if let Some(v) = input.body.get(f) {
                                body[f] = v.clone();
                            }
                        }
                        self.engine.replace(sb, rec, body)?.body
                    }
                }
            }
            "changes.create" => self.change(ctx, &key, input)?,
            "changes.get" => {
                let id = format!(
                    "{key}/changes/{}",
                    input.param("changeId").unwrap_or_default()
                );
                self.engine
                    .get(sb, CHANGE, &id)
                    .ok_or_else(|| {
                        error(
                            ErrorKind::NotFound,
                            "notFound",
                            "The 'parameters.changeId' resource does not exist.",
                        )
                    })?
                    .body
            }
            "changes.list" => {
                let changes: Vec<Value> = self
                    .engine
                    .list(sb, CHANGE, &format!("{key}/changes/"))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"kind": "dns#changesListResponse", "changes": changes})
            }
            _ => return Err(CloudError::not_implemented("dns", op)),
        }))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Dns {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let out = self.handle(ctx, meta.name, &input)?;
        if input.method != "GET" {
            self.publish(ctx)?;
        }
        Ok(out)
    }
}
