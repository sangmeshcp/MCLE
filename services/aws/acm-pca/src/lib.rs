#![forbid(unsafe_code)]
//! AWS Private CA: certificate authorities that hold real keys and sign real certificates.

#[path = "../gen/mod.rs"]
pub mod gen;

mod authority;
mod certificates;
mod issue;
mod x509;

use mcle_engine_kms::KmsEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Pca {
        host: host.clone(),
        kms: KmsEngine::new(host),
        authorities: Store::new(host.state.clone(), "pca-authorities"),
        issued: Store::new(host.state.clone(), "pca-certificates"),
        lock: Mutex::new(()),
    })
}

/// Authorities are keyed `{account}/{region}/{id}`; their certificates `.../{id}/{serial}`.
pub(crate) struct Pca {
    pub host: Host,
    pub kms: KmsEngine,
    pub authorities: Store<Value>,
    pub issued: Store<Value>,
    lock: Mutex<()>,
}

pub(crate) struct Place {
    pub sb: SandboxId,
    pub account: String,
    pub region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Place {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    pub fn key(&self, rest: &str) -> String {
        format!("{}/{}/{rest}", self.account, self.region)
    }

    pub fn arn(&self, id: &str) -> String {
        format!(
            "arn:aws:acm-pca:{}:{}:certificate-authority/{id}",
            self.region, self.account
        )
    }
}

fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub(crate) fn invalid_args(message: impl Into<String>) -> CloudError {
    error("InvalidArgsException", message)
}

pub(crate) fn invalid_state(message: impl Into<String>) -> CloudError {
    error("InvalidStateException", message)
}

pub(crate) fn malformed(message: impl Into<String>) -> CloudError {
    error("MalformedCSRException", message)
}

pub(crate) fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

#[async_trait::async_trait]
impl ServiceFacade for Pca {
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
        let place = Place::of(ctx);
        let b = &input.body;
        match meta.name {
            "CreateCertificateAuthority" => self.create(&place, b),
            "DescribeCertificateAuthority" => self.describe(&place, b),
            "ListCertificateAuthorities" => self.list(&place, b),
            "UpdateCertificateAuthority" => self.update(&place, b),
            "DeleteCertificateAuthority" => self.delete(&place, b),
            "RestoreCertificateAuthority" => self.restore(&place, b),
            "TagCertificateAuthority" => self.tag(&place, b),
            "UntagCertificateAuthority" => self.untag(&place, b),
            "ListTags" => self.list_tags(&place, b),
            "CreatePermission" => self.create_permission(&place, b),
            "DeletePermission" => self.delete_permission(&place, b),
            "ListPermissions" => self.list_permissions(&place, b),
            "GetCertificateAuthorityCsr" => self.csr(&place, b),
            "GetCertificateAuthorityCertificate" => self.authority_certificate(&place, b),
            "ImportCertificateAuthorityCertificate" => self.import(&place, b),
            "IssueCertificate" => self.issue_certificate(&place, b),
            "GetCertificate" => self.get_certificate(&place, b),
            "RevokeCertificate" => self.revoke(&place, b),
            name => Err(CloudError::not_implemented("acm-pca", name)),
        }
        .map(OpOutput::json)
    }
}

impl Pca {
    /// Seconds since the epoch.
    pub(crate) fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp() as f64
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// A page of `items`, sorted by key; the token is the last key returned.
pub(crate) fn page(
    b: &Value,
    member: &str,
    items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match &b["MaxResults"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| invalid_args("MaxResults must be from 1 to 1000"))?
            as usize,
    };
    let after = text(&b["NextToken"]);
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size) {
        last = Some(k);
        out.push(v);
    }
    let mut body = json!({ member: out });
    if let (Some(_), Some(last)) = (rest.next(), last) {
        body["NextToken"] = json!(last);
    }
    Ok(body)
}
