#![forbid(unsafe_code)]
#![recursion_limit = "256"]

mod functions;
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants, merge};
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const SITE: &str = "site";
const SLOT: &str = "slot";
const SETTING: &str = "site_setting";

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Get,
    Put,
    Patch,
    Delete,
}

/// Site settings that live at their own path: (operation, path under the site, action).
const SETTINGS: &[(&str, &str, Action)] = &[
    ("WebApps_GetConfiguration", "config/web", Action::Get),
    (
        "WebApps_CreateOrUpdateConfiguration",
        "config/web",
        Action::Put,
    ),
    ("WebApps_UpdateConfiguration", "config/web", Action::Patch),
    (
        "WebApps_ListApplicationSettings",
        "config/appsettings",
        Action::Get,
    ),
    (
        "WebApps_UpdateApplicationSettings",
        "config/appsettings",
        Action::Put,
    ),
    (
        "WebApps_ListConnectionStrings",
        "config/connectionstrings",
        Action::Get,
    ),
    (
        "WebApps_UpdateConnectionStrings",
        "config/connectionstrings",
        Action::Put,
    ),
    (
        "WebApps_GetAuthSettings",
        "config/authsettings",
        Action::Get,
    ),
    (
        "WebApps_UpdateAuthSettings",
        "config/authsettings",
        Action::Put,
    ),
    (
        "WebApps_GetAuthSettingsV2",
        "config/authsettingsV2",
        Action::Get,
    ),
    (
        "WebApps_UpdateAuthSettingsV2",
        "config/authsettingsV2",
        Action::Put,
    ),
    (
        "WebApps_GetBackupConfiguration",
        "config/backup",
        Action::Get,
    ),
    (
        "WebApps_UpdateBackupConfiguration",
        "config/backup",
        Action::Put,
    ),
    (
        "WebApps_DeleteBackupConfiguration",
        "config/backup",
        Action::Delete,
    ),
    (
        "WebApps_GetDiagnosticLogsConfiguration",
        "config/logs",
        Action::Get,
    ),
    (
        "WebApps_UpdateDiagnosticLogsConfig",
        "config/logs",
        Action::Put,
    ),
    (
        "WebApps_ListSlotConfigurationNames",
        "config/slotConfigNames",
        Action::Get,
    ),
    (
        "WebApps_UpdateSlotConfigurationNames",
        "config/slotConfigNames",
        Action::Put,
    ),
    (
        "WebApps_ListAzureStorageAccounts",
        "config/azurestorageaccounts",
        Action::Get,
    ),
    (
        "WebApps_UpdateAzureStorageAccounts",
        "config/azurestorageaccounts",
        Action::Put,
    ),
    (
        "WebApps_GetFtpAllowed",
        "basicPublishingCredentialsPolicies/ftp",
        Action::Get,
    ),
    (
        "WebApps_UpdateFtpAllowed",
        "basicPublishingCredentialsPolicies/ftp",
        Action::Put,
    ),
    (
        "WebApps_GetScmAllowed",
        "basicPublishingCredentialsPolicies/scm",
        Action::Get,
    ),
    (
        "WebApps_UpdateScmAllowed",
        "basicPublishingCredentialsPolicies/scm",
        Action::Put,
    ),
];

/// What a setting reads as before anything sets it; `None` means it does not exist yet.
fn default_setting(path: &str) -> Option<Value> {
    Some(match path {
        "config/web" => json!({
            "numberOfWorkers": 1, "defaultDocuments": ["Default.htm", "Default.html", "Default.asp",
                "index.htm", "index.html", "iisstart.htm", "default.aspx", "index.php", "hostingstart.html"],
            "netFrameworkVersion": "v4.0", "phpVersion": "", "pythonVersion": "", "nodeVersion": "",
            "powerShellVersion": "", "linuxFxVersion": "", "windowsFxVersion": null,
            "requestTracingEnabled": false, "remoteDebuggingEnabled": false, "remoteDebuggingVersion": "VS2022",
            "httpLoggingEnabled": false, "acrUseManagedIdentityCreds": false, "logsDirectorySizeLimit": 35,
            "detailedErrorLoggingEnabled": false, "use32BitWorkerProcess": true, "webSocketsEnabled": false,
            "alwaysOn": false, "appCommandLine": "", "managedPipelineMode": "Integrated",
            "virtualApplications": [{"virtualPath": "/", "physicalPath": "site\\wwwroot", "preloadEnabled": false}],
            "loadBalancing": "LeastRequests", "autoHealEnabled": false, "vnetRouteAllEnabled": false,
            "vnetPrivatePortsCount": 0, "localMySqlEnabled": false, "scmType": "None",
            "ipSecurityRestrictions": [{"ipAddress": "Any", "action": "Allow", "priority": 2147483647,
                "name": "Allow all", "description": "Allow all access"}],
            "ipSecurityRestrictionsDefaultAction": "Allow",
            "scmIpSecurityRestrictions": [{"ipAddress": "Any", "action": "Allow", "priority": 2147483647,
                "name": "Allow all", "description": "Allow all access"}],
            "scmIpSecurityRestrictionsDefaultAction": "Allow", "scmIpSecurityRestrictionsUseMain": false,
            "http20Enabled": false, "minTlsVersion": "1.2", "scmMinTlsVersion": "1.2",
            "ftpsState": "FtpsOnly", "preWarmedInstanceCount": 0, "functionAppScaleLimit": 0,
            "functionsRuntimeScaleMonitoringEnabled": false, "minimumElasticInstanceCount": 0,
            "azureStorageAccounts": {}, "cors": null, "healthCheckPath": null}),
        "config/authsettings" => json!({"enabled": false, "unauthenticatedClientAction": null,
            "tokenStoreEnabled": null, "allowedExternalRedirectUrls": null, "defaultProvider": null,
            "configVersion": "v1"}),
        "config/authsettingsV2" => json!({"platform": {"enabled": false, "runtimeVersion": "~1"},
            "globalValidation": {"requireAuthentication": false, "unauthenticatedClientAction": "RedirectToLoginPage"},
            "identityProviders": {}, "login": {"tokenStore": {"enabled": false}}, "httpSettings": {"requireHttps": true}}),
        "config/backup" => return None,
        "config/logs" => json!({
            "applicationLogs": {"fileSystem": {"level": "Off"}, "azureTableStorage": null, "azureBlobStorage": null},
            "httpLogs": {"fileSystem": {"retentionInMb": 35, "retentionInDays": null, "enabled": false}, "azureBlobStorage": null},
            "failedRequestsTracing": {"enabled": false}, "detailedErrorMessages": {"enabled": false}}),
        "config/slotConfigNames" => json!({"appSettingNames": null, "connectionStringNames": null,
            "azureStorageConfigNames": null}),
        "basicPublishingCredentialsPolicies/ftp" | "basicPublishingCredentialsPolicies/scm" => {
            json!({"allow": true})
        }
        _ => json!({}),
    })
}

/// Generic ARM CRUD for sites. A site's configuration, app settings, connection strings
/// and policies are separate resources under it; the site's own `siteConfig` feeds them.
pub struct Web {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Web {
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

fn not_found(what: &str) -> CloudError {
    CloudError::not_found(format!("Cannot find {what}.")).with_code("ResourceNotFound")
}

fn setting_type(path: &str) -> &'static str {
    if path.starts_with("basicPublishingCredentialsPolicies/") {
        "Microsoft.Web/sites/basicPublishingCredentialsPolicies"
    } else {
        "Microsoft.Web/sites/config"
    }
}

/// The site or deployment slot that `id` (one of them, or a path under one) belongs to.
fn site_of(id: &str) -> String {
    let segs: Vec<&str> = id.split('/').collect();
    match segs.iter().position(|s| s.eq_ignore_ascii_case("sites")) {
        Some(i) => {
            let slot = segs
                .get(i + 2)
                .is_some_and(|s| s.eq_ignore_ascii_case("slots"))
                && segs.len() > i + 3;
            segs[..(i + if slot { 4 } else { 2 }).min(segs.len())].join("/")
        }
        None => id.to_string(),
    }
}

fn kind_of(site: &str) -> &'static str {
    if site.to_ascii_lowercase().contains("/slots/") {
        SLOT
    } else {
        SITE
    }
}

/// `[{name, value}]` app settings as the `{name: value}` map their own resource holds.
fn app_settings(list: &Value) -> Value {
    Value::Object(
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| Some((s["name"].as_str()?.to_string(), s["value"].clone())))
            .collect::<Map<_, _>>(),
    )
}

fn connection_strings(list: &Value) -> Value {
    Value::Object(
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                Some((
                    s["name"].as_str()?.to_string(),
                    json!({"value": s["connectionString"], "type": s["type"]}),
                ))
            })
            .collect::<Map<_, _>>(),
    )
}

struct Settings<'a> {
    engine: &'a CrudEngine,
    sb: &'a SandboxId,
    site: &'a str,
}

impl Settings<'_> {
    fn key(&self, path: &str) -> String {
        format!("{}/{}", self.site, path).to_ascii_lowercase()
    }

    fn get(&self, path: &str) -> Option<Value> {
        self.engine
            .get(self.sb, SETTING, &self.key(path))
            .map(|r| r.body)
            .or_else(|| default_setting(path).map(|p| self.wrap(path, p)))
    }

    fn wrap(&self, path: &str, properties: Value) -> Value {
        json!({"id": format!("{}/{path}", self.site),
            "name": path.rsplit('/').next().unwrap_or(path),
            "type": setting_type(path), "properties": properties})
    }

    fn put(&self, path: &str, properties: Value) -> Result<Value, CloudError> {
        let body = self.wrap(path, properties);
        let key = self.key(path);
        match self.engine.get(self.sb, SETTING, &key) {
            Some(rec) => {
                self.engine.replace(self.sb, rec, body.clone())?;
            }
            None => {
                let t = CrudTarget {
                    id: key,
                    name: path.rsplit('/').next().unwrap_or(path).into(),
                    parent: format!("{}/", self.site.to_ascii_lowercase()),
                };
                self.engine.create(self.sb, SETTING, &t, body.clone())?;
            }
        }
        Ok(body)
    }

    /// Fold a site's `siteConfig` into its configuration, app settings and connection strings.
    fn absorb(&self, site_config: &Value) -> Result<Value, CloudError> {
        let Some(sc) = site_config.as_object() else {
            return Ok(self
                .get("config/web")
                .map(|v| v["properties"].clone())
                .unwrap_or_default());
        };
        let mut sc = sc.clone();
        if let Some(list) = sc.remove("appSettings").filter(|v| !v.is_null()) {
            self.put("config/appsettings", app_settings(&list))?;
        }
        if let Some(list) = sc.remove("connectionStrings").filter(|v| !v.is_null()) {
            self.put("config/connectionstrings", connection_strings(&list))?;
        }
        let mut web = self
            .get("config/web")
            .map(|v| v["properties"].clone())
            .unwrap_or_default();
        merge(&mut web, &Value::Object(sc));
        self.put("config/web", web.clone())?;
        Ok(web)
    }
}

impl Web {
    fn site_body(&self, ctx: &RequestContext, site: &str) -> Result<Value, CloudError> {
        self.generic
            .engine()
            .get(&ctx.sandbox, kind_of(site), &site.to_ascii_lowercase())
            .map(|r| r.body)
            .ok_or_else(|| {
                not_found(&format!(
                    "Site {}",
                    site.rsplit('/').next().unwrap_or_default()
                ))
            })
    }

    fn setting(
        &self,
        ctx: &RequestContext,
        path: &str,
        action: Action,
        site: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.site_body(ctx, site)?;
        let s = Settings {
            engine: self.generic.engine(),
            sb: &ctx.sandbox,
            site,
        };
        let body = match action {
            Action::Get => s
                .get(path)
                .ok_or_else(|| not_found(&format!("{path} for site")))?,
            Action::Put => s.put(path, input.body["properties"].clone())?,
            Action::Patch => {
                let mut current = s
                    .get(path)
                    .map(|v| v["properties"].clone())
                    .unwrap_or_default();
                merge(&mut current, &input.body["properties"]);
                s.put(path, current)?
            }
            Action::Delete => {
                s.engine.delete(s.sb, SETTING, &s.key(path));
                return Ok(OpOutput::empty(200));
            }
        };
        if path == "config/web" && action != Action::Get {
            self.mirror_site_config(ctx, site, &body["properties"])?;
        }
        Ok(OpOutput::json(body))
    }

    /// A site reads back its current web configuration as `properties.siteConfig`.
    fn mirror_site_config(
        &self,
        ctx: &RequestContext,
        site: &str,
        web: &Value,
    ) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        if let Some(rec) = engine.get(&ctx.sandbox, kind_of(site), &site.to_ascii_lowercase()) {
            let mut b = rec.body.clone();
            let mut sc = web.clone();
            if let Some(o) = sc.as_object_mut() {
                o.remove("appSettings");
                o.remove("connectionStrings");
            }
            b["properties"]["siteConfig"] = sc;
            engine.replace(&ctx.sandbox, rec, b)?;
        }
        Ok(())
    }

    fn custom(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if name == "WebApps_SwapSlotWithProduction" || name == "WebApps_SwapSlotSlot" {
            return self.swap(ctx, &site_of(id), &input.body);
        }
        // Every operation on a site has a twin for its deployment slots.
        let name = match name.strip_suffix("Slot") {
            Some(base) if kind_of(&site_of(id)) == SLOT => base,
            _ => name,
        };
        if let Some((_, path, action)) = SETTINGS.iter().find(|(op, _, _)| *op == name) {
            return self.setting(ctx, path, *action, &site_of(id), input);
        }
        if name == "CheckNameAvailability" {
            let wanted = input.body["name"].as_str().unwrap_or_default();
            let taken = !global_names::available(
                self.generic.engine(),
                &ctx.sandbox,
                "Microsoft.Web/sites",
                wanted,
            );
            return Ok(OpOutput::json(if taken {
                json!({"nameAvailable": false, "reason": "AlreadyExists",
                    "message": format!("Hostname '{wanted}' already exists. Please select a different name.")})
            } else {
                json!({"nameAvailable": true, "reason": null, "message": null})
            }));
        }
        let site = site_of(id);
        let body = self.site_body(ctx, &site)?;
        if let Some(out) = functions::serve(&self.host, ctx, name, &site, &body, input)? {
            return Ok(out);
        }
        let state = match name {
            "WebApps_Start" | "WebApps_Restart" => "Running",
            "WebApps_Stop" => "Stopped",
            "WebApps_DeleteSwiftVirtualNetwork" => return Ok(OpOutput::empty(200)),
            "WebApps_ListPublishingCredentials" => {
                let app = site.rsplit('/').next().unwrap_or_default();
                let pwd = key(&site.to_ascii_lowercase(), 5);
                return Ok(OpOutput::json(json!({
                    "id": format!("{site}/publishingcredentials/${app}"), "name": app,
                    "type": "Microsoft.Web/sites/publishingcredentials",
                    "properties": {"publishingUserName": format!("${app}"), "publishingPassword": pwd,
                        "scmUri": format!("https://${app}:{pwd}@{app}.scm.azurewebsites.net")}})));
            }
            _ => return Err(CloudError::not_implemented("web", name)),
        };
        let engine = self.generic.engine();
        if let Some(rec) = engine.get(&ctx.sandbox, kind_of(&site), &site.to_ascii_lowercase()) {
            let mut b = body;
            b["properties"]["state"] = json!(state);
            engine.replace(&ctx.sandbox, rec, b)?;
        }
        Ok(OpOutput::empty(200))
    }

    /// Exchanges what a slot and its target run: configuration, and the app settings and
    /// connection strings that are not marked as staying with their slot.
    fn swap(
        &self,
        ctx: &RequestContext,
        source: &str,
        request: &Value,
    ) -> Result<OpOutput, CloudError> {
        let target = request["targetSlot"].as_str().unwrap_or_default();
        if target.is_empty() {
            return Err(CloudError::invalid("targetSlot is required.").with_code("BadRequest"));
        }
        let app = match kind_of(source) {
            SLOT => source.rsplitn(3, '/').nth(2).unwrap_or_default(),
            _ => source,
        };
        let target = if target.eq_ignore_ascii_case("production") {
            app.to_string()
        } else {
            format!("{app}/slots/{target}")
        };
        if target.eq_ignore_ascii_case(source) {
            return Err(CloudError::invalid("A slot cannot be swapped with itself.")
                .with_code("BadRequest"));
        }
        self.site_body(ctx, source)?;
        self.site_body(ctx, &target)?;
        let settings = |site| Settings {
            engine: self.generic.engine(),
            sb: &ctx.sandbox,
            site,
        };
        let (from, to) = (settings(source), settings(&target));
        let sticky = settings(app)
            .get("config/slotConfigNames")
            .map(|v| v["properties"].clone())
            .unwrap_or_default();
        let properties = |s: &Settings, path: &str| {
            s.get(path)
                .map(|v| v["properties"].clone())
                .unwrap_or_default()
        };
        for (path, list) in [
            ("config/appsettings", "appSettingNames"),
            ("config/connectionstrings", "connectionStringNames"),
        ] {
            let stays = |name: &str| {
                sticky[list]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|n| n == name))
            };
            let (a, b) = (properties(&from, path), properties(&to, path));
            let mix = |kept: &Value, moved: &Value| {
                let mut out = Map::new();
                for (values, keep) in [(kept, true), (moved, false)] {
                    for (name, value) in values.as_object().into_iter().flatten() {
                        if stays(name) == keep {
                            out.insert(name.clone(), value.clone());
                        }
                    }
                }
                Value::Object(out)
            };
            from.put(path, mix(&a, &b))?;
            to.put(path, mix(&b, &a))?;
        }
        let (a, b) = (
            properties(&from, "config/web"),
            properties(&to, "config/web"),
        );
        from.put("config/web", b.clone())?;
        to.put("config/web", a.clone())?;
        self.mirror_site_config(ctx, source, &b)?;
        self.mirror_site_config(ctx, &target, &a)?;
        functions::swap(&self.host, ctx, source, &target)?;
        Ok(OpOutput::empty(200))
    }

    /// Fill in what App Service computes for a site after it is written.
    fn shape_site(
        &self,
        ctx: &RequestContext,
        id: &str,
        site_config: &Value,
    ) -> Result<Option<Value>, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let Some(rec) = engine.get(sb, kind_of(id), &id.to_ascii_lowercase()) else {
            return Ok(None);
        };
        let display = rec.body["id"].as_str().unwrap_or(id).to_string();
        let s = Settings {
            engine,
            sb,
            site: &display,
        };
        let mut web = s.absorb(site_config)?;
        let mut segments = display.rsplit('/');
        let mut name = segments.next().unwrap_or_default().to_string();
        let mut label = name.clone();
        if kind_of(&display) == SLOT {
            let app = segments.nth(1).unwrap_or_default();
            label = format!("{app}-{name}");
            name = format!("{app}/{name}");
        }
        let host = format!("{label}.azurewebsites.net");
        let scm = format!("{label}.scm.azurewebsites.net");
        let mut body = rec.body.clone();
        if kind_of(&display) == SLOT {
            body["name"] = json!(name);
        }
        let linux = body["kind"].as_str().is_some_and(|k| k.contains("linux"));
        if let Some(o) = web.as_object_mut() {
            o.remove("appSettings");
            o.remove("connectionStrings");
        }
        let p = &mut body["properties"];
        p["siteConfig"] = web;
        p["name"] = json!(name);
        p["defaultHostName"] = json!(host);
        p["hostNames"] = json!([host]);
        p["enabledHostNames"] = json!([host, scm]);
        p["repositorySiteName"] = json!(name.split('/').next());
        p["reserved"] = json!(linux);
        p["hostNameSslStates"] = json!([
            {"name": host, "sslState": "Disabled", "hostType": "Standard"},
            {"name": scm, "sslState": "Disabled", "hostType": "Repository"}]);
        p["outboundIpAddresses"] = json!("20.0.0.1,20.0.0.2");
        p["possibleOutboundIpAddresses"] = json!("20.0.0.1,20.0.0.2,20.0.0.3,20.0.0.4");
        p["customDomainVerificationId"] = json!(key(&display.to_ascii_lowercase(), 6)
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(40)
            .collect::<String>()
            .to_ascii_uppercase());
        p["resourceGroup"] = json!(display.split('/').nth(4).unwrap_or_default());
        p["lastModifiedTimeUtc"] = json!(rec
            .updated
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default());
        Ok(Some(engine.replace(sb, rec, body)?.body))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Web {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = arm_id(&input.path);
        let Some(binding) = meta.crud else {
            return self.custom(ctx, meta.name, &id, &input);
        };
        let site_config = input.body["properties"]["siteConfig"].clone();
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                if let Some(body) = self.shape_site(ctx, &id, &site_config)? {
                    out.body = Body::Json(body);
                }
            }
            CrudVerb::Delete => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let site = "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Web/sites/app";
        assert_eq!(site_of(&format!("{site}/config/web")), site);
        assert_eq!(site_of(site), site);
        assert_eq!(
            app_settings(&json!([{"name": "A", "value": "1"}])),
            json!({"A": "1"})
        );
        assert_eq!(
            connection_strings(
                &json!([{"name": "db", "connectionString": "x", "type": "SQLAzure"}])
            ),
            json!({"db": {"value": "x", "type": "SQLAzure"}})
        );
    }
}
