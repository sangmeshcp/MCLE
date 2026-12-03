#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

/// Generic ARM CRUD; a cache reports its host name and access keys.
pub struct Redis {
    generic: GenericCrudFacade,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Redis {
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

#[async_trait::async_trait]
impl ServiceFacade for Redis {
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
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if meta.name == "Redis_ListKeys" {
            let cache = id
                .trim_end_matches("/listKeys")
                .trim_end_matches("/listkeys");
            let name = cache.rsplit('/').next().unwrap_or_default();
            if engine
                .get(sb, "redis", &cache.to_ascii_lowercase())
                .is_none()
            {
                return Err(CloudError::not_found(format!(
                    "The Resource 'Microsoft.Cache/Redis/{name}' was not found."
                ))
                .with_code("ResourceNotFound"));
            }
            return Ok(OpOutput::json(
                json!({"primaryKey": key(cache, 1), "secondaryKey": key(cache, 2)}),
            ));
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("redis", meta.name))?;
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match (binding.resource, binding.verb) {
            ("redis", CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, "redis", &id.to_ascii_lowercase()) {
                    let name = id.rsplit('/').next().unwrap_or_default();
                    let mut body = rec.body.clone();
                    body["properties"]["hostName"] =
                        json!(format!("{name}.redis.cache.windows.net"));
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            ("redis", CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}
