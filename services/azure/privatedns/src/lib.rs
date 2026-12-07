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

/// Generic ARM CRUD, plus what Private DNS does around it: a new zone gets its SOA record
/// set, record sets report their FQDN, and deleting a zone deletes its children.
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
    let z = segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("privatednszones"))?;
    let zone = segs.get(z + 1)?;
    let name = segs.get(z + 3)?;
    Some(if *name == "@" {
        format!("{zone}.")
    } else {
        format!("{name}.{zone}.")
    })
}

fn with_fqdn(mut v: Value) -> Value {
    if let Some(f) = v["id"].as_str().and_then(fqdn) {
        v["properties"]["fqdn"] = Value::String(f);
    }
    v
}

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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("privatedns", meta.name))?;
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match (binding.resource, binding.verb) {
            ("private_zone", CrudVerb::Upsert) if out.status == 201 => {
                let zone = id.rsplit('/').next().unwrap_or_default();
                seed_child(
                    engine,
                    sb,
                    "record_set",
                    &id,
                    "SOA/@",
                    json!({"properties": {"ttl": 3600, "fqdn": format!("{zone}."),
                        "isAutoRegistered": false, "soaRecord": {
                        "host": "azureprivatedns.net", "email": "azureprivatedns-host.microsoft.com",
                        "serialNumber": 1, "refreshTime": 3600, "retryTime": 300,
                        "expireTime": 2419200, "minimumTtl": 10}}}),
                )?;
            }
            ("private_zone", CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            ("record_set", _) => {
                if let mcle_sdk::Body::Json(v) = &mut out.body {
                    if let Some(items) = v.get_mut("value").and_then(Value::as_array_mut) {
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
            mcle_cloud_azure::dns::publish(
                engine,
                &self.dns,
                sb,
                "private_zone",
                "azure/privatedns/",
                true,
            )?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fqdns() {
        let z =
            "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Network/privateDnsZones/ex.com";
        assert_eq!(fqdn(&format!("{z}/A/www")).as_deref(), Some("www.ex.com."));
        assert_eq!(fqdn(&format!("{z}/SOA/@")).as_deref(), Some("ex.com."));
        assert_eq!(fqdn(z), None);
    }
}
