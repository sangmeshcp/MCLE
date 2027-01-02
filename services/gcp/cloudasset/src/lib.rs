#![forbid(unsafe_code)]
//! Cloud Asset Inventory over the resources MCLE holds. It stores nothing: each request lists
//! the services through their own operations.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

mod query;
mod types;

use mcle_cloud_gcp::aip::invalid;
use mcle_cloud_gcp::{lists, project_number, query as param, ts};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use types::{Asset, TYPES};

struct Inventory {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Inventory { host: host.clone() })
}

/// The values of a repeated query parameter, however the client sends them.
fn values<'a>(input: &'a OpInput, name: &str) -> Vec<&'a str> {
    input
        .query
        .iter()
        .filter(|(k, _)| k == name)
        .flat_map(|(_, v)| v.split(','))
        .filter(|v| !v.is_empty())
        .collect()
}

fn refuse(input: &OpInput, names: &[&str]) -> Result<(), CloudError> {
    match names
        .iter()
        .find(|n| param(input, n).is_some_and(|v| !v.is_empty()))
    {
        Some(name) => Err(invalid(format!("MCLE does not support {name}."))),
        None => Ok(()),
    }
}

impl Inventory {
    /// The project of the scope, by id.
    fn project(&self, ctx: &RequestContext, input: &OpInput) -> Result<String, CloudError> {
        if input.param("v1Id") != Some("projects") {
            return Err(invalid("MCLE supports only a project as the scope."));
        }
        let project = input.param("v1Id1").unwrap_or_default();
        Ok(mcle_cloud_gcp::iam::project_id(
            &self.host,
            &ctx.sandbox,
            project,
        ))
    }

    /// The assets of the wanted types, in name order.
    async fn assets(
        &self,
        ctx: &RequestContext,
        project: &str,
        wanted: &[&str],
    ) -> Result<Vec<Asset>, CloudError> {
        let mut kinds = Vec::new();
        for pattern in wanted {
            let found: Vec<_> = TYPES
                .iter()
                .filter(|t| match pattern.strip_suffix(".*") {
                    Some(start) => t.asset_type.starts_with(start),
                    None => t.asset_type == *pattern,
                })
                .collect();
            if found.is_empty() {
                return Err(invalid(format!(
                    "MCLE does not list assets of type {pattern:?}."
                )));
            }
            kinds.extend(found);
        }
        if wanted.is_empty() {
            kinds = TYPES.iter().collect();
        }
        kinds.sort_by_key(|t| t.asset_type);
        kinds.dedup_by_key(|t| t.asset_type);
        let mut all = Vec::new();
        for kind in kinds {
            all.extend(types::list(&self.host, ctx, project, kind).await?);
        }
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    async fn search(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        refuse(input, &["orderBy", "readMask"])?;
        let project = self.project(ctx, input)?;
        let terms = query::parse(param(input, "query").unwrap_or_default())?;
        let number = project_number(&project);
        let results = self
            .assets(ctx, &project, &values(input, "assetTypes"))
            .await?
            .into_iter()
            .map(|a| a.result(&number))
            .filter(|r| query::matches(&terms, r))
            .collect();
        page(input, "results", results)
    }

    async fn list(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        refuse(input, &["readTime", "relationshipTypes"])?;
        let project = self.project(ctx, input)?;
        let content = param(input, "contentType").unwrap_or_default();
        let resource = match content {
            "" | "CONTENT_TYPE_UNSPECIFIED" => false,
            "RESOURCE" => true,
            other => {
                return Err(invalid(format!(
                    "MCLE does not support contentType {other}."
                )))
            }
        };
        let number = project_number(&project);
        let assets = self
            .assets(ctx, &project, &values(input, "assetTypes"))
            .await?
            .into_iter()
            .map(|a| a.listed(&number, resource))
            .collect();
        let mut body = page(input, "assets", assets)?;
        body["readTime"] = json!(ts(self.host.clock.now()));
        Ok(body)
    }
}

/// Paging as elsewhere; the query parameter `filter` does not exist here.
fn page(input: &OpInput, field: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    refuse(input, &["filter"])?;
    lists::page(input, field, items)
}

#[async_trait::async_trait]
impl ServiceFacade for Inventory {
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
        Ok(OpOutput::json(match meta.name {
            "searchAllResources" => self.search(ctx, &input).await?,
            "assets.list" => self.list(ctx, &input).await?,
            name => return Err(CloudError::not_implemented("cloudasset", name)),
        }))
    }
}
