#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, invalid};
use mcle_cloud_oci::secrets::{self as vs, VaultSecrets};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::Value;
use std::sync::Arc;

/// Secret Retrieval: the contents of the versions the `vault` service manages.
pub struct Secrets {
    s: VaultSecrets,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Secrets {
        s: VaultSecrets::new(host),
    })
}

impl Secrets {
    fn readable(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let s = self.s.secret(ctx, id)?;
        if s["lifecycleState"] == "DELETED" {
            return Err(ocid::not_found("Secret", id));
        }
        Ok(s)
    }

    fn by_name(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (Some(name), Some(vault)) = (input.query("secretName"), input.query("vaultId")) else {
            return Err(invalid("secretName and vaultId are required."));
        };
        self.s
            .all(ctx)
            .into_iter()
            .find(|s| {
                s["secretName"] == name && s["vaultId"] == vault && s["lifecycleState"] != "DELETED"
            })
            .ok_or_else(|| ocid::not_found("Secret", name))
    }

    fn bundle(
        &self,
        ctx: &RequestContext,
        secret: Value,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = secret["id"].as_str().unwrap_or_default();
        let versions = self.s.versions(ctx, id);
        let v = vs::select(
            &versions,
            input.query("versionNumber"),
            input.query("secretVersionName"),
            input.query("stage"),
        )
        .ok_or_else(|| ocid::not_found("SecretVersion", id))?;
        Ok(OpOutput::json(vs::bundle(&secret, v)))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("secretId").unwrap_or_default();
        match op {
            "GetSecretBundle" => {
                let s = self.readable(ctx, id)?;
                self.bundle(ctx, s, input)
            }
            "GetSecretBundleByName" => {
                let s = self.by_name(ctx, input)?;
                self.bundle(ctx, s, input)
            }
            "ListSecretBundleVersions" => {
                self.readable(ctx, id)?;
                let versions = self.s.versions(ctx, id);
                let out = vs::live(&versions)
                    .rev()
                    .map(|v| vs::bundle_summary(id, v))
                    .collect();
                Ok(OpOutput::json(Value::Array(out)))
            }
            _ => Err(CloudError::not_implemented("secrets", op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Secrets {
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
        self.handle(ctx, meta.name, &input)
    }
}
