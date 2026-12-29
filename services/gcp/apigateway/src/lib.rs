#![forbid(unsafe_code)]
//! API Gateway: APIs, their OpenAPI configs and gateways, and (in `data`) the requests a
//! gateway host serves.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

mod config;
mod data;

use async_trait::async_trait;
use base64::Engine as _;
use mcle_cloud_gcp::{iam, project_number, ts, DEFAULT_PROJECT};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) struct ApiGateway {
    pub(crate) generic: GenericCrudFacade,
    pub(crate) host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(ApiGateway {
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

fn precondition(message: String) -> CloudError {
    let mut e = CloudError::new(ErrorKind::InvalidArgument, message);
    e.code = "FAILED_PRECONDITION".into();
    e
}

fn check_id(id: &str) -> Result<(), CloudError> {
    let ok = id.len() <= 63
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && !id.ends_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    ok.then_some(()).ok_or_else(|| {
        CloudError::invalid(format!(
            "Invalid resource ID {id:?}: it must match [a-z]([a-z0-9-]*[a-z0-9])?"
        ))
    })
}

/// `us-central1` → `uc`, as in the region part of a gateway host.
fn region_code(region: &str) -> String {
    let (area, rest) = region.split_once('-').unwrap_or((region, ""));
    let area: String = area.chars().take(1).collect();
    format!("{area}{}", rest.chars().take(1).collect::<String>())
}

impl ApiGateway {
    pub(crate) fn record(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
    ) -> Option<mcle_sdk::CrudRecord> {
        self.generic.engine().get(&ctx.sandbox, ty, id)
    }

    fn has(&self, ctx: &RequestContext, ty: &str, parent_prefix: &str) -> bool {
        !self
            .generic
            .engine()
            .list(&ctx.sandbox, ty, parent_prefix)
            .is_empty()
    }

    fn existing_config(&self, ctx: &RequestContext, name: &str) -> Result<(), CloudError> {
        self.record(ctx, "api_config", name)
            .map(drop)
            .ok_or_else(|| CloudError::invalid(format!("API config [{name}] does not exist.")))
    }

    /// Checks a mutation and fills the fields the service owns.
    fn prepare(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &mut OpInput,
    ) -> Result<(), CloudError> {
        let project = input
            .param("projectsId")
            .unwrap_or(DEFAULT_PROJECT)
            .to_string();
        let location = input.param("locationsId").unwrap_or_default().to_string();
        let parent = format!("projects/{project}/locations/{location}");
        let api = input.param("apisId").unwrap_or_default().to_string();
        let now = ts(self.host.clock.now());
        let is_api = matches!(op.split('.').nth(2), Some("apis"));
        if is_api && location != "global" {
            return Err(CloudError::invalid("APIs and configs live in `global`"));
        }
        match op {
            "projects.locations.apis.create" => {
                let id = mcle_cloud_gcp::query(input, "apiId").unwrap_or_default();
                check_id(id)?;
                let service = format!(
                    "{id}-{}.apigateway.{project}.cloud.goog",
                    self.host.ids.hex(7)
                );
                if !input.body.is_object() {
                    input.body = json!({});
                }
                input.body["managedService"] = json!(service);
                input.body["state"] = json!("ACTIVE");
                input.body["updateTime"] = json!(now);
            }
            "projects.locations.apis.configs.create" => {
                let id = mcle_cloud_gcp::query(input, "apiConfigId")
                    .unwrap_or_default()
                    .to_string();
                check_id(&id)?;
                let api_rec = self
                    .record(ctx, "api", &format!("{parent}/apis/{api}"))
                    .ok_or_else(|| CloudError::not_found(format!("API [{api}] not found.")))?;
                config::check(&input.body)?;
                let sa = format!(
                    "{}-compute@developer.gserviceaccount.com",
                    project_number(&project)
                );
                if input.body["gatewayServiceAccount"]
                    .as_str()
                    .is_none_or(str::is_empty)
                {
                    input.body["gatewayServiceAccount"] = json!(sa);
                }
                let service = api_rec.body["managedService"].clone();
                input.body["serviceConfigId"] = json!(format!("{id}-{}", self.host.ids.hex(5)));
                input.body["state"] = json!("ACTIVE");
                input.body["managedServiceConfigs"] = Value::Null;
                input.body["updateTime"] = json!(now);
                input.body["_service"] = service;
            }
            "projects.locations.apis.configs.patch" | "projects.locations.apis.patch" => {
                if let Some(o) = input.body.as_object() {
                    if let Some(k) = o
                        .keys()
                        .find(|k| !matches!(k.as_str(), "displayName" | "labels" | "name"))
                    {
                        return Err(CloudError::invalid(format!("Field `{k}` is immutable.")));
                    }
                }
                input.body["updateTime"] = json!(now);
            }
            "projects.locations.gateways.create" => {
                let id = mcle_cloud_gcp::query(input, "gatewayId").unwrap_or_default();
                check_id(id)?;
                let config = input.body["apiConfig"].as_str().unwrap_or_default();
                self.existing_config(ctx, config)?;
                let host = format!(
                    "{id}-{}.{}.gateway.dev",
                    self.host.ids.hex(8),
                    region_code(&location)
                );
                input.body["defaultHostname"] = json!(host);
                input.body["state"] = json!("ACTIVE");
                input.body["updateTime"] = json!(now);
            }
            "projects.locations.gateways.patch" => {
                if let Some(config) = input.body["apiConfig"].as_str() {
                    self.existing_config(ctx, config)?;
                }
                if let Some(o) = input.body.as_object_mut() {
                    o.remove("defaultHostname");
                    o.insert("updateTime".into(), json!(now));
                }
            }
            "projects.locations.apis.delete" => {
                let name = format!("{parent}/apis/{api}");
                if self.has(ctx, "api_config", &format!("{name}/configs/")) {
                    return Err(precondition(format!("API [{name}] still has configs.")));
                }
            }
            "projects.locations.apis.configs.delete" => {
                let name = format!(
                    "{parent}/apis/{api}/configs/{}",
                    input.param("configsId").unwrap_or_default()
                );
                let used = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "gateway", "")
                    .iter()
                    .any(|g| g.body["apiConfig"] == name.as_str());
                if used {
                    return Err(precondition(format!(
                        "API config [{name}] is used by a gateway."
                    )));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Strips what reads do not return: internal fields, and the documents unless `view=FULL`.
fn render(v: &mut Value, full: bool) {
    if let Some(o) = v.as_object_mut() {
        o.remove("_service");
        o.retain(|_, v| !v.is_null());
        if let Some(service) = o.get("serviceConfigId").cloned() {
            if !full && !service.is_null() {
                o.remove("openapiDocuments");
            }
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait]
impl ServiceFacade for ApiGateway {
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
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.starts_with("invoke.") {
            return Ok(self.invoke(ctx, &input).await);
        }
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = ["api", "api_config", "gateway"]
                .iter()
                .any(|ty| self.record(ctx, ty, &name).is_some());
            if !exists {
                return Err(CloudError::not_found(format!(
                    "Resource [{name}] not found."
                )));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        self.prepare(ctx, meta.name, &mut input)?;
        let full = mcle_cloud_gcp::query(&input, "view") == Some("FULL");
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if let Body::Json(v) = &mut out.body {
            if v.get("done").is_some() {
                render(&mut v["response"], false);
            } else {
                render(v, full);
                for field in ["apis", "apiConfigs", "gateways"] {
                    if let Some(items) = v.get_mut(field).and_then(Value::as_array_mut) {
                        items.iter_mut().for_each(|i| render(i, false));
                    }
                }
            }
        }
        Ok(out)
    }
}

pub(crate) fn decode(contents: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(contents)
        .ok()
}
