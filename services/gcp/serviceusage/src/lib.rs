#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const SERVICE: &str = "service";
const TYPES: &str = "type.googleapis.com/google.api.serviceusage.v1";

/// Which APIs are enabled on a project. Every API is known and starts out disabled.
pub struct ServiceUsage {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(ServiceUsage {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

impl ServiceUsage {
    fn view(&self, ctx: &RequestContext, parent: &str, svc: &str) -> Value {
        let name = format!("{parent}/services/{svc}");
        let state = self
            .engine
            .get(&ctx.sandbox, SERVICE, &name)
            .map_or("DISABLED".to_string(), |r| {
                r.body["state"].as_str().unwrap_or("DISABLED").to_string()
            });
        json!({
            "name": name,
            "parent": parent,
            "config": {"name": svc, "title": svc.split('.').next().unwrap_or(svc)},
            "state": state,
        })
    }

    fn set(
        &self,
        ctx: &RequestContext,
        parent: &str,
        svc: &str,
        on: bool,
    ) -> Result<Value, CloudError> {
        let name = format!("{parent}/services/{svc}");
        let body = json!({"state": if on { "ENABLED" } else { "DISABLED" }});
        match self.engine.get(&ctx.sandbox, SERVICE, &name) {
            Some(r) => {
                self.engine.replace(&ctx.sandbox, r, body)?;
            }
            None => {
                let t = CrudTarget {
                    id: name,
                    name: svc.to_string(),
                    parent: format!("{parent}/services/"),
                };
                self.engine.create(&ctx.sandbox, SERVICE, &t, body)?;
            }
        }
        Ok(self.view(ctx, parent, svc))
    }

    fn operation(&self, response: Value) -> OpOutput {
        OpOutput::json(json!({
            "name": format!("operations/acat.p2-{}", self.host.ids.hex(24)),
            "done": true,
            "response": response,
        }))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ServiceUsage {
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
        let parent = format!(
            "{}/{}",
            input.param("v1Id").unwrap_or("projects"),
            input.param("v1Id1").unwrap_or_default()
        );
        let svc = input.param("servicesId").unwrap_or_default();
        Ok(match meta.name {
            "services.get" => OpOutput::json(self.view(ctx, &parent, svc)),
            "services.enable" => {
                let s = self.set(ctx, &parent, svc, true)?;
                self.operation(
                    json!({"@type": format!("{TYPES}.EnableServiceResponse"), "service": s}),
                )
            }
            "services.disable" => {
                let s = self.set(ctx, &parent, svc, false)?;
                self.operation(
                    json!({"@type": format!("{TYPES}.DisableServiceResponse"), "service": s}),
                )
            }
            "services.batchEnable" => {
                let mut services = Vec::new();
                for id in input.body["serviceIds"].as_array().into_iter().flatten() {
                    services.push(self.set(ctx, &parent, id.as_str().unwrap_or_default(), true)?);
                }
                self.operation(json!({"@type": format!("{TYPES}.BatchEnableServicesResponse"), "services": services}))
            }
            "services.batchGet" => {
                let services: Vec<Value> = input
                    .query
                    .iter()
                    .filter(|(k, _)| k == "names")
                    .map(|(_, n)| {
                        let svc = n.rsplit('/').next().unwrap_or_default();
                        self.view(ctx, &parent, svc)
                    })
                    .collect();
                OpOutput::json(json!({"services": services}))
            }
            "services.list" => {
                let only_enabled = input
                    .query("filter")
                    .is_some_and(|f| f.replace(' ', "").contains("state:ENABLED"));
                let prefix = format!("{parent}/services/");
                let services: Vec<Value> = self
                    .engine
                    .list(&ctx.sandbox, SERVICE, &prefix)
                    .into_iter()
                    .filter(|r| r.parent == prefix)
                    .map(|r| self.view(ctx, &parent, &r.name))
                    .filter(|v| !only_enabled || v["state"] == "ENABLED")
                    .collect();
                OpOutput::json(if services.is_empty() {
                    json!({})
                } else {
                    json!({"services": services})
                })
            }
            _ => return Err(CloudError::not_implemented("serviceusage", meta.name)),
        })
    }
}
