use crate::model::{Impact, Output, Physical, Progress, ResourceDecl, Stack, StackError};
use bytes::Bytes;
use mcle_sdk::{
    CallTarget, CloudId, Host, InternalCall, OpOutput, Principal, ResourceId, SandboxId, Scope,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Who a provider acts for, and as. Every call it makes goes through [`StackCx::invoke`].
#[derive(Clone)]
pub struct StackCx {
    pub host: Host,
    pub cloud: CloudId,
    pub sandbox: SandboxId,
    pub scope: Scope,
    pub principal: Principal,
    pub stack_id: String,
    pub stack_name: String,
    pub logical_id: String,
    pub type_name: String,
    /// Rises with each replacement of the resource.
    pub generation: u32,
    /// The call was issued before, and a restart lost its answer.
    pub resumed: bool,
    /// Internal-call depth for the calls this resource makes.
    pub depth: u8,
    pub extra: Value,
}

impl StackCx {
    /// `len` upper-case letters and digits, stable for this resource's generation.
    pub fn suffix(&self, len: usize) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let digest = Sha256::digest(format!(
            "{}\n{}\n{}",
            self.stack_id, self.logical_id, self.generation
        ));
        digest
            .iter()
            .cycle()
            .take(len)
            .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
            .collect()
    }

    pub async fn invoke(
        &self,
        target: CallTarget,
        query: Vec<(String, String)>,
        headers: Vec<(String, String)>,
        body: Value,
        raw: Bytes,
    ) -> Result<OpOutput, mcle_sdk::CloudError> {
        let origin = ResourceId::parse(&self.stack_id).unwrap_or_else(|_| ResourceId::Ext {
            cloud: self.cloud.clone(),
            raw: self.stack_id.clone(),
        });
        self.host
            .invoker()?
            .call(InternalCall {
                cloud: self.cloud.clone(),
                target,
                sandbox: self.sandbox.clone(),
                principal: self.principal.clone(),
                scope: self.scope.clone(),
                query,
                headers,
                body,
                raw,
                origin,
                depth: self.depth,
            })
            .await
    }
}

/// One resource type. Implementations reach services only through the [`StackCx`].
#[async_trait::async_trait]
pub trait ResourceProvider: Send + Sync {
    /// Rejects unknown or unsupported properties, before anything is created.
    fn validate(&self, properties: &Value) -> Result<(), StackError>;
    fn impact(&self, old: &Value, new: &Value) -> Impact;
    async fn create(&self, cx: &StackCx, props: Value) -> Result<Progress, StackError>;
    /// `old` is what was applied last; a rollback calls this with the two swapped.
    async fn update(
        &self,
        cx: &StackCx,
        current: &Physical,
        old: Value,
        props: Value,
    ) -> Result<Progress, StackError>;
    /// Succeeds when the resource is already gone.
    async fn delete(
        &self,
        cx: &StackCx,
        current: &Physical,
        props: Value,
    ) -> Result<Progress, StackError>;
    async fn resume(&self, _cx: &StackCx, _state: Value) -> Result<Progress, StackError> {
        Err(StackError::new("this resource has nothing to resume"))
    }
}

/// A parsed template with its arguments bound.
#[async_trait::async_trait]
pub trait Template: Send + Sync {
    fn resources(&self) -> Vec<ResourceDecl>;
    /// The resources whose values `decl` reads, a subset of its dependencies. A change set
    /// counts such a resource as changing when one of these is replaced.
    fn references(&self, decl: &ResourceDecl) -> Vec<String> {
        decl.depends_on.clone()
    }
    /// Resolves expressions; fails when a referenced resource is not in `done`.
    fn resolve(&self, v: &Value, done: &BTreeMap<String, Physical>) -> Result<Value, StackError>;
    fn outputs(&self, done: &BTreeMap<String, Physical>) -> Result<Vec<Output>, StackError>;
    /// Names of the exports the template imports.
    fn imports(&self) -> Vec<String> {
        Vec::new()
    }
    /// Replaces references to values that must not be stored, just before a provider call.
    async fn expand(&self, _cx: &StackCx, v: Value) -> Result<Value, StackError> {
        Ok(v)
    }
}

/// The dialect a [`crate::StackEngine`] runs.
pub trait Loader: Send + Sync {
    /// The type name of a stack itself, as events show it.
    fn stack_type(&self) -> &'static str;
    fn load(&self, sandbox: &SandboxId, stack: &Stack) -> Result<Arc<dyn Template>, StackError>;
}
