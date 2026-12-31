#![forbid(unsafe_code)]
//! IBM Cloud Internet Services: the DNS zones (domains) of a CIS instance and their records,
//! served by the shared DNS engine.

#[path = "../gen/mod.rs"]
pub mod gen;

mod record;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, crn_instance, Kind, Records};
use mcle_engine_dns::{DnsEngine, RecordSet};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static ZONE: Kind = Kind::new("cis.zone", "Zone");
static RECORD: Kind = Kind::new("cis.dns_record", "DNS record");

pub struct Cis {
    records: Records,
    dns: DnsEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Cis {
        records: Records::new(host),
        dns: DnsEngine::new(host),
    })
}

fn strip(mut v: Value) -> Value {
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    v
}

fn envelope(result: Value) -> Value {
    json!({"success": true, "errors": [], "messages": [], "result": result})
}

fn page(input: &OpInput, items: Vec<Value>, default_size: usize) -> OpOutput {
    let number = |k: &str| input.query(k).and_then(|v| v.parse::<usize>().ok());
    let per_page = number("per_page").unwrap_or(default_size).clamp(1, 5000);
    let at = number("page").unwrap_or(1).max(1);
    let total = items.len();
    let shown: Vec<Value> = items
        .into_iter()
        .skip((at - 1).saturating_mul(per_page))
        .take(per_page)
        .collect();
    let count = shown.len();
    let mut body = envelope(Value::Array(shown));
    body["result_info"] =
        json!({"page": at, "per_page": per_page, "count": count, "total_count": total});
    OpOutput::json(body)
}

fn valid_domain(name: &str) -> bool {
    name.contains('.')
        && name.len() <= 253
        && name.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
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

impl Cis {
    fn id(&self) -> String {
        self.records.uuid().replace('-', "")
    }

    fn zones(&self, r: &Req) -> Vec<Value> {
        self.records
            .all(r.ctx, &ZONE)
            .into_iter()
            .filter(|z| z["_instance"] == r.instance.as_str())
            .collect()
    }

    fn zone(&self, r: &Req) -> Result<Value, CloudError> {
        let id = r.p("zone_identifier");
        self.records
            .find(r.ctx, &ZONE, id)
            .filter(|z| z["_instance"] == r.instance.as_str())
            .ok_or_else(|| not_found("Zone", id))
    }

    fn create_zone(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let name = r.input.body["name"]
            .as_str()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if !valid_domain(&name) {
            return Err(records::invalid("name must be a domain name"));
        }
        let kind = r.input.body["type"].as_str().unwrap_or("full");
        if !["full", "partial"].contains(&kind) {
            return Err(records::invalid("type must be full or partial"));
        }
        if self.zones(r).iter().any(|z| z["name"] == name.as_str()) {
            return Err(conflict(format!("The zone {name} already exists")));
        }
        let id = self.id();
        let now = self.records.now();
        let mut zone = json!({
            "id": id, "name": name, "type": kind, "status": "pending", "paused": false,
            "original_name_servers": [], "original_registrar": "", "original_dnshost": "",
            "name_servers": ["ns001.name.cloud.ibm.com", "ns002.name.cloud.ibm.com"],
            "created_on": now, "modified_on": now, "_instance": r.instance,
        });
        if kind == "partial" {
            zone["verification_key"] = json!(self.id());
            zone["cname_suffix"] = json!("cdn.cloud.ibm.com");
        }
        self.records.create(r.ctx, &ZONE, &id, zone.clone())?;
        self.publish(r.ctx, &zone)?;
        Ok(OpOutput::json(envelope(strip(zone))))
    }

    fn records_of(&self, r: &Req, zone: &str) -> Vec<Value> {
        self.records.children(r.ctx, &RECORD, "/_zone", zone)
    }

    /// Publishes a zone and its records to the DNS server.
    fn publish(&self, ctx: &RequestContext, zone: &Value) -> Result<(), CloudError> {
        let zid = zone["id"].as_str().unwrap_or_default();
        let mut sets: Vec<RecordSet> = vec![];
        for rec in self.records.children(ctx, &RECORD, "/_zone", zid) {
            let Some((name, rtype, ttl, value)) = record::served(&rec) else {
                continue;
            };
            let set = RecordSet::new(&name, &rtype, ttl, vec![]);
            match sets
                .iter_mut()
                .find(|s| s.name == set.name && s.rtype == set.rtype)
            {
                Some(s) => s.values.push(value),
                None => sets.push(RecordSet {
                    values: vec![value],
                    ..set
                }),
            }
        }
        self.dns.put_zone(
            &ctx.sandbox,
            &format!("cis/{zid}"),
            zone["name"].as_str().unwrap_or_default(),
            false,
            sets,
        )
    }

    /// Refuses a record that could not be served beside the ones the zone already holds.
    fn check_beside(&self, r: &Req, zone: &str, new: &Value, id: &str) -> Result<(), CloudError> {
        let others = self.records_of(r, zone);
        let same: Vec<&Value> = others
            .iter()
            .filter(|o| o["name"] == new["name"] && o["id"] != id)
            .collect();
        if same.iter().any(|o| o["type"] == "CNAME") || (new["type"] == "CNAME" && !same.is_empty())
        {
            return Err(conflict(
                "A CNAME record cannot share its name with another record",
            ));
        }
        if same.iter().any(|o| {
            ["type", "content", "data", "priority"]
                .iter()
                .all(|k| o[*k] == new[*k])
        }) {
            return Err(conflict("The record already exists"));
        }
        Ok(())
    }

    fn create_record(&self, r: &Req, zone: &Value) -> Result<OpOutput, CloudError> {
        let zid = zone["id"].as_str().unwrap_or_default();
        let id = self.id();
        let mut rec = record::build(zone, &r.input.body, None)?;
        self.check_beside(r, zid, &rec, &id)?;
        let now = self.records.now();
        rec["id"] = json!(id);
        rec["created_on"] = json!(now);
        rec["modified_on"] = json!(now);
        rec["_zone"] = json!(zid);
        self.records
            .create(r.ctx, &RECORD, &format!("{zid}/{id}"), rec.clone())?;
        self.publish(r.ctx, zone)?;
        Ok(OpOutput::json(envelope(strip(rec))))
    }

    fn update_record(&self, r: &Req, zone: &Value) -> Result<OpOutput, CloudError> {
        let zid = zone["id"].as_str().unwrap_or_default();
        let id = r.p("dnsrecord_identifier");
        let key = format!("{zid}/{id}");
        let current = self.records.get(r.ctx, &RECORD, &key)?;
        let mut rec = record::build(zone, &r.input.body, Some(&current))?;
        self.check_beside(r, zid, &rec, id)?;
        rec["id"] = current["id"].clone();
        rec["created_on"] = current["created_on"].clone();
        rec["modified_on"] = json!(self.records.now());
        rec["_zone"] = json!(zid);
        let stored = rec.clone();
        self.records.modify(r.ctx, &RECORD, &key, move |b| {
            *b = stored;
            Ok(())
        })?;
        self.publish(r.ctx, zone)?;
        Ok(OpOutput::json(envelope(strip(rec))))
    }

    fn handle(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        match op {
            "list_zones" => Ok(page(
                r.input,
                self.zones(r).into_iter().map(strip).collect(),
                20,
            )),
            "create_zone" => self.create_zone(r),
            _ => {
                let zone = self.zone(r)?;
                let zid = zone["id"].as_str().unwrap_or_default().to_string();
                let record_id = r.p("dnsrecord_identifier");
                let record_key = format!("{zid}/{record_id}");
                match op {
                    "get_zone" => Ok(OpOutput::json(envelope(strip(zone)))),
                    "update_zone" => {
                        let paused = r.input.body["paused"]
                            .as_bool()
                            .ok_or_else(|| records::invalid("paused must be true or false"))?;
                        let patch = json!({"paused": paused, "modified_on": self.records.now()});
                        let zone = self.records.patch(r.ctx, &ZONE, &zid, &patch)?;
                        Ok(OpOutput::json(envelope(strip(zone))))
                    }
                    "zone_activation_check" => Ok(OpOutput::json(envelope(json!({"id": zid})))),
                    "delete_zone" => {
                        for rec in self.records_of(r, &zid) {
                            let key = format!("{zid}/{}", rec["id"].as_str().unwrap_or_default());
                            self.records.delete(r.ctx, &RECORD, &key)?;
                        }
                        self.records.delete(r.ctx, &ZONE, &zid)?;
                        self.dns.delete_zone(&r.ctx.sandbox, &format!("cis/{zid}"));
                        Ok(OpOutput::json(envelope(json!({"id": zid}))))
                    }
                    "list_all_dns_records" => {
                        let mut all = self.records_of(r, &zid);
                        for k in ["type", "name", "content"] {
                            if let Some(want) = r.input.query(k) {
                                all.retain(|rec| rec[k] == want);
                            }
                        }
                        Ok(page(r.input, all.into_iter().map(strip).collect(), 20))
                    }
                    "create_dns_record" => self.create_record(r, &zone),
                    "get_dns_record" => Ok(OpOutput::json(envelope(strip(self.records.get(
                        r.ctx,
                        &RECORD,
                        &record_key,
                    )?)))),
                    "update_dns_record" => self.update_record(r, &zone),
                    "delete_dns_record" => {
                        self.records.delete(r.ctx, &RECORD, &record_key)?;
                        self.publish(r.ctx, &zone)?;
                        Ok(OpOutput::json(envelope(json!({"id": record_id}))))
                    }
                    _ => Err(CloudError::not_implemented("cis", op)),
                }
            }
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Cis {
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
        let guid = crn_instance(input.param("crn").unwrap_or_default()).to_string();
        self.records
            .instance(ctx, "internet-svcs", &guid)
            .ok_or_else(|| not_found("Internet Services instance", &guid))?;
        let r = Req {
            ctx,
            input: &input,
            instance: guid,
        };
        self.handle(&r, meta.name)
    }
}
