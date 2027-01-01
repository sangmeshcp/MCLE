#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod documents;
mod maintenance;
mod params;
mod patch;
mod store;

use mcle_engine_config::ConfigEngine;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_kms::KmsEngine;
use mcle_engine_secrets::SecretsEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use std::sync::Arc;

/// Parameters live in the config engine; other Systems Manager resources stay generic CRUD.
pub struct Ssm {
    generic: GenericCrudFacade,
    params: ConfigEngine,
    keys: KmsEngine,
    secrets: SecretsEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Ssm {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        params: ConfigEngine::new(host),
        keys: KmsEngine::new(host),
        secrets: SecretsEngine::new(host),
        host: host.clone(),
    })
}

// One change at a time: a handler reads records, changes them and writes them back.
// Making a key can take a while: waiting for this one leaves the worker free.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[async_trait::async_trait]
impl ServiceFacade for Ssm {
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
        let _turn = TURN.lock().await;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let name = meta.name;
        let out = match self.parameter_op(ctx, name, &input)? {
            Some(out) => Some(out),
            None => match self.document_op(ctx, name, &input)? {
                Some(out) => Some(out),
                None => match self.maintenance_op(ctx, name, &input)? {
                    Some(out) => Some(out),
                    None => self.patch_op(ctx, name, &input)?,
                },
            },
        };
        if let Some(out) = out {
            return Ok(OpOutput::json(out));
        }
        self.generic.serve_now(ctx, meta, input)
    }
}
