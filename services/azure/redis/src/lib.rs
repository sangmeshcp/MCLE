#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::sas::{current_keys, key, regenerate_keys};
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

/// Generic ARM CRUD; a cache reports its host name and access keys.
pub struct Redis {
    generic: GenericCrudFacade,
    host: Host,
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
        host: host.clone(),
    })
}

fn server_key(ctx: &RequestContext, id: &str) -> String {
    format!("{}/azure-redis/{}", ctx.sandbox.0, id.to_ascii_lowercase())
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
        if meta.name == "Redis_CheckNameAvailability" {
            let name = input.body["name"].as_str().unwrap_or_default();
            if !global_names::valid_label(name, 1, 63, false) || name.contains("--") {
                return Err(CloudError::invalid(format!(
                    "The name '{name}' is not a valid cache name."
                ))
                .with_code("InvalidRequestBody"));
            }
            if !global_names::available(engine, sb, "Microsoft.Cache/redis", name) {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    format!("The name '{name}' is not available."),
                )
                .with_code("NameNotAvailable"));
            }
            return Ok(OpOutput::empty(200));
        }
        if meta.name == "Redis_ListKeys" || meta.name == "Redis_RegenerateKey" {
            let cache = match id.rsplit_once('/') {
                Some((head, tail))
                    if tail.eq_ignore_ascii_case("listkeys")
                        || tail.eq_ignore_ascii_case("regeneratekey") =>
                {
                    head
                }
                _ => id.as_str(),
            };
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
            let keys = if meta.name == "Redis_ListKeys" {
                current_keys(engine, sb, cache, &[])
            } else {
                let kind = match input.body["keyType"].as_str() {
                    Some("Primary") => "PrimaryKey",
                    Some("Secondary") => "SecondaryKey",
                    _ => {
                        return Err(CloudError::invalid("keyType must be Primary or Secondary.")
                            .with_code("InvalidRequestBody"))
                    }
                };
                // The running server's password is the first primary key.
                if kind == "PrimaryKey" && DbServers::of(&self.host).active(Engine::Redis) {
                    return Err(CloudError::not_implemented(
                        "redis",
                        "Redis_RegenerateKey of the primary key with a Redis data plane",
                    ));
                }
                regenerate_keys(engine, sb, cache, &[], &json!({"keyType": kind}))?
            };
            return Ok(OpOutput::json(json!({
                "primaryKey": keys["primaryKey"], "secondaryKey": keys["secondaryKey"],
            })));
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
                    let p = &mut body["properties"];
                    p["hostName"] = json!(format!("{name}.redis.cache.windows.net"));
                    let spec = Spec::new(Engine::Redis)
                        .version(p["redisVersion"].as_str().unwrap_or("6"))
                        .password(key(&id, 1));
                    if let Some(ep) = DbServers::of(&self.host)
                        .ensure(&server_key(ctx, &id), &spec)
                        .await
                        .map_err(CloudError::internal)?
                    {
                        p["hostName"] = json!(ep.host);
                        p["port"] = json!(ep.port);
                        p["sslPort"] = json!(ep.port);
                    }
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            ("redis", CrudVerb::Delete) => {
                delete_descendants(engine, sb, &id);
                DbServers::of(&self.host)
                    .release(&server_key(ctx, &id))
                    .await;
            }
            _ => {}
        }
        Ok(out)
    }
}
