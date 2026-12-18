#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const CONNECTION: &str = "servicenetworking_connection";
const OPERATION: &str = "servicenetworking_operation";

/// Private service connections between a consumer VPC and a producer service. Connections
/// are matched by network name, so `projects/{number}` and `projects/{id}` forms agree.
pub struct ServiceNetworking {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(ServiceNetworking {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

fn network_name(network: &str) -> &str {
    network.rsplit('/').next().unwrap_or(network)
}

fn peering(service: &str) -> String {
    service.replace('.', "-")
}

fn invalid(msg: &str) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("INVALID_ARGUMENT")
}

fn valid_network(network: &str) -> bool {
    let parts: Vec<&str> = network.split('/').collect();
    parts.len() == 5
        && parts[0] == "projects"
        && parts[2] == "global"
        && parts[3] == "networks"
        && !parts[1].is_empty()
        && !parts[4].is_empty()
}

fn not_found(network: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("Connection for network '{network}' was not found"),
    )
    .with_code("NOT_FOUND")
}

impl ServiceNetworking {
    fn service(input: &OpInput) -> String {
        input.param("servicesId").unwrap_or_default().to_string()
    }

    fn parent(input: &OpInput) -> String {
        format!("services/{}/connections/", Self::service(input))
    }

    fn connections(&self, ctx: &RequestContext, input: &OpInput) -> Vec<CrudRecord> {
        let parent = Self::parent(input);
        self.engine
            .list(&ctx.sandbox, CONNECTION, &parent)
            .into_iter()
            .filter(|r| r.parent == parent)
            .collect()
    }

    fn find(&self, ctx: &RequestContext, input: &OpInput, network: &str) -> Option<CrudRecord> {
        let want = network_name(network);
        self.connections(ctx, input)
            .into_iter()
            .find(|r| r.name == want)
    }

    fn operation(&self, ctx: &RequestContext, response: Value) -> Result<Value, CloudError> {
        let id = self.host.ids.pick_alphabet(20, b"0123456789abcdef");
        let name = format!("operations/pssn.p24-{id}");
        let body = json!({"name": name, "done": true, "response": response});
        let t = CrudTarget {
            id: name.clone(),
            name: id,
            parent: "operations/".into(),
        };
        self.engine
            .create(&ctx.sandbox, OPERATION, &t, body.clone())?;
        Ok(body)
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        Ok(match op {
            "services.connections.create" => {
                let network = input.body["network"].as_str().unwrap_or_default();
                if network.is_empty() {
                    return Err(invalid("Field 'network' is required."));
                }
                if !valid_network(network) {
                    return Err(invalid(
                        "Field 'network' must be projects/{project}/global/networks/{network}.",
                    ));
                }
                let service = Self::service(input);
                let mut body = input.body.clone();
                body["service"] = json!(format!("services/{service}"));
                body["peering"] = json!(peering(&service));
                if let Some(old) = self.find(ctx, input, network) {
                    self.engine.replace(sb, old, body.clone())?;
                } else {
                    let net = network_name(network).to_string();
                    let t = CrudTarget {
                        id: format!("{}{net}", Self::parent(input)),
                        name: net,
                        parent: Self::parent(input),
                    };
                    self.engine.create(sb, CONNECTION, &t, body.clone())?;
                }
                let mut response = body;
                response["@type"] =
                    json!("type.googleapis.com/google.cloud.servicenetworking.v1.Connection");
                self.operation(ctx, response)?
            }
            "services.connections.list" => {
                let filter = input.query("network").map(network_name);
                let connections: Vec<Value> = self
                    .connections(ctx, input)
                    .into_iter()
                    .filter(|r| filter.is_none_or(|n| r.name == n))
                    .map(|r| r.body)
                    .collect();
                json!({"connections": connections})
            }
            "services.connections.patch" => {
                let network = input.body["network"].as_str().unwrap_or_default();
                let rec = self
                    .find(ctx, input, network)
                    .ok_or_else(|| not_found(network))?;
                let mut body = rec.body.clone();
                let mask = input.query("updateMask").unwrap_or("reservedPeeringRanges");
                for field in mask.split(',') {
                    let field = field.trim();
                    let field = if field == "reserved_peering_ranges" {
                        "reservedPeeringRanges"
                    } else {
                        field
                    };
                    body[field] = input.body[field].clone();
                }
                self.engine.replace(sb, rec, body.clone())?;
                body["@type"] =
                    json!("type.googleapis.com/google.cloud.servicenetworking.v1.Connection");
                self.operation(ctx, body)?
            }
            "services.connections.deleteConnection" => {
                let network = input.body["consumerNetwork"].as_str().unwrap_or_default();
                if network.is_empty() {
                    return Err(invalid("Field 'consumerNetwork' is required."));
                }
                let rec = self
                    .find(ctx, input, network)
                    .ok_or_else(|| not_found(network))?;
                self.engine.delete(sb, CONNECTION, &rec.id);
                self.operation(
                    ctx,
                    json!({"@type": "type.googleapis.com/google.protobuf.Empty"}),
                )?
            }
            "operations.get" => {
                let name = format!(
                    "operations/{}",
                    input.param("operationsId").unwrap_or_default()
                );
                self.engine
                    .get(sb, OPERATION, &name)
                    .ok_or_else(|| {
                        CloudError::new(
                            ErrorKind::NotFound,
                            format!("Operation '{name}' not found"),
                        )
                        .with_code("NOT_FOUND")
                    })?
                    .body
            }
            _ => return Err(CloudError::not_implemented("servicenetworking", op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ServiceNetworking {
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
        self.handle(ctx, meta.name, &input).map(OpOutput::json)
    }
}
