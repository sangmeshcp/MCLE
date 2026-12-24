use crate::authz::{AuthzRequest, Decision, PolicySet};
use crate::cloud::CloudId;
use crate::context::{Principal, RequestContext};
use crate::crud::CrudShaper;
use crate::error::CloudError;
use crate::event::CloudEvent;
use crate::inspect::Inspector;
use crate::io::{OpInput, OpOutput, RequestHead};
use crate::lro::LroOperation;
use crate::manifest::ServiceManifest;
use crate::meta::OpMeta;
use crate::route::{OpId, RouteTable};
use crate::scope::Scope;
use crate::upgrade::Upgrade;
use crate::SandboxId;
use bytes::Bytes;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

pub use crate::route::{RouteHit, RouteRequest};

/// A streaming method a facade serves itself, having no REST form to transcode to (RFC 0008).
#[derive(Clone, Copy, Debug)]
pub struct StreamOp {
    /// `package.Service/Method`.
    pub method: &'static str,
    /// The op whose [`OpMeta`] governs IAM, faults and coverage. Its resource is read from the
    /// first message.
    pub op: OpId,
}

/// The messages a client sends on a stream, in proto3 JSON.
#[async_trait::async_trait]
pub trait MessageSource: Send {
    /// `None` once the client has finished sending. Cancel-safe.
    async fn recv(&mut self) -> Option<Result<Value, CloudError>>;
}

/// The messages sent back on a stream, in proto3 JSON.
#[async_trait::async_trait]
pub trait MessageSink: Send {
    /// Waits while the client is not reading. An error ends the stream with that status.
    async fn send(&mut self, message: Value) -> Result<(), CloudError>;
}

#[async_trait::async_trait]
pub trait ServiceFacade: Send + Sync + 'static {
    fn manifest(&self) -> &'static ServiceManifest;
    fn routes(&self) -> &'static RouteTable;
    fn ops(&self) -> &'static [OpMeta];
    fn op_meta(&self, op: OpId) -> &'static OpMeta {
        &self.ops()[op.0 as usize]
    }
    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError>;
    /// Accepts a WebSocket upgrade on an operation (RFC 0015). Called after the request has
    /// passed the same authorization and faults as any other. An error refuses the upgrade
    /// with its HTTP status.
    async fn upgrade(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<Upgrade, CloudError> {
        let _ = (op, input);
        Err(CloudError::not_implemented(&ctx.service, &ctx.op))
    }
    fn stream_ops(&self) -> &'static [StreamOp] {
        &[]
    }
    /// Runs a stream opened on one of [`ServiceFacade::stream_ops`]. It may be dropped at any
    /// await point, when the client goes away.
    async fn dispatch_stream(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let _ = (op, input, output);
        Err(CloudError::not_implemented(&ctx.service, &ctx.op))
    }
    /// What this service holds that `/_mcle` can show.
    fn inspector(&self) -> Option<&dyn Inspector> {
        None
    }
    /// State was replaced. Restart the background work that stored records call for.
    ///
    /// `sandboxes` are those the new state holds. Must return at once, spawning what it needs,
    /// and be idempotent. Work started for the replaced state has to stop.
    fn restored(&self, sandboxes: &[SandboxId]) {
        let _ = sandboxes;
    }
}

#[derive(Clone, Copy, Debug)]
pub enum DetectionRule {
    HostSuffix(&'static str),
    HostContains(&'static str),
    AuthPrefix(&'static str),
    PathPrefix(&'static str),
    /// Path segments, `*` matching any one segment: `/*/v2.0/.well-known/openid-configuration`.
    PathPattern(&'static str),
    Header(&'static str),
}

/// Whether `path` has exactly the segments of `pattern`, `*` matching any one segment.
pub fn path_matches(pattern: &str, path: &str) -> bool {
    let seg = |s: &str| {
        s.trim_matches('/')
            .split('/')
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let (p, q) = (seg(pattern), seg(path));
    p.len() == q.len() && p.iter().zip(&q).all(|(a, b)| a == "*" || a == b)
}

/// The gRPC surface of a cloud (RFC 0008).
#[derive(Clone, Copy, Debug)]
pub struct GrpcDescriptors {
    /// Serialized `FileDescriptorSet`, including `google.api.http` options.
    pub file_set: &'static [u8],
    /// HTTP rules the cloud's service configuration substitutes for the ones in the protos.
    pub http_overrides: &'static [HttpOverride],
}

#[derive(Clone, Copy, Debug)]
pub struct HttpOverride {
    /// `package.Service/Method`.
    pub method: &'static str,
    pub verb: &'static str,
    /// Path template, as in `google.api.http`.
    pub path: &'static str,
    /// `""`, `"*"` or a field name.
    pub body: &'static str,
}

pub trait CloudAdapter: Send + Sync + 'static {
    fn cloud(&self) -> CloudId;
    fn grpc(&self) -> Option<&'static GrpcDescriptors> {
        None
    }
    fn detection_rules(&self) -> &'static [DetectionRule];
    fn is_fallback(&self) -> bool {
        false
    }
    /// Rewrites a request into the form the route tables use, before anything else reads it
    /// (AWS: a virtual-hosted S3 bucket becomes the first path segment).
    fn normalize_head(&self, head: RequestHead) -> RequestHead {
        head
    }
    fn route_request<'a>(&self, head: &'a RequestHead, body: &'a Value) -> RouteRequest<'a> {
        let _ = body;
        RouteRequest {
            method: &head.method,
            path: &head.path,
            query_keys: Vec::new(),
            target: head.header("x-amz-target"),
            action: None,
            service_hint: None,
        }
    }
    fn parse_body(&self, head: &RequestHead, raw: &Bytes) -> Result<Value, CloudError> {
        let _ = head;
        if raw.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(raw).or(Ok(Value::Null))
    }
    fn principal(&self, head: &RequestHead) -> Principal;
    /// The sandbox named by the request itself, for a call that carries no credential: the one
    /// in which the public identifier it names (a client id) was registered. Ignored when the
    /// request names a sandbox another way.
    fn sandbox_hint(&self, head: &RequestHead, body: &Value) -> Option<SandboxId> {
        let _ = (head, body);
        None
    }
    fn scope(&self, head: &RequestHead, principal: &Principal, input: &OpInput) -> Scope;
    fn request_id_header(&self) -> &'static str;
    /// Wire protocol of a request to a service whose manifest declares `manifest_protocol`.
    fn request_protocol(&self, head: &RequestHead, manifest_protocol: &str) -> String {
        let _ = head;
        manifest_protocol.to_string()
    }
    /// API version the request asks for, if the cloud versions requests.
    fn api_version(&self, head: &RequestHead) -> Option<String> {
        let _ = head;
        None
    }
    fn render_output(&self, ctx: &RequestContext, protocol: &str, out: OpOutput) -> OpOutput {
        let _ = (ctx, protocol);
        out
    }
    fn render_error(&self, ctx: &RequestContext, protocol: &str, err: &CloudError) -> OpOutput;
    fn lro_renderer(&self) -> Option<Arc<dyn LroRenderer>> {
        None
    }
    fn crud_shaper(&self, protocol: &str) -> Option<Arc<dyn CrudShaper>> {
        let _ = protocol;
        None
    }
    fn env(&self, base_url: &str) -> Vec<(String, String)>;
}

pub trait Engine: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn reset(&self, sandbox: Option<&SandboxId>) {
        let _ = sandbox;
    }
}

#[async_trait::async_trait]
pub trait WireServer: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn default_port(&self) -> u16;
    async fn serve(&self, listener: std::net::TcpListener) -> Result<(), String>;
    /// What this server's clients stored that `/_mcle` can show.
    fn inspector(&self) -> Option<&dyn Inspector> {
        None
    }
}

pub trait IdentityProvider: Send + Sync + 'static {
    fn cloud(&self) -> CloudId;
    fn principal(&self, head: &RequestHead) -> Option<Principal>;
}

pub trait AuthzEvaluator: Send + Sync + 'static {
    fn cloud(&self) -> CloudId;
    fn evaluate(&self, req: &AuthzRequest, policies: &PolicySet) -> Decision;
}

pub trait LroRenderer: Send + Sync + 'static {
    fn render(&self, op: &LroOperation, base_url: &str) -> OpOutput;
}

pub trait TriggerSource: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn selects(&self, event: &CloudEvent) -> bool;
}

#[async_trait::async_trait]
pub trait TriggerSink: Send + Sync + 'static {
    fn name(&self) -> &str;
    async fn invoke(&self, events: &[CloudEvent]) -> Result<(), String>;
}

#[derive(Clone, Debug, Default)]
pub struct FunctionSpec {
    pub name: String,
    pub runtime: String,
    pub handler: String,
    pub code: String,
    pub env: BTreeMap<String, String>,
    pub timeout_ms: u64,
}

#[async_trait::async_trait]
pub trait FunctionRuntime: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn available(&self) -> bool;
    async fn invoke(&self, f: &FunctionSpec, payload: Bytes) -> Result<Bytes, CloudError>;
}

/// Credentials for pulling one image.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RegistryAuth {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RegistryAuth { .. }")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageRef {
    pub reference: String,
    pub auth: Option<RegistryAuth>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortMap {
    pub container: u16,
    /// The host address the port is published on.
    pub host_ip: String,
    /// `None` takes a free port.
    pub host_port: Option<u16>,
}

/// A path of MCLE's own, never one a request named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub source: std::path::PathBuf,
    pub target: String,
    pub read_only: bool,
}

/// Zero means no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub memory_mb: u32,
    pub cpus: u32,
    pub pids: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Network {
    /// The daemon's default network.
    #[default]
    Default,
    /// A network MCLE created.
    Named(String),
    /// Another container's network namespace.
    SharedWith(String),
}

#[derive(Clone, Debug, Default)]
pub struct ContainerSpec {
    pub image: ImageRef,
    pub entrypoint: Vec<String>,
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    pub ports: Vec<PortMap>,
    pub mounts: Vec<Mount>,
    pub working_dir: Option<String>,
    pub limits: Limits,
    pub network: Network,
    /// Drops every capability and forbids gaining new privileges.
    pub hardened: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Container {
    pub id: String,
    pub ip: Option<std::net::IpAddr>,
    /// Container port to host port.
    pub ports: BTreeMap<u16, u16>,
}

#[async_trait::async_trait]
pub trait ExecutionBackend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn available(&self) -> bool;
    async fn run(&self, spec: ContainerSpec) -> Result<Container, String>;
    async fn stop(&self, id: &str) -> Result<(), String>;
    async fn running(&self, id: &str) -> Result<bool, String>;
    async fn logs(&self, id: &str, tail: usize) -> Result<String, String>;
    async fn exec(&self, id: &str, argv: &[String]) -> Result<String, String>;
}

pub trait PersistenceBackend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn save(&self, snapshot: &Value) -> Result<(), String>;
    fn load(&self) -> Result<Option<Value>, String>;
}

#[async_trait::async_trait]
pub trait PipelineLayer: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    async fn before(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: &OpInput,
    ) -> Result<(), CloudError>;
    async fn after(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        result: &Result<OpOutput, CloudError>,
    ) {
        let _ = (ctx, meta, result);
    }
}

#[cfg(test)]
mod tests {
    use super::path_matches;

    #[test]
    fn path_pattern_matches_whole_segments() {
        let p = "/*/v2.0/.well-known/openid-configuration";
        assert!(path_matches(
            p,
            "/11111111-1111-1111-1111-111111111111/v2.0/.well-known/openid-configuration"
        ));
        assert!(!path_matches(
            p,
            "/a/b/v2.0/.well-known/openid-configuration"
        ));
        assert!(!path_matches(p, "/a/v2.0/.well-known"));
        assert!(path_matches("/*/oauth2/token", "/tenant/oauth2/token/"));
    }
}
