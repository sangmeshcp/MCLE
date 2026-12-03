#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const LB: &str = "load_balancer";

/// Load balancer children: path segment as the API spells it, and the child type.
const CHILDREN: [(&str, &str); 7] = [
    ("frontendIPConfigurations", "frontendIPConfigurations"),
    ("backendAddressPools", "backendAddressPools"),
    ("loadBalancingRules", "loadBalancingRules"),
    ("probes", "probes"),
    ("inboundNatRules", "inboundNatRules"),
    ("inboundNatPools", "inboundNatPools"),
    ("outboundRules", "outboundRules"),
];

/// Generic ARM CRUD for load balancers. Frontends, pools, rules and probes live inline on
/// the load balancer and are also addressable as child resources; both views share one copy.
pub struct LoadBalancer {
    generic: GenericCrudFacade,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(LoadBalancer {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
    })
}

/// Split `<lb>/<collection>[/<name>]` into the load balancer id, the collection key as the
/// body spells it, and the child name.
fn child_path(id: &str) -> Option<(String, &'static str, Option<String>)> {
    let segs: Vec<&str> = id.split('/').collect();
    let lb = segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("loadBalancers"))?;
    let coll = segs.get(lb + 2)?;
    let key = CHILDREN
        .iter()
        .find(|(seg, _)| seg.eq_ignore_ascii_case(coll))?
        .1;
    Some((
        segs[..lb + 2].join("/"),
        key,
        segs.get(lb + 3).map(|s| s.to_string()),
    ))
}

/// The first usable host address of an IPv4 prefix, offset by `n`.
fn host_address(prefix: &str, n: u32) -> Option<String> {
    let (ip, _) = prefix.split_once('/')?;
    let o: Vec<u32> = ip.split('.').filter_map(|p| p.parse().ok()).collect();
    if o.len() != 4 {
        return None;
    }
    let v = (o[0] << 24 | o[1] << 16 | o[2] << 8 | o[3]) + 4 + n;
    Some(format!(
        "{}.{}.{}.{}",
        v >> 24,
        (v >> 16) & 255,
        (v >> 8) & 255,
        v & 255
    ))
}

fn subnet_prefix(engine: &CrudEngine, sb: &SandboxId, subnet_id: &str) -> Option<String> {
    let key = subnet_id.to_ascii_lowercase();
    engine
        .list_all_with_id_prefix(sb, &key)
        .into_iter()
        .find(|r| r.id == key)
        .and_then(|r| {
            let p = &r.body["properties"];
            p["addressPrefix"]
                .as_str()
                .or_else(|| p["addressPrefixes"][0].as_str())
                .map(String::from)
        })
}

/// Give each inline child its id, type and state; a dynamic frontend on a subnet gets an
/// address from that subnet.
fn normalize(engine: &CrudEngine, sb: &SandboxId, lb_id: &str, body: &mut Value) {
    let mut dynamic = 0;
    for (seg, key) in CHILDREN {
        let Some(items) = body["properties"][key].as_array_mut() else {
            continue;
        };
        for item in items {
            let name = item["name"].as_str().unwrap_or_default().to_string();
            item["id"] = json!(format!("{lb_id}/{seg}/{name}"));
            item["type"] = json!(format!("Microsoft.Network/loadBalancers/{seg}"));
            if item["etag"].is_null() {
                item["etag"] = json!(format!("W/\"{}\"", name.len()));
            }
            if !item["properties"].is_object() {
                item["properties"] = json!({});
            }
            let p = &mut item["properties"];
            p["provisioningState"] = json!("Succeeded");
            if key == "frontendIPConfigurations" && p["privateIPAddress"].is_null() {
                if let Some(prefix) = p["subnet"]["id"]
                    .as_str()
                    .and_then(|s| subnet_prefix(engine, sb, s))
                {
                    p["privateIPAddress"] = json!(host_address(&prefix, dynamic));
                    p["privateIPAllocationMethod"] = json!("Dynamic");
                    p["privateIPAddressVersion"] = json!("IPv4");
                    dynamic += 1;
                }
            }
        }
    }
}

fn not_found(what: &str) -> CloudError {
    CloudError::not_found(format!("{what} was not found.")).with_code("NotFound")
}

impl LoadBalancer {
    fn child(
        &self,
        ctx: &RequestContext,
        verb: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (lb_id, key, name) = child_path(id).ok_or_else(|| CloudError::invalid("bad path"))?;
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let rec = engine
            .get(sb, LB, &lb_id.to_ascii_lowercase())
            .ok_or_else(|| not_found(&format!("Load balancer '{lb_id}'")))?;
        let items = rec.body["properties"][key]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let pos = |n: &str| {
            items.iter().position(|i| {
                i["name"]
                    .as_str()
                    .is_some_and(|x| x.eq_ignore_ascii_case(n))
            })
        };
        match (verb, name) {
            ("list", _) => Ok(OpOutput::json(json!({"value": items}))),
            ("get", Some(n)) => pos(&n)
                .map(|i| OpOutput::json(items[i].clone()))
                .ok_or_else(|| not_found(&format!("'{n}'"))),
            ("put", Some(n)) => {
                let mut items = items.clone();
                let mut item = input.body.clone();
                item["name"] = json!(n);
                let created = match pos(&n) {
                    Some(i) => {
                        items[i] = item;
                        false
                    }
                    None => {
                        items.push(item);
                        true
                    }
                };
                let mut body = rec.body.clone();
                body["properties"][key] = Value::Array(items);
                normalize(
                    engine,
                    sb,
                    rec.body["id"].as_str().unwrap_or(&lb_id),
                    &mut body,
                );
                let rec = engine.replace(sb, rec, body)?;
                let i = rec.body["properties"][key]
                    .as_array()
                    .and_then(|a| a.iter().position(|x| x["name"] == json!(n)))
                    .unwrap_or_default();
                Ok(OpOutput::json_status(
                    if created { 201 } else { 200 },
                    rec.body["properties"][key][i].clone(),
                ))
            }
            ("delete", Some(n)) => {
                let Some(i) = pos(&n) else {
                    return Ok(OpOutput::json_status(204, Value::Null));
                };
                let mut items = items.clone();
                items.remove(i);
                let mut body = rec.body.clone();
                body["properties"][key] = Value::Array(items);
                engine.replace(sb, rec, body)?;
                Ok(OpOutput::json_status(200, Value::Null))
            }
            _ => Err(CloudError::invalid("bad path")),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for LoadBalancer {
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
        let id = arm_id(&input.path);
        let Some(binding) = meta.crud else {
            let verb = match meta.name.rsplit('_').next() {
                Some("CreateOrUpdate") => "put",
                Some("Get") => "get",
                Some("List") => "list",
                Some("Delete") => "delete",
                _ => return Err(CloudError::not_implemented("loadbalancer", meta.name)),
            };
            return self.child(ctx, verb, &id, &input);
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                if let Some(rec) = engine.get(sb, LB, &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    let display = body["id"].as_str().unwrap_or(&id).to_string();
                    normalize(engine, sb, &display, &mut body);
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            CrudVerb::Delete => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_addresses() {
        let lb = "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Network/loadBalancers/lb";
        let (id, key, name) = child_path(&format!("{lb}/backendaddresspools/pool")).unwrap();
        assert_eq!(
            (id.as_str(), key, name.as_deref()),
            (lb, "backendAddressPools", Some("pool"))
        );
        assert_eq!(child_path(lb), None);
        assert_eq!(host_address("10.0.1.0/24", 0).as_deref(), Some("10.0.1.4"));
        assert_eq!(
            host_address("10.0.1.252/24", 1).as_deref(),
            Some("10.0.2.1")
        );
    }
}
