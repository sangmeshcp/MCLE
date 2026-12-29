#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod private;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_engine_dns::{DnsEngine, RecordSet};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const ZONE: usize = 0;
const RECORD: usize = 1;
const VIEW: usize = 2;
const RESOLVER: usize = 3;
const ENDPOINT: usize = 4;
const POLICY: usize = 5;
const ATTACHMENT: usize = 6;
const TSIG: usize = 7;

static KINDS: [Kind; 8] = [
    Kind::new("Zone", "Zones", "zoneNameOrId", "dns-zone", "ACTIVE"),
    Kind::new("Record", "Records", "recordHash", "dns-record", "ACTIVE"),
    Kind::new("View", "Views", "viewId", "dnsview", "ACTIVE"),
    Kind::new(
        "Resolver",
        "Resolvers",
        "resolverId",
        "dnsresolver",
        "ACTIVE",
    ),
    Kind::new(
        "ResolverEndpoint",
        "ResolverEndpoints",
        "resolverEndpointName",
        "dnsresolverendpoint",
        "ACTIVE",
    ),
    Kind::new(
        "SteeringPolicy",
        "SteeringPolicies",
        "steeringPolicyId",
        "dns-steering-policy",
        "ACTIVE",
    ),
    Kind::new(
        "SteeringPolicyAttachment",
        "SteeringPolicyAttachments",
        "steeringPolicyAttachmentId",
        "dns-steering-policy-attachment",
        "ACTIVE",
    ),
    Kind::new("TsigKey", "TsigKeys", "tsigKeyId", "dns-tsig-key", "ACTIVE"),
];

const NAMESERVERS: [&str; 4] = [
    "ns1.p201.dns.oraclecloud.net",
    "ns2.p201.dns.oraclecloud.net",
    "ns3.p201.dns.oraclecloud.net",
    "ns4.p201.dns.oraclecloud.net",
];

/// DNS: zones and their resource record sets.
pub struct Dns {
    ocids: Ocids,
    dns: DnsEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Dns {
        ocids: Ocids::new(host),
        dns: DnsEngine::new(host),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    if kind.noun != "Zone" {
        return private::fill(kind, b);
    }
    defaults(
        b,
        json!({"zoneType": "PRIMARY", "scope": "GLOBAL", "viewId": null, "isProtected": false, "dnssecState": "DISABLED", "dnssecConfig": null, "externalMasters": [], "externalDownstreams": [], "zoneTransferServers": [], "resolutionMode": "STATIC"}),
    );
    Ok(())
}

/// Record rdata as OCI stores it: names fully qualified.
fn normalize(rtype: &str, rdata: &str) -> String {
    let rdata = rdata.trim();
    match rtype {
        "CNAME" | "NS" | "PTR" | "ALIAS" if !rdata.ends_with('.') => format!("{rdata}."),
        _ => rdata.to_string(),
    }
}

/// The record fields a response carries.
fn shown(r: &Value) -> Value {
    json!({
        "domain": r["domain"],
        "rtype": r["rtype"],
        "rdata": r["rdata"],
        "ttl": r["ttl"],
        "recordHash": r["recordHash"],
        "rrsetVersion": r["rrsetVersion"],
        "isProtected": r["isProtected"],
    })
}

fn items(records: Vec<Value>) -> OpOutput {
    let items: Vec<Value> = records.iter().map(shown).collect();
    let total = items.len().to_string();
    OpOutput::json(json!({ "items": items }))
        .with_header("opc-total-items", total)
        .with_header("etag", "1")
}

impl Dns {
    /// Publishes the zones in scope to the DNS server and drops deleted ones.
    fn publish(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let zones: Vec<Value> = self
            .ocids
            .all(ctx, &KINDS[ZONE], None)
            .into_iter()
            .filter(|z| z["lifecycleState"] != "DELETED")
            .collect();
        let keys: Vec<String> = zones
            .iter()
            .map(|z| format!("oci/{}", z["id"].as_str().unwrap_or_default()))
            .collect();
        for (k, _) in self.dns.zones(sb) {
            if k.starts_with("oci/") && !keys.contains(&k) {
                self.dns.delete_zone(sb, &k);
            }
        }
        for (z, key) in zones.iter().zip(keys) {
            let mut sets: Vec<RecordSet> = vec![];
            for r in self.records(ctx, z) {
                let (Some(d), Some(t), Some(v)) = (
                    r["domain"].as_str(),
                    r["rtype"].as_str(),
                    r["rdata"].as_str(),
                ) else {
                    continue;
                };
                let ttl = r["ttl"]
                    .as_u64()
                    .and_then(|t| u32::try_from(t).ok())
                    .unwrap_or(300);
                let set = RecordSet::new(d, t, ttl, vec![]);
                match sets
                    .iter_mut()
                    .find(|s| s.name == set.name && s.rtype == set.rtype)
                {
                    Some(s) => s.values.push(v.to_string()),
                    None => sets.push(RecordSet {
                        values: vec![v.to_string()],
                        ..set
                    }),
                }
            }
            self.dns.put_zone(
                sb,
                &key,
                z["name"].as_str().unwrap_or_default(),
                z["scope"] == "PRIVATE",
                sets,
            )?;
        }
        Ok(())
    }

    /// The zone a `zoneNameOrId` path parameter names.
    fn zone(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let key = input.param("zoneNameOrId").unwrap_or_default();
        if key.starts_with("ocid1.") {
            return self.ocids.get(ctx, &KINDS[ZONE], key);
        }
        let name = key.trim_end_matches('.');
        self.ocids
            .all(ctx, &KINDS[ZONE], None)
            .into_iter()
            .find(|z| z["name"] == name)
            .ok_or_else(|| ocid::not_found("Zone", key))
    }

    fn records(&self, ctx: &RequestContext, zone: &Value) -> Vec<Value> {
        self.ocids
            .all(ctx, &KINDS[RECORD], None)
            .into_iter()
            .filter(|r| r["zoneId"] == zone["id"])
            .collect()
    }

    fn add_record(
        &self,
        ctx: &RequestContext,
        zone: &Value,
        r: &Value,
        protected: bool,
    ) -> Result<(), CloudError> {
        let domain = r["domain"]
            .as_str()
            .unwrap_or_default()
            .trim_end_matches('.');
        let rtype = r["rtype"].as_str().unwrap_or_default();
        let rdata = normalize(rtype, r["rdata"].as_str().unwrap_or_default());
        let id = self.ocids.new_ocid(ctx, "x");
        let hash = &id[id.len() - 32..];
        let mut m = Map::new();
        m.insert("id".into(), json!(hash));
        m.insert("zoneId".into(), zone["id"].clone());
        m.insert("domain".into(), json!(domain));
        m.insert("rtype".into(), json!(rtype));
        m.insert("rdata".into(), json!(rdata));
        m.insert("ttl".into(), json!(r["ttl"].as_i64().unwrap_or(300)));
        m.insert("recordHash".into(), json!(hash));
        m.insert("rrsetVersion".into(), json!(zone["version"]));
        m.insert("isProtected".into(), json!(protected));
        self.ocids.create(ctx, &KINDS[RECORD], m).map(|_| ())
    }

    fn remove_records(
        &self,
        ctx: &RequestContext,
        zone: &Value,
        keep: impl Fn(&Value) -> bool,
    ) -> Result<(), CloudError> {
        for r in self.records(ctx, zone) {
            if !keep(&r) {
                self.ocids
                    .delete(ctx, &KINDS[RECORD], r["id"].as_str().unwrap_or_default())?;
            }
        }
        Ok(())
    }

    /// Bumps the zone's serial and version after its records change.
    fn bump(&self, ctx: &RequestContext, zone: &Value) -> Result<Value, CloudError> {
        let serial = zone["serial"].as_i64().unwrap_or(1) + 1;
        self.ocids.update(
            ctx,
            &KINDS[ZONE],
            zone["id"].as_str().unwrap_or_default(),
            &json!({"serial": serial, "version": serial.to_string()}),
        )
    }

    fn create_zone(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let name = b
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_string();
        if self
            .ocids
            .all(ctx, &KINDS[ZONE], None)
            .iter()
            .any(|z| z["name"] == name.as_str())
        {
            return Err(ocid::conflict(format!("Zone {name} already exists")));
        }
        let fresh = self.ocids.new_ocid(ctx, "x");
        let id = format!(
            "ocid1.dns-zone.oc1..{}",
            fresh.rsplit('.').next().unwrap_or_default()
        );
        b.insert("name".into(), json!(name));
        b.insert("id".into(), json!(id));
        b.insert(
            "self".into(),
            json!(format!(
                "https://dns.{}.oci.oraclecloud.com/20180115/zones/{id}",
                Ocids::region(ctx)
            )),
        );
        b.insert("serial".into(), json!(1));
        b.insert("version".into(), json!("1"));
        b.insert(
            "nameservers".into(),
            json!(NAMESERVERS
                .iter()
                .map(|h| json!({"hostname": h}))
                .collect::<Vec<_>>()),
        );
        fill(&KINDS[ZONE], &mut b)?;
        let zone = self.ocids.create(ctx, &KINDS[ZONE], b)?;
        self.add_record(
            ctx,
            &zone,
            &json!({"domain": name, "rtype": "SOA", "ttl": 300,
                "rdata": format!("{} hostmaster.{name}. 1 3600 600 604800 1800", NAMESERVERS[0])}),
            true,
        )?;
        for ns in NAMESERVERS {
            self.add_record(
                ctx,
                &zone,
                &json!({"domain": name, "rtype": "NS", "ttl": 86400, "rdata": ns}),
                true,
            )?;
        }
        Ok(ocid::one(zone))
    }

    fn rrset(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let zone = self.zone(ctx, input)?;
        let domain = input
            .param("domain")
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_string();
        let rtype = input.param("rtype").unwrap_or_default().to_string();
        let ours = |r: &Value| {
            r["domain"] == domain.as_str() && (rtype.is_empty() || r["rtype"] == rtype.as_str())
        };
        let only = (!rtype.is_empty()).then_some(rtype.as_str());
        let current = |s: &Self| -> Vec<Value> {
            s.records(ctx, &zone)
                .into_iter()
                .filter(|r| ours(r))
                .collect()
        };
        match op {
            "GetRRSet" | "GetDomainRecords" => Ok(items(current(self))),
            "DeleteRRSet" | "DeleteDomainRecords" => {
                // Deleting a whole domain leaves the zone's own SOA and NS records.
                let keep_protected = rtype.is_empty();
                self.remove_records(ctx, &zone, |r| {
                    !ours(r) || (keep_protected && r["isProtected"] == true)
                })?;
                self.bump(ctx, &zone)?;
                Ok(OpOutput::empty(204))
            }
            "UpdateRRSet" | "UpdateDomainRecords" => {
                self.remove_records(ctx, &zone, |r| !ours(r) || r["isProtected"] == true)?;
                let zone = self.bump(ctx, &zone)?;
                for item in input.body["items"].as_array().into_iter().flatten() {
                    let mut item = item.clone();
                    item["domain"] = json!(domain);
                    if let Some(rtype) = only {
                        item["rtype"] = json!(rtype);
                    }
                    self.add_record(ctx, &zone, &item, false)?;
                }
                Ok(items(current(self)))
            }
            _ => {
                let zone = self.bump(ctx, &zone)?;
                self.patch(ctx, &zone, input, Some((&domain, only)))?;
                Ok(items(current(self)))
            }
        }
    }

    /// Applies `items` patch operations (`ADD`, `REMOVE`) to a zone's records.
    fn patch(
        &self,
        ctx: &RequestContext,
        zone: &Value,
        input: &OpInput,
        set: Option<(&str, Option<&str>)>,
    ) -> Result<(), CloudError> {
        for item in input.body["items"].as_array().into_iter().flatten() {
            let mut item = item.clone();
            if let Some((domain, rtype)) = set {
                item["domain"] = json!(domain);
                if let Some(rtype) = rtype {
                    item["rtype"] = json!(rtype);
                }
            }
            let domain = item["domain"]
                .as_str()
                .unwrap_or_default()
                .trim_end_matches('.');
            let rtype = item["rtype"].as_str().unwrap_or_default();
            let rdata = item["rdata"].as_str().map(|d| normalize(rtype, d));
            match item["operation"].as_str().unwrap_or("ADD") {
                "ADD" => self.add_record(ctx, zone, &item, false)?,
                "REMOVE" => self.remove_records(ctx, zone, |r| {
                    r["isProtected"] == true
                        || r["domain"] != domain
                        || r["rtype"] != rtype
                        || rdata.as_ref().is_some_and(|d| r["rdata"] != d.as_str())
                })?,
                "KEEP" => {}
                o @ ("REQUIRE" | "PROHIBIT") => {
                    let exists = self.records(ctx, zone).iter().any(|r| {
                        r["domain"] == domain
                            && r["rtype"] == rtype
                            && rdata.as_ref().is_none_or(|d| r["rdata"] == d.as_str())
                    });
                    if exists != (o == "REQUIRE") {
                        return Err(CloudError::new(
                            mcle_sdk::error::ErrorKind::Conflict,
                            format!("{o} precondition failed for {domain} {rtype}"),
                        )
                        .with_code("PreconditionFailed")
                        .with_status(412));
                    }
                }
                o => return Err(ocid::invalid(format!("Unsupported operation {o}"))),
            }
        }
        Ok(())
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        match op {
            "CreateZone" => self.create_zone(ctx, input),
            "GetZone" | "UpdateZone" | "DeleteZone" => {
                let zone = self.zone(ctx, input)?;
                let mut input = input.clone();
                for (k, v) in &mut input.path_params {
                    if k == "zoneNameOrId" {
                        *v = zone["id"].as_str().unwrap_or_default().to_string();
                    }
                }
                if op == "DeleteZone" {
                    self.remove_records(ctx, &zone, |_| false)?;
                }
                self.ocids
                    .serve(ctx, &KINDS, op, &input, &fill)
                    .unwrap_or_else(|| Err(CloudError::not_implemented("dns", op)))
            }
            "GetZoneRecords" => {
                let zone = self.zone(ctx, input)?;
                Ok(items(self.records(ctx, &zone)))
            }
            "PatchZoneRecords" => {
                let zone = self.zone(ctx, input)?;
                let zone = self.bump(ctx, &zone)?;
                self.patch(ctx, &zone, input, None)?;
                Ok(items(self.records(ctx, &zone)))
            }
            "UpdateZoneRecords" => {
                let zone = self.zone(ctx, input)?;
                self.remove_records(ctx, &zone, |r| r["isProtected"] == true)?;
                let zone = self.bump(ctx, &zone)?;
                for item in input.body["items"].as_array().into_iter().flatten() {
                    self.add_record(ctx, &zone, item, false)?;
                }
                Ok(items(self.records(ctx, &zone)))
            }
            "GetRRSet"
            | "UpdateRRSet"
            | "PatchRRSet"
            | "DeleteRRSet"
            | "GetDomainRecords"
            | "UpdateDomainRecords"
            | "PatchDomainRecords"
            | "DeleteDomainRecords" => self.rrset(ctx, op, input),
            "ChangeZoneCompartment" => {
                let zone = self.zone(ctx, input)?;
                let target = input.body["compartmentId"].as_str().unwrap_or_default();
                if target.is_empty() {
                    return Err(ocid::invalid("compartmentId is required"));
                }
                let id = zone["id"].as_str().unwrap_or_default();
                self.ocids
                    .change_compartment(ctx, &KINDS[ZONE], id, target)?;
                Ok(OpOutput::empty(202))
            }
            _ => self
                .private(ctx, op, input)
                .or_else(|| self.ocids.serve(ctx, &KINDS, op, input, &fill))
                .unwrap_or_else(|| Err(CloudError::not_implemented("dns", op))),
        }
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
