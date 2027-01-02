#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod admin;
mod backups;
mod data;

use mcle_cloud_gcp::emulator::{self, Records};
use mcle_engine_crud::CrudEngine;
use mcle_engine_dbserver::{DbServers, Endpoint, Engine, Spec};
use mcle_engine_upstream::Grpc;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, GrpcDescriptors, Host, MessageSink, MessageSource, OpId, OpInput,
    OpMeta, OpOutput, RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
    StreamOp,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// What a sandbox holds on the emulator: what a client calls each thing, and what the emulator
/// does.
#[derive(Default)]
struct Tracked {
    instances: HashMap<(SandboxId, String), String>,
    databases: HashMap<(SandboxId, String), String>,
}

/// Spanner: administration is MCLE's own state, data lives in Google's emulator.
pub struct Spanner {
    host: Host,
    records: Records,
    descriptors: Option<&'static GrpcDescriptors>,
    grpc: OnceLock<Result<Grpc, String>>,
    tracked: Mutex<Tracked>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Spanner {
        host: host.clone(),
        records: Records(CrudEngine::new(host)),
        descriptors: adapter.grpc(),
        grpc: OnceLock::new(),
        tracked: Mutex::default(),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, message)
}

impl Spanner {
    fn grpc(&self) -> Result<&Grpc, CloudError> {
        let built = self.grpc.get_or_init(|| match self.descriptors {
            Some(d) => Grpc::new(d),
            None => Err("the adapter has no gRPC descriptors".into()),
        });
        built.as_ref().map_err(|e| CloudError::internal(e.clone()))
    }

    fn active(&self) -> bool {
        DbServers::of(&self.host).active(Engine::Spanner)
    }

    async fn endpoint(&self) -> Result<Endpoint, CloudError> {
        let spec = Spec::new(Engine::Spanner);
        emulator::server(&self.host, "Spanner", "gcp-spanner/emulator", &spec).await
    }

    fn tracked(&self) -> std::sync::MutexGuard<'_, Tracked> {
        self.tracked.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Spanner {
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
        mcle_cloud_gcp::refuse_dry_run(&input)?;
        self.sweep().await;
        match meta.name.strip_prefix(data::PREFIX) {
            Some(call) => self.data_rest(ctx, call, &input).await,
            None => self.admin(ctx, meta.name, &input).await,
        }
    }

    fn stream_ops(&self) -> &'static [StreamOp] {
        data::STREAMS
    }

    async fn dispatch_stream(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        self.sweep().await;
        self.data_grpc(ctx, op, input, output).await
    }
}
