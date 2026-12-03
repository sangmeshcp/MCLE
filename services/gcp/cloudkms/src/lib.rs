#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const KEY: &str = "crypto_key";
const VERSION: &str = "crypto_key_version";
const KEYS: &str = "projects.locations.keyRings.cryptoKeys";

pub struct CloudKms {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(CloudKms {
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

#[async_trait::async_trait]
impl ServiceFacade for CloudKms {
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
        match meta.name.strip_prefix(KEYS) {
            Some(".create") => self.create_key(ctx, meta, input).await,
            Some(".cryptoKeyVersions.create") => {
                let key = key_name(&input);
                let rec = self
                    .generic
                    .engine()
                    .get(&ctx.sandbox, KEY, &key)
                    .ok_or_else(|| not_found(&key))?;
                self.add_version(ctx, &key, &rec.body)?;
                let n = self.versions(ctx, &key).len();
                self.get_version(ctx, input, &n.to_string()).await
            }
            Some(op @ (".cryptoKeyVersions.destroy" | ".cryptoKeyVersions.restore")) => {
                let id = format!(
                    "{}/cryptoKeyVersions/{}",
                    key_name(&input),
                    input.param("cryptoKeyVersionsId").unwrap_or_default()
                );
                let engine = self.generic.engine();
                let rec = engine
                    .get(&ctx.sandbox, VERSION, &id)
                    .ok_or_else(|| not_found(&id))?;
                let mut body = rec.body.clone();
                if op.ends_with("destroy") {
                    let key = engine.get(&ctx.sandbox, KEY, &key_name(&input));
                    let days = key
                        .as_ref()
                        .and_then(|k| k.body["destroyScheduledDuration"].as_str())
                        .and_then(|d| d.trim_end_matches('s').parse::<i64>().ok())
                        .unwrap_or(2_592_000);
                    let at = self.host.clock.now() + time::Duration::seconds(days);
                    body["state"] = json!("DESTROY_SCHEDULED");
                    body["destroyTime"] = json!(mcle_cloud_gcp::ts(at));
                } else {
                    body["state"] = json!("DISABLED");
                    body.as_object_mut().map(|o| o.remove("destroyTime"));
                }
                engine.replace(&ctx.sandbox, rec, body)?;
                let n = input
                    .param("cryptoKeyVersionsId")
                    .unwrap_or_default()
                    .to_string();
                self.get_version(ctx, input, &n).await
            }
            _ => self.generic.serve(ctx, meta, input).await,
        }
    }
}

fn key_name(input: &OpInput) -> String {
    let p = |k| input.param(k).unwrap_or_default();
    let key = input
        .param("cryptoKeysId")
        .or_else(|| input.query("cryptoKeyId"))
        .unwrap_or_default();
    format!(
        "projects/{}/locations/{}/keyRings/{}/cryptoKeys/{key}",
        p("projectsId"),
        p("locationsId"),
        p("keyRingsId")
    )
}

fn not_found(name: &str) -> CloudError {
    CloudError::new(ErrorKind::NotFound, format!("{name} not found.")).with_code("NOT_FOUND")
}

impl CloudKms {
    fn versions(&self, ctx: &RequestContext, key: &str) -> Vec<mcle_sdk::CrudRecord> {
        let parent = format!("{key}/cryptoKeyVersions/");
        self.generic
            .engine()
            .list(&ctx.sandbox, VERSION, &parent)
            .into_iter()
            .filter(|r| r.parent == parent)
            .collect()
    }

    fn add_version(
        &self,
        ctx: &RequestContext,
        key: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let n = self.versions(ctx, key).len() + 1;
        let parent = format!("{key}/cryptoKeyVersions/");
        let now = mcle_cloud_gcp::ts(self.host.clock.now());
        let tmpl = &body["versionTemplate"];
        let version = json!({
            "name": format!("{parent}{n}"),
            "state": "ENABLED",
            "protectionLevel": tmpl["protectionLevel"],
            "algorithm": tmpl["algorithm"],
            "createTime": now,
            "generateTime": now,
        });
        let t = CrudTarget {
            id: format!("{parent}{n}"),
            name: n.to_string(),
            parent,
        };
        self.generic
            .engine()
            .create(&ctx.sandbox, VERSION, &t, version.clone())?;
        Ok(version)
    }

    async fn get_version(
        &self,
        ctx: &RequestContext,
        mut input: OpInput,
        n: &str,
    ) -> Result<OpOutput, CloudError> {
        let get = gen::OPS
            .iter()
            .find(|o| o.name == "projects.locations.keyRings.cryptoKeys.cryptoKeyVersions.get")
            .ok_or_else(|| CloudError::internal("version get"))?;
        input
            .path_params
            .retain(|(k, _)| k != "cryptoKeyVersionsId");
        input
            .path_params
            .push(("cryptoKeyVersionsId".into(), n.to_string()));
        self.generic.serve(ctx, get, input).await
    }

    async fn create_key(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let key = key_name(&input);
        if !input.body.is_object() {
            input.body = json!({});
        }
        let purpose = input.body["purpose"]
            .as_str()
            .unwrap_or("ENCRYPT_DECRYPT")
            .to_string();
        let tmpl = &mut input.body["versionTemplate"];
        if tmpl["algorithm"].is_null() && purpose == "ENCRYPT_DECRYPT" {
            tmpl["algorithm"] = json!("GOOGLE_SYMMETRIC_ENCRYPTION");
        }
        if tmpl["protectionLevel"].is_null() {
            tmpl["protectionLevel"] = json!("SOFTWARE");
        }
        let skip = input.query("skipInitialVersionCreation") == Some("true");
        let exists = self.generic.engine().get(&ctx.sandbox, KEY, &key).is_some();
        if !skip && !exists {
            let version = self.add_version(ctx, &key, &input.body)?;
            if purpose == "ENCRYPT_DECRYPT" {
                input.body["primary"] = version;
            }
        }
        self.generic.serve(ctx, meta, input).await
    }
}
