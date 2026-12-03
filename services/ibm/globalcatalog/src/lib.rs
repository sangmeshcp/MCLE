#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::catalog;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// The catalog of services the resource controller provisions (see `mcle_cloud_ibm::catalog`).
pub struct GlobalCatalog;

pub fn facade(_host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(GlobalCatalog)
}

fn page(items: Vec<Value>) -> OpOutput {
    let n = items.len();
    OpOutput::json(
        json!({"offset": 0, "limit": 200, "count": n, "resource_count": n, "resources": items}),
    )
}

/// Matches a `q` search: a bare word is the entry name; `name:x`, `kind:x` and `active:x`
/// terms must all hold.
fn matches(entry: &Value, q: &str) -> bool {
    q.split([' ', '+'])
        .filter(|t| !t.is_empty())
        .all(|t| match t.split_once(':') {
            Some(("name", v)) => entry["name"] == v,
            Some(("kind", v)) => entry["kind"] == v,
            Some(("active", v)) => entry["active"].as_bool() == Some(v == "true"),
            Some(_) => true,
            None => entry["name"] == t,
        })
}

#[async_trait::async_trait]
impl ServiceFacade for GlobalCatalog {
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
        _ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = input.param("id").unwrap_or_default();
        match meta.name {
            "list_catalog_entries" => {
                let q = input.query("q").unwrap_or_default();
                Ok(page(
                    catalog::services()
                        .into_iter()
                        .filter(|e| matches(e, q))
                        .collect(),
                ))
            }
            "get_catalog_entry" => catalog::entry(id)
                .map(OpOutput::json)
                .ok_or_else(|| not_found("Catalog entry", id)),
            _ => {
                let entry = catalog::entry(id).ok_or_else(|| not_found("Catalog entry", id))?;
                Ok(page(match (entry["kind"].as_str(), input.param("kind")) {
                    (Some("service"), Some("plan" | "flavor")) => catalog::plans(id),
                    (Some("plan"), Some("deployment")) => catalog::deployments(id),
                    _ => Vec::new(),
                }))
            }
        }
    }
}
