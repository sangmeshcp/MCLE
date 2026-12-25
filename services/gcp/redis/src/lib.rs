#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

/// Generic CRUD for Memorystore instances. With a data plane configured, an instance is a
/// Redis-compatible server, reached at its `host` and `port`, with AUTH when `authEnabled`.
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

/// A stable AUTH string for an instance.
fn auth_string(name: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut out = String::new();
    for round in 0..4u8 {
        for b in name.bytes().chain([round]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        out.push_str(&format!("{h:016x}"));
    }
    out[..32].to_string()
}

fn server_key(ctx: &RequestContext, name: &str) -> String {
    format!("{}/gcp-redis/{name}", ctx.sandbox.0)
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
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = self
                .generic
                .engine()
                .list_all_with_id_prefix(&ctx.sandbox, &name)
                .iter()
                .any(|r| r.id == name);
            if !exists {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{name}' was not found"),
                )
                .with_code("NOT_FOUND"));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        match meta.name {
            "projects.locations.instances.getAuthString" => {
                let name = iam::resource_name(&input);
                let rec = engine
                    .list_all_with_id_prefix(sb, &name)
                    .into_iter()
                    .find(|r| r.id == name)
                    .ok_or_else(|| {
                        CloudError::new(
                            ErrorKind::NotFound,
                            format!("Resource '{name}' was not found"),
                        )
                        .with_code("NOT_FOUND")
                    })?;
                return Ok(OpOutput::json(if rec.body["authEnabled"] == true {
                    json!({"authString": auth_string(&name)})
                } else {
                    json!({})
                }));
            }
            "projects.locations.instances.create" => {
                let name = format!(
                    "{}/instances/{}",
                    iam::resource_name(&input),
                    input.query("instanceId").unwrap_or_default()
                );
                let mut spec = Spec::new(Engine::Redis)
                    .version(input.body["redisVersion"].as_str().unwrap_or("REDIS_7_2"));
                if input.body["authEnabled"] == true {
                    spec = spec.password(auth_string(&name));
                }
                let exists = engine
                    .list_all_with_id_prefix(sb, &name)
                    .iter()
                    .any(|r| r.id == name);
                let key = server_key(ctx, &name);
                let mut input = input;
                if !exists {
                    if let Some(ep) = DbServers::of(&self.host)
                        .ensure(&key, &spec)
                        .await
                        .map_err(CloudError::internal)?
                    {
                        input.body["host"] = json!(ep.host);
                        input.body["port"] = json!(ep.port);
                    }
                }
                let out = self.generic.serve(ctx, meta, input).await;
                if out.is_err() && !exists {
                    DbServers::of(&self.host).release(&key).await;
                }
                let out = out?;
                return Ok(out);
            }
            "projects.locations.instances.delete" => {
                let name = iam::resource_name(&input);
                let out = self.generic.serve(ctx, meta, input).await?;
                DbServers::of(&self.host)
                    .release(&server_key(ctx, &name))
                    .await;
                return Ok(out);
            }
            _ => {}
        }
        self.generic.serve(ctx, meta, input).await
    }
}
