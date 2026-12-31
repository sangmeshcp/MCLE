#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants, seed_child};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_dns::DnsEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const NAME_SERVERS: [&str; 4] = [
    "ns1-01.azure-dns.com.",
    "ns2-01.azure-dns.net.",
    "ns3-01.azure-dns.org.",
    "ns4-01.azure-dns.info.",
];

/// Generic ARM CRUD, plus what Azure DNS does around it: a new zone gets its SOA and NS
/// record sets, record sets report their FQDN, and deleting a zone deletes its record sets.
pub struct Dns {
    generic: GenericCrudFacade,
    dns: DnsEngine,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Dns {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        dns: DnsEngine::new(host),
    })
}

/// `<name>.<zone>.`, or `<zone>.` for the apex.
fn fqdn(id: &str) -> Option<String> {
    let segs: Vec<&str> = id.split('/').collect();
    let z = zone_pos(&segs)?;
    let zone = segs.get(z + 1)?;
    let name = segs.get(z + 3)?;
    Some(if *name == "@" {
        format!("{zone}.")
    } else {
        format!("{name}.{zone}.")
    })
}

/// Index of the `dnsZones` segment that follows `providers/Microsoft.Network`, so a resource
/// group that happens to be named `dnsZones` is not mistaken for it.
fn zone_pos(segs: &[&str]) -> Option<usize> {
    segs.windows(3)
        .position(|w| {
            w[0].eq_ignore_ascii_case("providers")
                && w[1].eq_ignore_ascii_case("Microsoft.Network")
                && w[2].eq_ignore_ascii_case("dnszones")
        })
        .map(|i| i + 2)
}

/// The record type segment of `.../dnsZones/<zone>/<type>[/<name>]`.
fn record_type(id: &str) -> Option<String> {
    let segs: Vec<&str> = id.split('/').collect();
    let z = zone_pos(&segs)?;
    segs.get(z + 2).map(|s| s.to_string())
}

fn with_fqdn(mut v: Value) -> Value {
    if let Some(f) = v["id"].as_str().and_then(fqdn) {
        v["properties"]["fqdn"] = Value::String(f);
    }
    v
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
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("dns", meta.name))?;
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if (binding.resource, binding.verb) == ("record_set", CrudVerb::Delete)
            && record_type(&id).is_some_and(|t| t.eq_ignore_ascii_case("SOA"))
        {
            return Err(CloudError::invalid(
                "The SOA record set cannot be deleted; it is removed with its zone.",
            ));
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            ("zone", CrudVerb::Upsert) if out.status == 201 => {
                let zone = id.rsplit('/').next().unwrap_or_default();
                seed_child(
                    engine,
                    sb,
                    "record_set",
                    &id,
                    "SOA/@",
                    json!({"properties": {"TTL": 3600, "fqdn": format!("{zone}."), "SOARecord": {
                        "host": NAME_SERVERS[0], "email": "azuredns-hostmaster.microsoft.com",
                        "serialNumber": 1, "refreshTime": 3600, "retryTime": 300,
                        "expireTime": 2419200, "minimumTTL": 300}}}),
                )?;
                seed_child(
                    engine,
                    sb,
                    "record_set",
                    &id,
                    "NS/@",
                    json!({"properties": {"TTL": 172800, "fqdn": format!("{zone}."),
                        "NSRecords": NAME_SERVERS.iter().map(|n| json!({"nsdname": n})).collect::<Vec<_>>()}}),
                )?;
            }
            ("zone", CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            ("record_set", _) => {
                if let mcle_sdk::Body::Json(v) = &mut out.body {
                    if let Some(items) = v.get_mut("value").and_then(Value::as_array_mut) {
                        if meta.name == "RecordSets_ListByType" {
                            let rtype = record_type(&id).unwrap_or_default();
                            items.retain(|i| {
                                i["id"]
                                    .as_str()
                                    .and_then(record_type)
                                    .is_some_and(|t| t.eq_ignore_ascii_case(&rtype))
                            });
                        }
                        for i in items.iter_mut() {
                            *i = with_fqdn(i.take());
                        }
                    } else {
                        *v = with_fqdn(v.take());
                    }
                }
            }
            _ => {}
        }
        if binding.verb != CrudVerb::Read && binding.verb != CrudVerb::List {
            mcle_cloud_azure::dns::publish(engine, &self.dns, sb, "zone", "azure/dns/", false)?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fqdns() {
        let z = "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Network/dnsZones/ex.com";
        assert_eq!(fqdn(&format!("{z}/A/www")).as_deref(), Some("www.ex.com."));
        assert_eq!(fqdn(&format!("{z}/SOA/@")).as_deref(), Some("ex.com."));
        assert_eq!(fqdn(z), None);
    }

    #[test]
    fn resource_group_named_dnszones() {
        let id = "/subscriptions/s/resourceGroups/dnsZones/providers/Microsoft.Network/dnsZones/ex.com/A/www";
        assert_eq!(record_type(id).as_deref(), Some("A"));
        assert_eq!(fqdn(id).as_deref(), Some("www.ex.com."));
        let list = "/subscriptions/s/resourceGroups/dnsZones/providers/Microsoft.Network/dnsZones/ex.com/MX";
        assert_eq!(record_type(list).as_deref(), Some("MX"));
    }

    #[test]
    fn resource_group_named_providers() {
        let id = "/subscriptions/s/resourceGroups/providers/providers/Microsoft.Network/dnsZones/ex.com/SOA/@";
        assert_eq!(record_type(id).as_deref(), Some("SOA"));
        assert_eq!(fqdn(id).as_deref(), Some("ex.com."));
    }
}
