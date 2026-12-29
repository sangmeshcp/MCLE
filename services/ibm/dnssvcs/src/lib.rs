#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod resolvers;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_engine_dns::{DnsEngine, RecordSet};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

static ZONE: Kind = Kind::new("dns.zone", "DNS zone");
static RECORD: Kind = Kind::new("dns.record", "Resource record");
static NETWORK: Kind = Kind::new("dns.permitted_network", "Permitted network");

/// Record types and the `rdata` fields each requires.
const TYPES: [(&str, &[&str]); 7] = [
    ("A", &["ip"]),
    ("AAAA", &["ip"]),
    ("CNAME", &["cname"]),
    ("MX", &["exchange", "preference"]),
    ("PTR", &["ptrdname"]),
    ("SRV", &["priority", "weight", "port", "target"]),
    ("TXT", &["text"]),
];

pub struct DnsSvcs {
    records: Records,
    dns: DnsEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(DnsSvcs {
        records: Records::new(host),
        dns: DnsEngine::new(host),
    })
}

fn bad(msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_code("invalid_request")
}

fn strip(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    v
}

fn page(key: &str, items: Vec<Value>) -> OpOutput {
    let n = items.len();
    OpOutput::json(
        json!({key: items, "offset": 0, "limit": 200, "count": n, "total_count": n,
        "first": {"href": ""}, "last": {"href": ""}}),
    )
}

fn valid_zone(name: &str) -> bool {
    name.contains('.')
        && name.len() <= 253
        && name.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

struct Req<'a> {
    ctx: &'a RequestContext,
    input: &'a OpInput,
    instance: String,
}

impl Req<'_> {
    fn p(&self, k: &str) -> &str {
        self.input.param(k).unwrap_or_default()
    }
}

impl DnsSvcs {
    fn zone(&self, r: &Req) -> Result<Value, CloudError> {
        let id = r.p("dnszone_id");
        self.records
            .find(r.ctx, &ZONE, id)
            .filter(|z| z["instance_id"] == r.instance.as_str())
            .ok_or_else(|| not_found("DNS zone", id))
    }

    fn networks(&self, r: &Req, zone: &str) -> Vec<Value> {
        self.records.children(r.ctx, &NETWORK, "/_zone", zone)
    }

    fn create_zone(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        let name = body["name"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !valid_zone(&name) {
            return Err(bad("name must be a domain name with at least two labels"));
        }
        if ["ibm.com", "softlayer.com", "appdomain.cloud"]
            .iter()
            .any(|d| name == *d || name.ends_with(&format!(".{d}")))
        {
            return Err(bad(format!("{name} is a reserved domain")).with_code("reserved_zone"));
        }
        if self
            .records
            .all(r.ctx, &ZONE)
            .iter()
            .any(|z| z["instance_id"] == r.instance.as_str() && z["name"] == name.as_str())
        {
            return Err(
                conflict(format!("The zone {name} already exists")).with_code("zone_conflict")
            );
        }
        let id = format!("{name}:{}", self.records.uuid());
        let now = self.records.now();
        let z = json!({
            "id": id, "name": name, "instance_id": r.instance, "state": "PENDING_NETWORK_ADD",
            "description": body["description"].as_str().unwrap_or_default(),
            "label": body["label"].as_str().unwrap_or_default(),
            "created_on": now, "modified_on": now,
        });
        self.records.create(r.ctx, &ZONE, &id, z.clone())?;
        Ok(OpOutput::json(z))
    }

    fn record_body(
        &self,
        zone: &Value,
        body: &Value,
        existing: Option<&Value>,
    ) -> Result<Value, CloudError> {
        let ty = existing
            .and_then(|e| e["type"].as_str())
            .or_else(|| body["type"].as_str())
            .unwrap_or_default()
            .to_string();
        let fields = TYPES
            .iter()
            .find(|t| t.0 == ty)
            .map(|t| t.1)
            .ok_or_else(|| bad("type must be A, AAAA, CNAME, MX, PTR, SRV or TXT"))?;
        let rdata = match body.get("rdata") {
            Some(d) if d.is_object() => d.clone(),
            None if existing.is_some() => existing.map(|e| e["rdata"].clone()).unwrap_or_default(),
            _ => return Err(bad("rdata is required")),
        };
        for f in fields {
            if rdata.get(*f).is_none_or(Value::is_null) {
                return Err(bad(format!("rdata.{f} is required for {ty} records")));
            }
        }
        let ip = rdata["ip"].as_str().unwrap_or_default();
        if (ty == "A" && ip.parse::<Ipv4Addr>().is_err())
            || (ty == "AAAA" && ip.parse::<Ipv6Addr>().is_err())
        {
            return Err(bad(format!("rdata.ip is not a valid {ty} address")));
        }
        let zone_name = zone["name"].as_str().unwrap_or_default();
        let base = match body["name"]
            .as_str()
            .or_else(|| existing.and_then(|e| e["_name"].as_str()))
        {
            Some("@") | None => String::new(),
            Some(n) => n.trim_end_matches(&format!(".{zone_name}")).to_string(),
        };
        let mut fqdn = if base.is_empty() || base == zone_name {
            zone_name.to_string()
        } else {
            format!("{base}.{zone_name}")
        };
        let mut out = json!({"type": ty, "rdata": rdata, "_name": base,
            "ttl": body["ttl"].as_u64().or_else(|| existing.and_then(|e| e["ttl"].as_u64())).unwrap_or(900)});
        let ttl = out["ttl"].as_u64().unwrap_or(0);
        if !(60..=2_147_483_647).contains(&ttl) {
            return Err(bad("ttl must be at least 60"));
        }
        if ty == "SRV" {
            let service = body["service"]
                .as_str()
                .or_else(|| existing.and_then(|e| e["service"].as_str()))
                .unwrap_or_default()
                .to_string();
            let protocol = body["protocol"]
                .as_str()
                .or_else(|| existing.and_then(|e| e["protocol"].as_str()))
                .unwrap_or_default()
                .to_string();
            if !service.starts_with('_') || !protocol.starts_with('_') {
                return Err(bad(
                    "SRV records need a service and protocol starting with _",
                ));
            }
            fqdn = format!("{service}.{protocol}.{fqdn}");
            out["service"] = json!(service);
            out["protocol"] = json!(protocol);
        }
        out["name"] = json!(fqdn);
        Ok(out)
    }

    fn create_record(&self, r: &Req, zone: &Value) -> Result<OpOutput, CloudError> {
        let mut rec = self.record_body(zone, &r.input.body, None)?;
        let zid = zone["id"].as_str().unwrap_or_default();
        let others = self.records.children(r.ctx, &RECORD, "/_zone", zid);
        let same: Vec<&Value> = others.iter().filter(|o| o["name"] == rec["name"]).collect();
        if same.iter().any(|o| o["type"] == "CNAME") || (rec["type"] == "CNAME" && !same.is_empty())
        {
            return Err(
                conflict("A CNAME record cannot share its name with another record")
                    .with_code("record_conflict"),
            );
        }
        if same
            .iter()
            .any(|o| o["type"] == rec["type"] && o["rdata"] == rec["rdata"])
        {
            return Err(conflict("The resource record already exists").with_code("record_conflict"));
        }
        let id = format!(
            "{}-{}",
            rec["type"].as_str().unwrap_or_default(),
            self.records.uuid()
        );
        let now = self.records.now();
        rec["id"] = json!(id);
        rec["created_on"] = json!(now);
        rec["modified_on"] = json!(now);
        rec["_zone"] = json!(zid);
        self.records
            .create(r.ctx, &RECORD, &format!("{zid}/{id}"), rec.clone())?;
        Ok(OpOutput::json(strip(&rec)))
    }

    fn create_network(&self, r: &Req, zone: &Value) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        if body["type"] != "vpc" {
            return Err(bad("type must be vpc"));
        }
        let crn = body["permitted_network"]["vpc_crn"]
            .as_str()
            .filter(|c| c.starts_with("crn:") && c.contains(":vpc:"))
            .ok_or_else(|| bad("permitted_network.vpc_crn must be a VPC CRN"))?;
        let zid = zone["id"].as_str().unwrap_or_default();
        if self
            .networks(r, zid)
            .iter()
            .any(|n| n["permitted_network"]["vpc_crn"] == crn)
        {
            return Err(
                conflict("The VPC is already a permitted network of the zone")
                    .with_code("permitted_network_conflict"),
            );
        }
        let id = self.records.uuid();
        let now = self.records.now();
        let n = json!({"id": id, "type": "vpc", "state": "ACTIVE", "permitted_network": {"vpc_crn": crn},
            "created_on": now, "modified_on": now, "_zone": zid});
        self.records
            .create(r.ctx, &NETWORK, &format!("{zid}/{id}"), n.clone())?;
        self.records.patch(
            r.ctx,
            &ZONE,
            zid,
            &json!({"state": "ACTIVE", "modified_on": now}),
        )?;
        Ok(OpOutput::json(strip(&n)))
    }

    fn handle(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        match op {
            o if o.ends_with("_pool")
                || o.ends_with("_pools")
                || o.ends_with("_monitor")
                || o.ends_with("_monitors")
                || o.contains("load_balancer") =>
            {
                self.balancing(r, op)
            }
            o if o.contains("resolver")
                || o.contains("forwarding_rule")
                || o.contains("cr_locations")
                || o.contains("clear_cache") =>
            {
                self.resolvers(r, op)
            }
            "list_dnszones" => {
                let zs: Vec<Value> = self
                    .records
                    .all(r.ctx, &ZONE)
                    .into_iter()
                    .filter(|z| z["instance_id"] == r.instance.as_str())
                    .collect();
                Ok(page("dnszones", zs))
            }
            "create_dnszone" => self.create_zone(r),
            _ => {
                let zone = self.zone(r)?;
                let zid = zone["id"].as_str().unwrap_or_default().to_string();
                let rec_key = format!("{zid}/{}", r.p("record_id"));
                let net_key = format!("{zid}/{}", r.p("permitted_network_id"));
                match op {
                    "get_dnszone" => Ok(OpOutput::json(zone)),
                    "update_dnszone" => {
                        let mut patch = json!({"modified_on": self.records.now()});
                        for k in ["description", "label"] {
                            if let Some(v) = r.input.body.get(k).filter(|v| v.is_string()) {
                                patch[k] = v.clone();
                            }
                        }
                        Ok(OpOutput::json(
                            self.records.patch(r.ctx, &ZONE, &zid, &patch)?,
                        ))
                    }
                    "delete_dnszone" => {
                        if !self.networks(r, &zid).is_empty() {
                            return Err(conflict("Remove the zone's permitted networks first")
                                .with_code("zone_has_permitted_networks"));
                        }
                        for rec in self.records.children(r.ctx, &RECORD, "/_zone", &zid) {
                            self.records.delete(
                                r.ctx,
                                &RECORD,
                                &format!("{zid}/{}", rec["id"].as_str().unwrap_or_default()),
                            )?;
                        }
                        self.records.delete(r.ctx, &ZONE, &zid)?;
                        Ok(OpOutput::empty(204))
                    }
                    "list_resource_records" => {
                        let rs = self
                            .records
                            .children(r.ctx, &RECORD, "/_zone", &zid)
                            .iter()
                            .map(strip)
                            .collect();
                        Ok(page("resource_records", rs))
                    }
                    "create_resource_record" => self.create_record(r, &zone),
                    "get_resource_record" => Ok(OpOutput::json(strip(
                        &self.records.get(r.ctx, &RECORD, &rec_key)?,
                    ))),
                    "update_resource_record" => {
                        let cur = self.records.get(r.ctx, &RECORD, &rec_key)?;
                        let new = self.record_body(&zone, &r.input.body, Some(&cur))?;
                        let now = self.records.now();
                        let (v, ()) = self.records.modify(r.ctx, &RECORD, &rec_key, |x| {
                            for k in ["name", "_name", "ttl", "rdata", "service", "protocol"] {
                                if let Some(v) = new.get(k) {
                                    x[k] = v.clone();
                                }
                            }
                            x["modified_on"] = json!(now);
                            Ok(())
                        })?;
                        Ok(OpOutput::json(strip(&v)))
                    }
                    "delete_resource_record" => {
                        self.records.delete(r.ctx, &RECORD, &rec_key)?;
                        Ok(OpOutput::empty(204))
                    }
                    "list_permitted_networks" => Ok(page(
                        "permitted_networks",
                        self.networks(r, &zid).iter().map(strip).collect(),
                    )),
                    "create_permitted_network" => self.create_network(r, &zone),
                    "get_permitted_network" => Ok(OpOutput::json(strip(
                        &self.records.get(r.ctx, &NETWORK, &net_key)?,
                    ))),
                    "delete_permitted_network" => {
                        let mut n = self.records.delete(r.ctx, &NETWORK, &net_key)?;
                        if self.networks(r, &zid).is_empty() {
                            self.records.patch(
                                r.ctx,
                                &ZONE,
                                &zid,
                                &json!({"state": "PENDING_NETWORK_ADD"}),
                            )?;
                        }
                        n["state"] = json!("REMOVAL_IN_PROGRESS");
                        Ok(OpOutput::json_status(202, strip(&n)))
                    }
                    _ => Err(CloudError::not_implemented("dnssvcs", op)),
                }
            }
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for DnsSvcs {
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
        let guid = input.param("instance_id").unwrap_or_default();
        let instance = self
            .records
            .instance(ctx, "dns-svcs", guid)
            .ok_or_else(|| not_found("DNS Services instance", guid))?;
        let r = Req {
            ctx,
            input: &input,
            instance: instance["guid"].as_str().unwrap_or(guid).to_string(),
        };
        let out = self.handle(&r, meta.name)?;
        if input.method != "GET" {
            self.publish(ctx)?;
        }
        Ok(out)
    }
}

/// An IBM `rdata` object in presentation format.
fn present(ty: &str, d: &Value) -> Option<String> {
    let s = |k: &str| match &d[k] {
        Value::String(x) => Some(x.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let host = |h: String| if h.ends_with('.') { h } else { format!("{h}.") };
    Some(match ty {
        "A" | "AAAA" => s("ip")?,
        "CNAME" => host(s("cname")?),
        "PTR" => host(s("ptrdname")?),
        "MX" => format!("{} {}", s("preference")?, host(s("exchange")?)),
        "SRV" => format!(
            "{} {} {} {}",
            s("priority")?,
            s("weight")?,
            s("port")?,
            host(s("target")?)
        ),
        "TXT" => format!(
            "\"{}\"",
            s("text")?.replace('\\', "\\\\").replace('"', "\\\"")
        ),
        _ => return None,
    })
}

impl DnsSvcs {
    /// Publishes the account's zones to the DNS server and drops deleted ones.
    fn publish(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let zones = self.records.all(ctx, &ZONE);
        let keys: Vec<String> = zones
            .iter()
            .map(|z| format!("ibm/{}", z["id"].as_str().unwrap_or_default()))
            .collect();
        for (k, _) in self.dns.zones(sb) {
            if k.starts_with("ibm/") && !keys.contains(&k) {
                self.dns.delete_zone(sb, &k);
            }
        }
        for (z, key) in zones.iter().zip(keys) {
            let zid = z["id"].as_str().unwrap_or_default();
            let mut sets: Vec<RecordSet> = vec![];
            for r in self.records.children(ctx, &RECORD, "/_zone", zid) {
                let (Some(name), Some(ty)) = (r["name"].as_str(), r["type"].as_str()) else {
                    continue;
                };
                let Some(v) = present(ty, &r["rdata"]) else {
                    continue;
                };
                let ttl = r["ttl"]
                    .as_u64()
                    .and_then(|t| u32::try_from(t).ok())
                    .unwrap_or(900);
                let set = RecordSet::new(name, ty, ttl, vec![]);
                match sets
                    .iter_mut()
                    .find(|s| s.name == set.name && s.rtype == set.rtype)
                {
                    Some(s) => s.values.push(v),
                    None => sets.push(RecordSet {
                        values: vec![v],
                        ..set
                    }),
                }
            }
            self.dns
                .put_zone(sb, &key, z["name"].as_str().unwrap_or_default(), true, sets)?;
        }
        Ok(())
    }
}
