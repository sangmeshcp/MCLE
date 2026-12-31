#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod refs;
mod rules;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants, overlay, GENERIC_RESOURCE};
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudRecord, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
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

/// Load balancers. Frontends, pools, rules and probes live inline on the load balancer and are
/// also addressable as child resources; both views share one copy. No traffic is forwarded.
pub struct LoadBalancer {
    generic: GenericCrudFacade,
    host: Host,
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
        host: host.clone(),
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

/// The address prefix of a subnet, whether it was created alone or inline on its network.
fn subnet_prefix(engine: &CrudEngine, sb: &SandboxId, subnet_id: &str) -> Option<String> {
    let key = subnet_id.to_ascii_lowercase();
    let prefix = |p: &Value| {
        p["addressPrefix"]
            .as_str()
            .or_else(|| p["addressPrefixes"][0].as_str())
            .map(String::from)
    };
    if let Some(r) = engine.get(sb, GENERIC_RESOURCE, &key) {
        return prefix(&r.body["properties"]);
    }
    let (network, name) = key.rsplit_once("/subnets/")?;
    let network = engine.get(sb, GENERIC_RESOURCE, network)?;
    network.body["properties"]["subnets"]
        .as_array()?
        .iter()
        .find(|s| {
            s["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
        .and_then(|s| prefix(&s["properties"]))
}

/// Give each inline child its id, type, state and defaults. A dynamic frontend on a subnet
/// keeps the address it had, or gets a free one from that subnet.
fn normalize(
    engine: &CrudEngine,
    sb: &SandboxId,
    lb_id: &str,
    etag: &str,
    previous: Option<&Value>,
    body: &mut Value,
) {
    let kept = |name: &str, subnet: &str| -> Option<Value> {
        previous?["properties"]["frontendIPConfigurations"]
            .as_array()?
            .iter()
            .find(|f| {
                f["name"] == json!(name)
                    && f["properties"]["subnet"]["id"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(subnet))
            })
            .map(|f| f["properties"]["privateIPAddress"].clone())
            .filter(|a| !a.is_null())
    };
    let mut taken: Vec<String> = body["properties"]["frontendIPConfigurations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            f["properties"]["privateIPAddress"]
                .as_str()
                .map(String::from)
        })
        .collect();
    taken.extend(
        previous
            .and_then(|p| p["properties"]["frontendIPConfigurations"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|f| {
                f["properties"]["privateIPAddress"]
                    .as_str()
                    .map(String::from)
            }),
    );
    for (seg, key) in CHILDREN {
        let Some(items) = body["properties"][key].as_array_mut() else {
            continue;
        };
        for item in items {
            let name = item["name"].as_str().unwrap_or_default().to_string();
            item["id"] = json!(format!("{lb_id}/{seg}/{name}"));
            item["type"] = json!(format!("Microsoft.Network/loadBalancers/{seg}"));
            item["etag"] = json!(etag);
            if !item["properties"].is_object() {
                item["properties"] = json!({});
            }
            let p = &mut item["properties"];
            p["provisioningState"] = json!("Succeeded");
            let defaults: &[(&str, Value)] = match key {
                "loadBalancingRules" => &[
                    ("idleTimeoutInMinutes", json!(4)),
                    ("enableFloatingIP", json!(false)),
                    ("enableTcpReset", json!(false)),
                    ("loadDistribution", json!("Default")),
                    ("disableOutboundSnat", json!(false)),
                ],
                "inboundNatRules" => &[
                    ("idleTimeoutInMinutes", json!(4)),
                    ("enableFloatingIP", json!(false)),
                    ("enableTcpReset", json!(false)),
                ],
                "probes" => &[("intervalInSeconds", json!(15))],
                _ => &[],
            };
            for (k, v) in defaults {
                if p[*k].is_null() {
                    p[*k] = v.clone();
                }
            }
            if key == "frontendIPConfigurations" && p["privateIPAddress"].is_null() {
                let Some(subnet) = p["subnet"]["id"].as_str().map(String::from) else {
                    continue;
                };
                let address = kept(&name, &subnet).or_else(|| {
                    let prefix = subnet_prefix(engine, sb, &subnet)?;
                    let free = (0..)
                        .map_while(|n| host_address(&prefix, n))
                        .find(|a| !taken.contains(a))?;
                    taken.push(free.clone());
                    Some(json!(free))
                });
                if let Some(address) = address {
                    p["privateIPAddress"] = address;
                    p["privateIPAllocationMethod"] = json!("Dynamic");
                    p["privateIPAddressVersion"] = json!("IPv4");
                }
            }
        }
    }
}

fn not_found(what: &str) -> CloudError {
    CloudError::not_found(format!("{what} was not found.")).with_code("NotFound")
}

fn lb_not_found(id: &str) -> CloudError {
    CloudError::not_found(format!(
        "The Resource 'Microsoft.Network/loadBalancers/{}' was not found.",
        id.rsplit('/').next().unwrap_or_default()
    ))
    .with_code("ResourceNotFound")
}

/// `If-Match` must name the load balancer's current entity tag.
fn check_etag(input: &OpInput, current: Option<&Value>) -> Result<(), CloudError> {
    match input.header("if-match") {
        Some(want) if want != "*" && current.and_then(|c| c["etag"].as_str()) != Some(want) => {
            Err(CloudError::conflict(
                "The precondition given in one or more of the request headers was not met.",
            )
            .with_code("PreconditionFailed")
            .with_status(412))
        }
        _ => Ok(()),
    }
}

impl LoadBalancer {
    fn new_etag(&self) -> String {
        format!("W/\"{}\"", self.host.ids.uuid())
    }

    /// Normalize `body`, store it on the load balancer's record and relink what it refers to.
    fn settle(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        previous: Option<&Value>,
        mut body: Value,
    ) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let id = body["id"].as_str().unwrap_or(&rec.id).to_string();
        let etag = self.new_etag();
        refs::strip(&mut body);
        normalize(engine, sb, &id, &etag, previous, &mut body);
        body["etag"] = json!(etag);
        let rec = engine.replace(sb, rec, body)?;
        refs::link(engine, sb, previous, Some(&rec.body))?;
        Ok(rec.body)
    }

    fn view(&self, ctx: &RequestContext, mut body: Value) -> Value {
        refs::decorate(self.generic.engine(), &ctx.sandbox, &mut body);
        body
    }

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
            .ok_or_else(|| lb_not_found(&lb_id))?;
        let previous = rec.body.clone();
        let display = previous["id"].as_str().unwrap_or(&lb_id).to_string();
        let find = |body: &Value, n: &str| {
            body["properties"][key].as_array().and_then(|a| {
                a.iter().position(|i| {
                    i["name"]
                        .as_str()
                        .is_some_and(|x| x.eq_ignore_ascii_case(n))
                })
            })
        };
        let items = |body: &Value| {
            body["properties"][key]
                .as_array()
                .cloned()
                .unwrap_or_default()
        };
        match (verb, name) {
            ("list", _) => Ok(OpOutput::json(
                json!({"value": items(&self.view(ctx, previous))}),
            )),
            ("get", Some(n)) => {
                let view = self.view(ctx, previous);
                find(&view, &n)
                    .map(|i| OpOutput::json(items(&view)[i].clone()))
                    .ok_or_else(|| not_found(&format!("'{n}'")))
            }
            ("put", Some(n)) => {
                check_etag(input, Some(&previous))?;
                let mut body = previous.clone();
                let mut list = items(&body);
                let mut item = input.body.clone();
                item["name"] = json!(n);
                let at = find(&body, &n);
                match at {
                    Some(i) => list[i] = item,
                    None => list.push(item),
                }
                body["properties"][key] = Value::Array(list);
                rules::validate(engine, sb, &display, &body)?;
                let stored = self.settle(ctx, rec, Some(&previous), body)?;
                let view = self.view(ctx, stored);
                let i = find(&view, &n).unwrap_or_default();
                Ok(OpOutput::json_status(
                    if at.is_none() { 201 } else { 200 },
                    items(&view)[i].clone(),
                ))
            }
            ("delete", Some(n)) => {
                check_etag(input, Some(&previous))?;
                let Some(i) = find(&previous, &n) else {
                    return Ok(OpOutput::json_status(204, Value::Null));
                };
                let mut body = previous.clone();
                let mut list = items(&body);
                list.remove(i);
                body["properties"][key] = Value::Array(list);
                rules::validate(engine, sb, &display, &body)?;
                self.settle(ctx, rec, Some(&previous), body)?;
                Ok(OpOutput::json_status(200, Value::Null))
            }
            _ => Err(CloudError::invalid("bad path")),
        }
    }

    /// The network interfaces in any backend pool or NAT rule of the load balancer.
    fn network_interfaces(&self, ctx: &RequestContext, id: &str) -> Result<OpOutput, CloudError> {
        let lb = id.rsplit_once('/').map(|(l, _)| l).unwrap_or_default();
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let rec = engine
            .get(sb, LB, &lb.to_ascii_lowercase())
            .ok_or_else(|| lb_not_found(lb))?;
        let prefix = format!("{lb}/").to_ascii_lowercase();
        let value: Vec<Value> = refs::interfaces(engine, sb, rec.body["id"].as_str().unwrap_or(lb))
            .into_iter()
            .filter(|n| {
                n.body["properties"]["ipConfigurations"]
                    .to_string()
                    .to_ascii_lowercase()
                    .contains(&prefix)
            })
            .map(|n| n.body)
            .collect();
        Ok(OpOutput::json(json!({ "value": value })))
    }

    fn crud(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        id: &str,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let Some(binding) = meta.crud else {
            return Err(CloudError::not_implemented("loadbalancer", meta.name));
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let previous = engine.get(sb, LB, &id.to_ascii_lowercase()).map(|r| r.body);
        match binding.verb {
            CrudVerb::Upsert => {
                check_etag(&input, previous.as_ref())?;
                let mut body = json!({"sku": {"name": "Basic"}, "location": null});
                overlay(&mut body, &input.body);
                if let Some(old) = &previous {
                    let moved = body["location"].as_str().is_some_and(|l| {
                        Some(l.to_ascii_lowercase().replace(' ', "").as_str())
                            != old["location"].as_str()
                    });
                    if moved {
                        return Err(CloudError::conflict(
                            "Changing property 'location' is not allowed.",
                        )
                        .with_code("InvalidResourceLocation"));
                    }
                    if old["sku"]["name"]
                        .as_str()
                        .zip(body["sku"]["name"].as_str())
                        .is_some_and(|(a, b)| !a.eq_ignore_ascii_case(b))
                    {
                        return Err(CloudError::invalid(
                            "Changing the SKU of a load balancer is not allowed.",
                        )
                        .with_code("SkuCannotBeChangedOnUpdate"));
                    }
                }
                rules::validate(engine, sb, id, &body)?;
            }
            CrudVerb::Delete => check_etag(&input, previous.as_ref())?,
            _ => {}
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                if let Some(rec) = engine.get(sb, LB, &id.to_ascii_lowercase()) {
                    let body = rec.body.clone();
                    let stored = self.settle(ctx, rec, previous.as_ref(), body)?;
                    out.body = Body::Json(self.view(ctx, stored));
                }
            }
            CrudVerb::Read => {
                if let Some(body) = previous {
                    out.body = Body::Json(self.view(ctx, body));
                }
            }
            CrudVerb::List => {
                if let Body::Json(list) = &mut out.body {
                    for item in list["value"].as_array_mut().into_iter().flatten() {
                        *item = self.view(ctx, item.take());
                    }
                }
            }
            CrudVerb::Delete => {
                refs::link(engine, sb, previous.as_ref(), None)?;
                delete_descendants(engine, sb, id);
            }
            _ => {}
        }
        Ok(out)
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = arm_id(&input.path);
        if meta.name == "LoadBalancerNetworkInterfaces_List" {
            return self.network_interfaces(ctx, &id);
        }
        if meta.crud.is_some() {
            return self.crud(ctx, meta, &id, input);
        }
        let verb = match meta.name.rsplit('_').next() {
            Some("CreateOrUpdate") => "put",
            Some("Get") => "get",
            Some("List") => "list",
            Some("Delete") => "delete",
            _ => return Err(CloudError::not_implemented("loadbalancer", meta.name)),
        };
        self.child(ctx, verb, &id, &input)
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
