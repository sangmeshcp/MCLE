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

const BATCH_LIMIT: usize = 20;

fn invalid(msg: String) -> CloudError {
    CloudError::invalid(msg).with_code("INVALID_ARGUMENT")
}

fn valid_service(svc: &str) -> bool {
    svc.contains('.')
        && svc.len() <= 253
        && svc
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && !svc.starts_with(['.', '-'])
        && !svc.ends_with(['.', '-'])
}

fn check_service(svc: &str) -> Result<(), CloudError> {
    if valid_service(svc) {
        Ok(())
    } else {
        Err(invalid(format!("Invalid service name '{svc}'.")))
    }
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

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let parent = format!(
            "{}/{}",
            input.param("v1Id").unwrap_or("projects"),
            input.param("v1Id1").unwrap_or_default()
        );
        let svc = input.param("servicesId").unwrap_or_default();
        if matches!(
            meta.name,
            "services.get" | "services.enable" | "services.disable"
        ) {
            check_service(svc)?;
        }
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
                let ids: Vec<&str> = input.body["serviceIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if ids.is_empty() || ids.len() > BATCH_LIMIT {
                    return Err(invalid(format!(
                        "serviceIds must contain between 1 and {BATCH_LIMIT} services."
                    )));
                }
                for id in &ids {
                    check_service(id)?;
                }
                let mut services = Vec::new();
                for id in ids {
                    services.push(self.set(ctx, &parent, id, true)?);
                }
                self.operation(json!({"@type": format!("{TYPES}.BatchEnableServicesResponse"), "services": services}))
            }
            "services.batchGet" => {
                let names: Vec<&str> = input
                    .query
                    .iter()
                    .filter(|(k, _)| k == "names")
                    .map(|(_, n)| n.as_str())
                    .collect();
                if names.len() > BATCH_LIMIT {
                    return Err(invalid(format!(
                        "names must contain at most {BATCH_LIMIT} services."
                    )));
                }
                let mut services = Vec::new();
                for n in names {
                    let svc = n.rsplit('/').next().unwrap_or_default();
                    if n != format!("{parent}/services/{svc}") {
                        return Err(invalid(format!(
                            "Service name '{n}' does not belong to '{parent}'."
                        )));
                    }
                    check_service(svc)?;
                    services.push(self.view(ctx, &parent, svc));
                }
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
