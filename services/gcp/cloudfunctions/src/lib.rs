#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_object::ObjectEngine;
use mcle_runtime::{Flavor, Functions, Invocation};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::inspect::InspectedInvocation;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak};
use std::time::Duration;

const UPLOADS: &str = "gcf-uploads";
const CODE: &str = "gcf-code";
pub const INVOKE_KIND: &str = "gcp:cloudfunctions:Invoke";

/// Functions are generic CRUD records; their source archive is kept per function name and
/// the endpoints in `serviceConfig.uri` and `url` run it.
pub struct CloudFunctions {
    generic: GenericCrudFacade,
    host: Host,
}

struct Facade(Arc<CloudFunctions>);

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let cf = Arc::new(CloudFunctions {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    });
    let me: Weak<CloudFunctions> = Arc::downgrade(&cf);
    mcle_engine_pubsub::relay::on(host, "cloudfunctions", INVOKE_KIND, move |ctx, input| {
        let Some(cf) = me.upgrade() else {
            return Ok(());
        };
        let name = input["name"].as_str().unwrap_or_default();
        let rec = cf
            .find(ctx, |r| r.id == name)
            .ok_or_else(|| not_found(name))?;
        let payload = Bytes::from(json!({"event": input["event"]}).to_string());
        let inv = cf.invocation(ctx, &rec, payload)?;
        let origin = cf.origin(&ctx.sandbox);
        let functions = Functions::of(&cf.host);
        tokio::spawn(async move {
            functions.invoke_in(origin, &inv).await;
        });
        Ok(())
    });
    Arc::new(Facade(cf))
}

fn not_found(name: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("Resource '{name}' was not found"),
    )
    .with_code("NOT_FOUND")
}

fn request_host(input: &OpInput) -> String {
    input
        .header("host")
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// A binary-mode CloudEvent request in the shape the event runtime takes.
fn cloud_event(input: &OpInput) -> Bytes {
    let mut event = serde_json::Map::new();
    for attribute in ["specversion", "id", "source", "type", "time", "subject"] {
        if let Some(v) = input.header(&format!("ce-{attribute}")) {
            event.insert(attribute.into(), json!(v));
        }
    }
    event.insert(
        "datacontenttype".into(),
        json!(input.header("content-type")),
    );
    event.insert(
        "data".into(),
        serde_json::from_slice(&input.raw).unwrap_or(Value::Null),
    );
    Bytes::from(json!({ "event": event }).to_string())
}

/// `us-central1` → `uc`, as in `*-uc.a.run.app`.
fn region_code(region: &str) -> String {
    region.split('-').filter_map(|p| p.chars().next()).collect()
}

impl CloudFunctions {
    fn find(&self, ctx: &RequestContext, pred: impl Fn(&CrudRecord) -> bool) -> Option<CrudRecord> {
        self.generic
            .engine()
            .list(&ctx.sandbox, "function", "projects/")
            .into_iter()
            .find(|r| pred(r))
    }

    /// Fills in the endpoints and reads the source archive the function names.
    fn prepare(
        &self,
        ctx: &RequestContext,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        let parts: Vec<&str> = name.split('/').collect();
        let (project, region, id) = (parts[1], parts[3], parts[5]);
        let hash: String = Sha256::digest(name.as_bytes())
            .iter()
            .take(5)
            .map(|b| format!("{b:02x}"))
            .collect();
        body["url"] = json!(format!(
            "https://{region}-{project}.cloudfunctions.net/{id}"
        ));
        if !body["serviceConfig"].is_object() {
            body["serviceConfig"] = json!({});
        }
        let sc = &mut body["serviceConfig"];
        sc["uri"] = json!(format!(
            "https://{id}-{hash}-{}.a.run.app",
            region_code(region)
        ));
        sc["service"] = json!(format!(
            "projects/{project}/locations/{region}/services/{id}"
        ));
        // Invocations name only a host, so IAM is told what each one stands for.
        let host = |url: &Value| {
            let url = url.as_str().unwrap_or_default();
            let url = url.strip_prefix("https://").unwrap_or(url);
            format!("hosts/{}", url.split('/').next().unwrap_or_default())
        };
        let service = format!("projects/{project}/locations/{region}/services/{id}");
        iam::set_names(
            &self.host,
            &ctx.sandbox,
            &host(&sc["uri"]),
            &[service, name.to_string()],
        )?;
        // One `cloudfunctions.net` host serves every function of the project in the region.
        iam::set_names(
            &self.host,
            &ctx.sandbox,
            &format!("hosts/{region}-{project}.cloudfunctions.net"),
            &[format!("projects/{project}")],
        )?;
        if sc["timeoutSeconds"].is_null() {
            sc["timeoutSeconds"] = json!(60);
        }
        if sc["availableMemory"].is_null() {
            sc["availableMemory"] = json!("256M");
        }
        sc["revision"] = json!(format!("{id}-{:05}-{}", 1, &hash[..3]));
        let src = body["buildConfig"]["source"]["storageSource"].clone();
        if let (Some(bucket), Some(object)) = (src["bucket"].as_str(), src["object"].as_str()) {
            let code = if bucket.starts_with("gcf-v2-uploads-") {
                self.host
                    .state
                    .get(UPLOADS, &ctx.sandbox, object)
                    .and_then(|v| v.as_str().and_then(|s| B64.decode(s).ok()))
            } else {
                ObjectEngine::new(&self.host)
                    .get(
                        &ctx.sandbox,
                        &format!("gcs/{bucket}"),
                        object,
                        src["generation"].as_str(),
                    )
                    .ok()
                    .map(|v| v.data)
            };
            let code = code.ok_or_else(|| {
                CloudError::invalid(format!("Failed to retrieve function source code: gs://{bucket}/{object} does not exist"))
                    .with_code("INVALID_ARGUMENT")
            })?;
            // Cloud Functions documents 500 MB of uncompressed sources and modules.
            let unzipped = if mcle_runtime::zip::is_zip(&code) {
                mcle_runtime::zip::check(&code, 500 << 20)
            } else {
                Err("not a zip".into())
            };
            if let Err(e) = unzipped {
                let message = if e.starts_with(mcle_runtime::zip::TOO_LARGE) {
                    "Function source is too large when uncompressed."
                } else {
                    "Function source must be a zip archive."
                };
                return Err(CloudError::invalid(message.to_string()).with_code("INVALID_ARGUMENT"));
            }
            self.host
                .state
                .put(CODE, &ctx.sandbox, name, json!(B64.encode(&code)));
            Functions::of(&self.host).evict(&format!("{}|{name}", ctx.sandbox.0));
        }
        Ok(())
    }

    fn invocation(
        &self,
        ctx: &RequestContext,
        rec: &CrudRecord,
        payload: Bytes,
    ) -> Result<Invocation, CloudError> {
        let b = &rec.body;
        let code = self
            .host
            .state
            .get(CODE, &ctx.sandbox, &rec.id)
            .and_then(|v| v.as_str().and_then(|s| B64.decode(s).ok()))
            .ok_or_else(|| {
                CloudError::new(
                    ErrorKind::Conflict,
                    format!("Function {} has no source code.", rec.id),
                )
                .with_code("FAILED_PRECONDITION")
            })?;
        let parts: Vec<&str> = rec.id.split('/').collect();
        let mut env: std::collections::BTreeMap<String, String> = [
            (
                "FUNCTION_TARGET",
                b["buildConfig"]["entryPoint"]
                    .as_str()
                    .unwrap_or(parts[5])
                    .to_string(),
            ),
            (
                "FUNCTION_SIGNATURE_TYPE",
                if b["eventTrigger"].is_object() {
                    "cloudevent"
                } else {
                    "http"
                }
                .to_string(),
            ),
            ("K_SERVICE", parts[5].to_string()),
            (
                "K_REVISION",
                b["serviceConfig"]["revision"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            ),
            ("GOOGLE_CLOUD_PROJECT", parts[1].to_string()),
            ("PORT", "8080".to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        for src in [
            &b["buildConfig"]["environmentVariables"],
            &b["serviceConfig"]["environmentVariables"],
        ] {
            if let Some(vars) = src.as_object() {
                for (k, v) in vars {
                    env.insert(k.clone(), v.as_str().unwrap_or_default().to_string());
                }
            }
        }
        Ok(Invocation {
            function: format!("{}|{}", ctx.sandbox.0, rec.id),
            arn: rec.id.clone(),
            request_id: self.host.ids.uuid().to_string(),
            runtime: b["buildConfig"]["runtime"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            handler: String::new(),
            flavor: Flavor::Gcf,
            code: Bytes::from(code),
            files: Vec::new(),
            env,
            timeout: Duration::from_secs(
                b["serviceConfig"]["timeoutSeconds"].as_u64().unwrap_or(60),
            ),
            payload,
            client_context: None,
            memory_mb: 0,
            image: None,
        })
    }

    async fn invoke(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let host = request_host(input);
        let path = input.path.split('?').next().unwrap_or_default().to_string();
        let (rec, route) = if let Some(sub) = host.strip_suffix(".cloudfunctions.net") {
            let mut segs = path.trim_start_matches('/').splitn(2, '/');
            let id = segs.next().unwrap_or_default();
            let route = segs.next().unwrap_or_default().to_string();
            let found = self.find(ctx, |r| {
                r.body["url"]
                    .as_str()
                    .is_some_and(|u| u == format!("https://{sub}.cloudfunctions.net/{id}"))
            });
            (found, route)
        } else {
            let uri = format!("https://{host}");
            (
                self.find(ctx, |r| r.body["serviceConfig"]["uri"] == uri.as_str()),
                path.clone(),
            )
        };
        let Some(rec) = rec else {
            return Ok(OpOutput::json_status(
                404,
                json!({"error": {"code": 404, "message": "Page not found", "status": "NOT_FOUND"}}),
            ));
        };
        let url = format!("https://{host}{path}");
        // An event function takes a CloudEvent sent over HTTP as the event, as the Functions
        // Framework does.
        let payload = match input.header("ce-type") {
            Some(_) if rec.body["eventTrigger"].is_object() => cloud_event(input),
            _ => mcle_runtime::http::request(input, &url, &route),
        };
        let inv = self.invocation(ctx, &rec, payload)?;
        let out = Functions::of(&self.host)
            .invoke_in(self.origin(&ctx.sandbox), &inv)
            .await;
        Ok(mcle_runtime::http::response(&out))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Facade {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self)
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let cf = &self.0;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let host = request_host(&input);
        if host.ends_with(".a.run.app") || host.ends_with(".cloudfunctions.net") {
            mcle_cloud_gcp::strip_route_marker(&mut input);
            return cf.invoke(ctx, &input).await;
        }
        if meta.name.starts_with("invoke.") {
            return Err(CloudError::not_implemented("gcp", &input.path));
        }
        // One change at a time: a handler reads records, changes them and writes them back.
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let parent = || {
            format!(
                "projects/{}/locations/{}",
                input.param("projectsId").unwrap_or_default(),
                input.param("locationsId").unwrap_or_default()
            )
        };
        match meta.name {
            "projects.locations.functions.generateUploadUrl" => {
                let parent = parent();
                let token = cf.host.ids.uuid().to_string();
                let project = input.param("projectsId").unwrap_or_default();
                let location = input.param("locationsId").unwrap_or_default();
                return Ok(OpOutput::json(json!({
                    "uploadUrl": format!("{}/v2/{parent}/functions:uploadSource?token={token}", ctx.public_base_url),
                    "storageSource": {"bucket": format!("gcf-v2-uploads-{project}-{location}"), "object": format!("{token}.zip")},
                })));
            }
            "projects.locations.functions.uploadSource" => {
                let token = input.query("token").unwrap_or_default();
                cf.host.state.put(
                    UPLOADS,
                    &ctx.sandbox,
                    &format!("{token}.zip"),
                    json!(B64.encode(&input.raw)),
                );
                return Ok(OpOutput::empty(200));
            }
            "projects.locations.functions.generateDownloadUrl" => {
                let name = format!(
                    "{}/functions/{}",
                    parent(),
                    input.param("functionsId").unwrap_or_default()
                );
                cf.find(ctx, |r| r.id == name)
                    .ok_or_else(|| not_found(&name))?;
                return Ok(OpOutput::json(
                    json!({"downloadUrl": format!("{}/v2/{name}:download", ctx.public_base_url)}),
                ));
            }
            "projects.locations.functions.create" => {
                let name = format!(
                    "{}/functions/{}",
                    parent(),
                    input.query("functionId").unwrap_or_default()
                );
                cf.prepare(ctx, &name, &mut input.body)?;
            }
            "projects.locations.functions.patch" => {
                let name = format!(
                    "{}/functions/{}",
                    parent(),
                    input.param("functionsId").unwrap_or_default()
                );
                let existing = cf
                    .find(ctx, |r| r.id == name)
                    .ok_or_else(|| not_found(&name))?;
                let mut merged = existing.body.clone();
                for k in ["buildConfig", "serviceConfig"] {
                    if let Some(o) = input.body[k].as_object() {
                        for (f, v) in o {
                            merged[k][f] = v.clone();
                        }
                    }
                }
                cf.prepare(ctx, &name, &mut merged)?;
                for k in ["url", "serviceConfig", "buildConfig"] {
                    input.body[k] = merged[k].clone();
                }
                if let Some(mask) = input.query.iter_mut().find(|(k, _)| k == "updateMask") {
                    mask.1.push_str(",url,serviceConfig,buildConfig");
                }
                Functions::of(&self.0.host).evict(&format!("{}|{name}", ctx.sandbox.0));
            }
            "projects.locations.functions.delete" => {
                let name = format!(
                    "{}/functions/{}",
                    parent(),
                    input.param("functionsId").unwrap_or_default()
                );
                if let Some(rec) = cf.find(ctx, |r| r.id == name) {
                    let uri = rec.body["serviceConfig"]["uri"]
                        .as_str()
                        .unwrap_or_default();
                    let host = uri.strip_prefix("https://").unwrap_or(uri);
                    iam::remove_names(&cf.host, &ctx.sandbox, &format!("hosts/{host}"));
                }
                cf.host.state.delete(CODE, &ctx.sandbox, &name);
                Functions::of(&self.0.host).evict(&format!("{}|{name}", ctx.sandbox.0));
            }
            _ => {}
        }
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            if cf.find(ctx, |r| r.id == name).is_none() {
                return Err(not_found(&name));
            }
            if let Some(out) = iam::serve_policy_op(&cf.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        cf.generic.serve_now(ctx, meta, input)
    }
}

impl CloudFunctions {
    fn origin(&self, sb: &SandboxId) -> mcle_runtime::Origin {
        mcle_runtime::Origin {
            sandbox: sb.clone(),
            cloud: CloudId::GCP,
            service: "cloudfunctions",
            time: self.host.clock.now(),
        }
    }
}

impl Inspector for Facade {
    fn invocations(&self, sb: &SandboxId) -> Vec<(String, InspectedInvocation)> {
        mcle_runtime::Functions::of(&self.0.host)
            .history(&CloudId::GCP, "cloudfunctions", sb)
            .into_iter()
            .map(|i| {
                (
                    i.function
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    i,
                )
            })
            .collect()
    }

    fn forget(&self, sb: Option<&SandboxId>) {
        mcle_runtime::Functions::of(&self.0.host).forget_history(
            &CloudId::GCP,
            "cloudfunctions",
            sb,
        );
    }
}
