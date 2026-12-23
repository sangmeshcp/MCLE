//! Calls one service makes to another from inside the emulator (RFC 0012).

use crate::cloud::CloudId;
use crate::context::{Principal, SandboxId};
use crate::error::CloudError;
use crate::io::OpOutput;
use crate::resource_id::ResourceId;
use crate::scope::Scope;
use bytes::Bytes;
use serde_json::Value;

/// Carries [`InternalCall::depth`] to the callee. The gateway strips it from client requests.
pub const DEPTH_HEADER: &str = "x-mcle-depth";

/// The deepest chain of internal calls that started internal calls.
pub const MAX_CALL_DEPTH: u8 = 16;

#[derive(Clone, Debug)]
pub enum CallTarget {
    /// A named operation; the caller supplies the path parameters and a parsed body.
    Op {
        service: String,
        op: String,
        path_params: Vec<(String, String)>,
    },
    /// Routed like a client request (ARM paths, Google REST paths). The scope comes from the
    /// path, as for a client, not from [`InternalCall::scope`].
    Rest { method: String, path: String },
}

#[derive(Clone, Debug)]
pub struct InternalCall {
    pub cloud: CloudId,
    pub target: CallTarget,
    pub sandbox: SandboxId,
    /// Who the call is authorized as.
    pub principal: Principal,
    pub scope: Scope,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    /// The body in the shape the facade receives from a client.
    pub body: Value,
    /// The body's bytes; when empty, `body` as JSON.
    pub raw: Bytes,
    /// The execution or stack that caused the call.
    pub origin: ResourceId,
    pub depth: u8,
}

/// Runs an operation through IAM, faults, layers, dispatch, coverage and the request log.
#[async_trait::async_trait]
pub trait Invoker: Send + Sync {
    /// `Err` is the same `CloudError` a client would have been sent.
    async fn call(&self, call: InternalCall) -> Result<OpOutput, CloudError>;
}
