#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod hosted;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use mcle_engine_crud::CrudEngine;
use mcle_runtime::{Flavor, Functions, Invocation};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::inspect::InspectedInvocation;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use time::format_description::well_known::Rfc3339;

/// Deployed packages, by site id; the web service reads them to list functions.
pub const CODE_NS: &str = "azure-functions-code";

/// Serves the endpoints of function apps the `web` service manages: Kudu deployments on
/// `<app>.scm.azurewebsites.net` and HTTP triggers on `<app>.azurewebsites.net`.
pub struct AzureFunctions {
    sites: CrudEngine,
    host: Host,
    hosted: hosted::Apps,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(AzureFunctions {
        sites: CrudEngine::new(host),
        host: host.clone(),
        hosted: Default::default(),
    })
}

fn not_found(msg: &str) -> CloudError {
    CloudError::new(ErrorKind::NotFound, msg.to_string()).with_code("NotFound")
}

impl AzureFunctions {
    /// The site a request host names, and whether the host is the app's SCM endpoint.
    fn site(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(CrudRecord, bool), CloudError> {
        let host = input
            .header("host")
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let label = host.strip_suffix(".azurewebsites.net").unwrap_or(&host);
        let (app, scm) = match label.strip_suffix(".scm") {
            Some(a) => (a, true),
            None => (label, false),
        };
        let rec = self
            .sites
            .list(&ctx.sandbox, "site", "/")
            .into_iter()
            .find(|r| r.name.eq_ignore_ascii_case(app))
            .ok_or_else(|| not_found(&format!("The function app '{app}' was not found.")))?;
        Ok((rec, scm))
    }

    fn settings(&self, ctx: &RequestContext, site: &CrudRecord) -> BTreeMap<String, String> {
        self.sites
            .get(
                &ctx.sandbox,
                "site_setting",
                &format!("{}/config/appsettings", site.id.to_ascii_lowercase()),
            )
            .and_then(|r| r.body["properties"].as_object().cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect()
    }

    fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn deploy(
        &self,
        ctx: &RequestContext,
        site: &CrudRecord,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        // A deployment package is documented up to 1 GB, extracted files included.
        if !mcle_runtime::zip::is_zip(&input.raw)
            || mcle_runtime::zip::check(&input.raw, 1 << 30).is_err()
        {
            return Err(CloudError::invalid(
                "The deployment package is not a valid zip archive.".to_string(),
            )
            .with_code("BadRequest"));
        }
        let id = self.host.ids.uuid().simple().to_string();
        let now = self.now();
        let status = json!({
            "id": id, "status": 4, "status_text": "", "author": "N/A", "deployer": "ZipDeploy",
            "message": "Created via a push deployment", "progress": "", "received_time": now,
            "start_time": now, "end_time": now, "last_success_end_time": now,
            "complete": true, "active": true, "is_temp": false, "is_readonly": true,
            "provisioningState": "Succeeded", "site_name": site.name,
        });
        self.host.state.put(
            CODE_NS,
            &ctx.sandbox,
            &site.id.to_ascii_lowercase(),
            json!({"zip": B64.encode(&input.raw), "deployment": status}),
        );
        Functions::of(&self.host).evict(&format!(
            "{}|{}",
            ctx.sandbox.0,
            site.id.to_ascii_lowercase()
        ));
        let app = &site.name;
        if input.query("isAsync") == Some("true") {
            return Ok(OpOutput::empty(202).with_header(
                "Location",
                format!("https://{app}.scm.azurewebsites.net/api/deployments/latest?deployer=ZipDeploy&time={now}"),
            ));
        }
        Ok(OpOutput::empty(200))
    }

    fn runtime(site: &CrudRecord, settings: &BTreeMap<String, String>) -> String {
        if let Some(w) = settings.get("FUNCTIONS_WORKER_RUNTIME") {
            return w.to_ascii_lowercase();
        }
        site.body["properties"]["siteConfig"]["linuxFxVersion"]
            .as_str()
            .unwrap_or("node")
            .split('|')
            .next()
            .unwrap_or("node")
            .to_ascii_lowercase()
    }

    async fn invoke(
        &self,
        ctx: &RequestContext,
        site: &CrudRecord,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if site.body["properties"]["state"] == "Stopped" {
            return Ok(OpOutput::json_status(
                403,
                json!({"error": "Site Disabled"}),
            ));
        }
        let code = self
            .host
            .state
            .get(CODE_NS, &ctx.sandbox, &site.id.to_ascii_lowercase())
            .and_then(|v| v["zip"].as_str().and_then(|s| B64.decode(s).ok()))
            .ok_or_else(|| not_found("No functions are deployed to this app."))?;
        let settings = self.settings(ctx, site);
        let runtime = Self::runtime(site, &settings);
        if let Some(out) = self
            .hosted(ctx, site, input, &runtime, &code, &settings)
            .await
        {
            return out;
        }
        let path = input.path.split('?').next().unwrap_or_default();
        let route = path
            .strip_prefix("/api/")
            .unwrap_or(path.trim_start_matches('/'));
        let mut env = settings.clone();
        env.insert("WEBSITE_SITE_NAME".into(), site.name.clone());
        env.insert(
            "WEBSITE_HOSTNAME".into(),
            format!("{}.azurewebsites.net", site.name),
        );
        let host = format!("{}.azurewebsites.net", site.name);
        let query = if input.query.is_empty() {
            String::new()
        } else {
            let q: Vec<String> = input
                .query
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            format!("?{}", q.join("&"))
        };
        let inv = Invocation {
            function: format!("{}|{}", ctx.sandbox.0, site.id.to_ascii_lowercase()),
            arn: site.id.clone(),
            request_id: self.host.ids.uuid().to_string(),
            runtime,
            handler: String::new(),
            flavor: Flavor::Azure,
            code: Bytes::from(code),
            files: Vec::new(),
            env,
            timeout: Duration::from_secs(300),
            payload: mcle_runtime::http::request(
                input,
                &format!("https://{host}{path}{query}"),
                route,
            ),
            client_context: None,
            memory_mb: 0,
            image: None,
        };
        let out = Functions::of(&self.host)
            .invoke_in(self.origin(&ctx.sandbox), &inv)
            .await;
        Ok(mcle_runtime::http::response(&out))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for AzureFunctions {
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
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let host = input
            .header("host")
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !host.ends_with(".azurewebsites.net") {
            return Err(CloudError::not_implemented("azure", &input.path));
        }
        let (site, scm) = self.site(ctx, &input)?;
        if !scm {
            if meta.name == "Host_GetStatus" {
                return Ok(OpOutput::json(json!({
                    "id": site.name, "state": "Running", "version": "4.1036.1.23224",
                    "versionDetails": "4.1036.1", "platformVersion": "", "instanceId": self.host.ids.hex(32),
                    "computerName": "", "processUptime": 0, "functionAppContentEditingState": "Unknown",
                })));
            }
            return self.invoke(ctx, &site, &input).await;
        }
        if ctx.principal.kind == mcle_cloud_azure::PUBLISHING {
            check_publishing_password(&site, &input)?;
        }
        match meta.name {
            "Kudu_ZipDeploy" | "Kudu_Publish" => self.deploy(ctx, &site, &input),
            "Kudu_ListDeployments" | "Kudu_ListDeploymentsUnprefixed" => {
                // Only the latest deployment is kept.
                let latest = self
                    .host
                    .state
                    .get(CODE_NS, &ctx.sandbox, &site.id.to_ascii_lowercase())
                    .map(|v| v["deployment"].clone());
                Ok(OpOutput::json(latest.into_iter().collect()))
            }
            "Kudu_GetLatestDeployment" | "Kudu_GetDeployment" => {
                let d = self
                    .host
                    .state
                    .get(CODE_NS, &ctx.sandbox, &site.id.to_ascii_lowercase())
                    .map(|v| v["deployment"].clone())
                    .filter(|d| {
                        meta.name == "Kudu_GetLatestDeployment"
                            || d["id"] == input.param("id").unwrap_or_default()
                    })
                    .ok_or_else(|| not_found("Deployment not found."))?;
                Ok(OpOutput::json(d))
            }
            _ => Err(not_found("Not found.")),
        }
    }
}

/// The password `WebApps_ListPublishingCredentials` gives for this site.
fn check_publishing_password(site: &CrudRecord, input: &OpInput) -> Result<(), CloudError> {
    let password = mcle_cloud_azure::sas::key(&site.id.to_ascii_lowercase(), 5);
    let expected = B64.encode(format!("${}:{password}", site.name));
    let given = input.header("authorization").unwrap_or_default();
    if given.strip_prefix("Basic ") == Some(expected.as_str()) {
        return Ok(());
    }
    Err(CloudError::new(
        mcle_sdk::error::ErrorKind::Unauthenticated,
        "The publishing credentials are not valid for this site.",
    ))
}

impl AzureFunctions {
    fn origin(&self, sb: &SandboxId) -> mcle_runtime::Origin {
        mcle_runtime::Origin {
            sandbox: sb.clone(),
            cloud: CloudId::AZURE,
            service: "functions",
            time: self.host.clock.now(),
        }
    }
}

impl Inspector for AzureFunctions {
    fn invocations(&self, sb: &SandboxId) -> Vec<(String, InspectedInvocation)> {
        mcle_runtime::Functions::of(&self.host)
            .history(&CloudId::AZURE, "functions", sb)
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
        mcle_runtime::Functions::of(&self.host).forget_history(&CloudId::AZURE, "functions", sb);
    }
}
