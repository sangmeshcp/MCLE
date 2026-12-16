#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::catalog::REGIONS;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static GATEWAY: Kind = Kind::new("transit.gateway", "Transit gateway");
static CONNECTION: Kind = Kind::new("transit.connection", "Transit gateway connection");

const NETWORK_TYPES: [&str; 7] = [
    "vpc",
    "classic",
    "directlink",
    "gre_tunnel",
    "unbound_gre_tunnel",
    "power_virtual_server",
    "redundant_gre",
];
const BASE: &str = "https://transit.cloud.ibm.com/v1";

pub struct TransitGateway {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(TransitGateway {
        records: Records::new(host),
    })
}

fn bad(msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_code("bad_request")
}

fn view(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    v
}

impl TransitGateway {
    fn gateway(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let mut g = self.records.get(ctx, &GATEWAY, id)?;
        let conns = self.records.children(ctx, &CONNECTION, "/_gateway", id);
        g["connection_count"] = json!(conns.len());
        Ok(g)
    }

    fn create_gateway(&self, ctx: &RequestContext, body: &Value) -> Result<OpOutput, CloudError> {
        let name = body["name"]
            .as_str()
            .filter(|n| !n.is_empty() && n.len() <= 63)
            .ok_or_else(|| bad("name is required"))?;
        let location = body["location"]
            .as_str()
            .ok_or_else(|| bad("location is required"))?;
        if !REGIONS.contains(&location) {
            return Err(bad(format!("{location} is not a transit gateway location"))
                .with_code("invalid_location"));
        }
        if self
            .records
            .all(ctx, &GATEWAY)
            .iter()
            .any(|g| g["name"] == name)
        {
            return Err(
                conflict(format!("A transit gateway named {name} already exists"))
                    .with_code("transit_gateway_name_conflict"),
            );
        }
        let (_, rg, _) = records::scope(ctx);
        let rg = body["resource_group"]["id"]
            .as_str()
            .unwrap_or(&rg)
            .to_string();
        let id = self.records.uuid();
        let now = self.records.now();
        let g = json!({
            "id": id, "name": name, "location": location, "global": body["global"].as_bool().unwrap_or(false),
            "crn": records::crn(ctx, "transit", "global", "", "gateway", &id),
            "status": "available", "created_at": now, "updated_at": now,
            "gre_enhanced_route_propagation": body["gre_enhanced_route_propagation"].as_bool().unwrap_or(false),
            "connection_needs_attention": false, "connection_count": 0,
            "resource_group": {"id": rg, "href": format!("https://resource-controller.cloud.ibm.com/v2/resource_groups/{rg}")},
        });
        self.records.create(ctx, &GATEWAY, &id, g.clone())?;
        Ok(OpOutput::json_status(201, g))
    }

    fn update(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        key: &str,
        body: &Value,
        fields: &[&str],
    ) -> Result<Value, CloudError> {
        let mut patch = Map::new();
        for f in fields {
            if let Some(v) = body.get(*f).filter(|v| !v.is_null()) {
                patch.insert((*f).into(), v.clone());
            }
        }
        self.records.patch(ctx, kind, key, &Value::Object(patch))
    }

    fn create_connection(
        &self,
        ctx: &RequestContext,
        gw: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        self.gateway(ctx, gw)?;
        let ty = body["network_type"]
            .as_str()
            .filter(|t| NETWORK_TYPES.contains(t))
            .ok_or_else(|| bad("network_type is invalid"))?;
        let network = body["network_id"].as_str().unwrap_or_default();
        if matches!(ty, "vpc" | "directlink" | "power_virtual_server")
            && !network.starts_with("crn:")
        {
            return Err(bad("network_id must be the CRN of the network"));
        }
        let conns = self.records.children(ctx, &CONNECTION, "/_gateway", gw);
        if !network.is_empty() && conns.iter().any(|c| c["network_id"] == network) {
            return Err(conflict("The network is already connected to this gateway")
                .with_code("network_already_connected"));
        }
        let name = body["name"]
            .as_str()
            .map_or_else(|| format!("{ty}-{}", conns.len() + 1), str::to_string);
        if conns.iter().any(|c| c["name"] == name.as_str()) {
            return Err(
                conflict(format!("A connection named {name} already exists"))
                    .with_code("connection_name_conflict"),
            );
        }
        let id = self.records.uuid();
        let now = self.records.now();
        let mut c = json!({
            "id": id, "name": name, "network_type": ty, "status": "attached", "created_at": now, "updated_at": now,
            "prefix_filters": [], "prefix_filters_default": body["prefix_filters_default"].as_str().unwrap_or("permit"),
            "_gateway": gw,
        });
        if !network.is_empty() {
            c["network_id"] = json!(network);
            c["network_account_id"] = json!(records::scope(ctx).0);
        }
        if ty == "classic" {
            c["network_account_id"] = json!(records::scope(ctx).0);
        }
        for k in [
            "base_connection_id",
            "local_gateway_ip",
            "remote_gateway_ip",
            "local_tunnel_ip",
            "remote_tunnel_ip",
            "remote_bgp_asn",
            "zone",
        ] {
            if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                c[k] = v.clone();
            }
        }
        self.records
            .create(ctx, &CONNECTION, &format!("{gw}/{id}"), c.clone())?;
        Ok(OpOutput::json_status(201, view(&c)))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("id").unwrap_or_default().to_string();
        let gw = input
            .param("transit_gateway_id")
            .unwrap_or_default()
            .to_string();
        let body = &input.body;
        match op {
            "list_gateway_locations" => {
                let ls: Vec<Value> = REGIONS
                    .iter()
                    .map(|r| json!({"name": r, "type": "region", "billing_location": r.split('-').next()}))
                    .collect();
                Ok(OpOutput::json(json!({"locations": ls})))
            }
            "list_transit_gateways" => {
                let gs: Vec<Value> = self
                    .records
                    .all(ctx, &GATEWAY)
                    .iter()
                    .filter_map(|g| self.gateway(ctx, g["id"].as_str().unwrap_or_default()).ok())
                    .collect();
                Ok(OpOutput::json(
                    json!({"transit_gateways": gs, "limit": 50, "first": {"href": format!("{BASE}/transit_gateways?limit=50")}}),
                ))
            }
            "create_transit_gateway" => self.create_gateway(ctx, body),
            "get_transit_gateway" => Ok(OpOutput::json(self.gateway(ctx, &id)?)),
            "update_transit_gateway" => {
                self.gateway(ctx, &id)?;
                self.update(
                    ctx,
                    &GATEWAY,
                    &id,
                    body,
                    &["name", "global", "gre_enhanced_route_propagation"],
                )?;
                Ok(OpOutput::json(self.gateway(ctx, &id)?))
            }
            "delete_transit_gateway" => {
                if self.gateway(ctx, &id)?["connection_count"] != 0 {
                    return Err(conflict("The transit gateway still has connections")
                        .with_code("transit_gateway_has_connections"));
                }
                self.records.delete(ctx, &GATEWAY, &id)?;
                Ok(OpOutput::empty(204))
            }
            "list_transit_gateway_connections" => {
                self.gateway(ctx, &gw)?;
                let cs: Vec<Value> = self
                    .records
                    .children(ctx, &CONNECTION, "/_gateway", &gw)
                    .iter()
                    .filter(|c| input.query("name").is_none_or(|n| c["name"] == n))
                    .map(view)
                    .collect();
                Ok(OpOutput::json(
                    json!({"connections": cs, "limit": 50, "first": {"href": format!("{BASE}/transit_gateways/{gw}/connections")}}),
                ))
            }
            "create_transit_gateway_connection" => self.create_connection(ctx, &gw, body),
            "get_transit_gateway_connection" => {
                self.gateway(ctx, &gw)?;
                let c = self
                    .records
                    .find(ctx, &CONNECTION, &format!("{gw}/{id}"))
                    .ok_or_else(|| not_found("Connection", &id))?;
                Ok(OpOutput::json(view(&c)))
            }
            "update_transit_gateway_connection" => {
                self.gateway(ctx, &gw)?;
                let c = self.update(
                    ctx,
                    &CONNECTION,
                    &format!("{gw}/{id}"),
                    body,
                    &["name", "prefix_filters_default"],
                )?;
                Ok(OpOutput::json(view(&c)))
            }
            "delete_transit_gateway_connection" => {
                self.gateway(ctx, &gw)?;
                self.records
                    .delete(ctx, &CONNECTION, &format!("{gw}/{id}"))?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(CloudError::not_implemented("transitgateway", op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for TransitGateway {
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
        self.handle(ctx, &input, meta.name)
    }
}
