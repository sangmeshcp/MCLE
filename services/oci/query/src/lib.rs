#![forbid(unsafe_code)]
//! OCI Search over the resources MCLE holds. It stores nothing: each hit is what the service's
//! own list operation shows the caller.

#[path = "../gen/mod.rs"]
pub mod gen;

mod query;
mod types;

use mcle_cloud_oci::ocid::invalid;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

struct Search {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Search { host: host.clone() })
}

fn number(input: &OpInput, name: &str) -> Result<Option<usize>, CloudError> {
    match input.query(name) {
        Some(v) => v
            .parse()
            .map(Some)
            .map_err(|_| invalid(format!("{name} must be a number"))),
        None => Ok(None),
    }
}

impl Search {
    async fn search(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        if b["matchingContextType"]
            .as_str()
            .is_some_and(|t| t != "NONE")
        {
            return Err(invalid("MCLE does not highlight matching context"));
        }
        let query = match b["type"].as_str() {
            Some("Structured") => query::structured(b["query"].as_str().unwrap_or_default())?,
            Some("FreeText") => query::free_text(b["text"].as_str().unwrap_or_default())?,
            _ => return Err(invalid("type must be Structured or FreeText")),
        };
        let mut found: Vec<Value> = types::search(&self.host, ctx, &query).await?;
        found.retain(|r| query.matches(r));
        found.sort_by(|a, b| a["identifier"].as_str().cmp(&b["identifier"].as_str()));
        let start = number(input, "page")?.unwrap_or(0).min(found.len());
        let limit = number(input, "limit")?.filter(|n| *n > 0).unwrap_or(100);
        let end = start.saturating_add(limit).min(found.len());
        let out = OpOutput::json(json!({"items": found[start..end]}));
        Ok(match end < found.len() {
            true => out.with_header("opc-next-page", end.to_string()),
            false => out,
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Search {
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
        match meta.name {
            "SearchResources" => self.search(ctx, &input).await,
            name => Err(CloudError::not_implemented("query", name)),
        }
    }
}
