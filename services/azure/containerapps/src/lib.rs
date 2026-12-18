#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const ENV: &str = "environment";
const APP: &str = "app";

/// Generic ARM CRUD for managed environments and container apps. An environment gets its
/// default domain and static IP; an app its revision names and FQDNs. Secret values are
/// write-only and come back only from `listSecrets`.
pub struct ContainerApps {
    generic: GenericCrudFacade,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(ContainerApps {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
    })
}

fn token(seed: &str, slot: u8, len: usize) -> String {
    key(seed, slot)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(len)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn last(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or_default()
}

fn shape_env(id: &str, body: &mut Value) {
    let location = body["location"].as_str().unwrap_or("eastus").to_string();
    let p = &mut body["properties"];
    p["defaultDomain"] = json!(format!(
        "{}.{location}.azurecontainerapps.io",
        token(id, 1, 12)
    ));
    let n = key(id, 2).bytes().take(2).collect::<Vec<_>>();
    p["staticIp"] = json!(format!("20.62.{}.{}", n[0], n[1]));
    p["customDomainConfiguration"]["customDomainVerificationId"] = json!(token(id, 3, 32));
    if let Some(la) = p["appLogsConfiguration"]["logAnalyticsConfiguration"].as_object_mut() {
        la.remove("sharedKey");
    }
    p["provisioningState"] = json!("Succeeded");
}

fn shape_app(id: &str, env: Option<&Value>, body: &mut Value) {
    let name = last(id).to_string();
    if body["location"].is_null() {
        if let Some(env) = env {
            body["location"] = env["location"].clone();
        }
    }
    let domain = env
        .and_then(|e| e["properties"]["defaultDomain"].as_str())
        .unwrap_or("local.azurecontainerapps.io")
        .to_string();
    let p = &mut body["properties"];
    if p["managedEnvironmentId"].is_null() {
        p["managedEnvironmentId"] = p["environmentId"].clone();
    }
    if p["environmentId"].is_null() {
        p["environmentId"] = p["managedEnvironmentId"].clone();
    }
    let revision = format!(
        "{name}--{}",
        token(&format!("{id}#{}", p["template"]), 4, 7)
    );
    p["latestRevisionName"] = json!(revision);
    p["latestReadyRevisionName"] = json!(revision);
    p["latestRevisionFqdn"] = json!(format!("{revision}.{domain}"));
    if p["configuration"]["ingress"].is_object() {
        let internal = if p["configuration"]["ingress"]["external"] == json!(true) {
            ""
        } else {
            ".internal"
        };
        p["configuration"]["ingress"]["fqdn"] = json!(format!("{name}{internal}.{domain}"));
    }
    if let Some(env) = env {
        p["outboundIpAddresses"] = json!([env["properties"]["staticIp"]]);
    }
    p["customDomainVerificationId"] = json!(token(id, 3, 32));
    if p["runningStatus"].is_null() {
        p["runningStatus"] = json!("Running");
    }
    p["provisioningState"] = json!("Succeeded");
}

/// Strip secret values from an app (or from each app in a list page).
fn redact(body: &mut Value) {
    let strip = |app: &mut Value| {
        if let Some(secrets) = app["properties"]["configuration"]["secrets"].as_array_mut() {
            for s in secrets {
                if let Some(o) = s.as_object_mut() {
                    o.remove("value");
                }
            }
        }
    };
    match body["value"].as_array_mut() {
        Some(apps) => apps.iter_mut().for_each(strip),
        None => strip(body),
    }
}

fn valid_name(name: &str, max: usize) -> bool {
    let b = name.as_bytes();
    (1..=max).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[b.len() - 1] != b'-'
        && !name.contains("--")
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn bad(code: &str, msg: &str) -> CloudError {
    CloudError::invalid(msg).with_code(code)
}

impl ContainerApps {
    fn precheck_upsert(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
        body: &Value,
    ) -> Result<(), CloudError> {
        let name = last(id);
        let (max, what) = if ty == ENV {
            (60, "managed environment")
        } else {
            (32, "container app")
        };
        if !valid_name(name, max) {
            return Err(bad(
                "InvalidResourceName",
                &format!("The {what} name '{name}' is invalid."),
            ));
        }
        if body["location"]
            .as_str()
            .is_none_or(|l| l.trim().is_empty())
        {
            return Err(bad(
                "LocationRequired",
                "The location property is required for this definition.",
            ));
        }
        if ty != APP {
            return Ok(());
        }
        let p = &body["properties"];
        let env = p["managedEnvironmentId"]
            .as_str()
            .or(p["environmentId"].as_str())
            .filter(|e| !e.is_empty());
        let Some(env) = env else {
            return Err(bad(
                "InvalidRequestContent",
                "The environmentId or managedEnvironmentId property is required.",
            ));
        };
        if self
            .generic
            .engine()
            .get(&ctx.sandbox, ENV, &env.to_ascii_lowercase())
            .is_none()
        {
            return Err(CloudError::not_found(format!(
                "The Resource 'Microsoft.App/managedEnvironments/{}' was not found.",
                last(env)
            ))
            .with_code("ResourceNotFound"));
        }
        if !p["template"]["containers"]
            .as_array()
            .is_some_and(|c| !c.is_empty())
        {
            return Err(bad(
                "InvalidRequestContent",
                "The template must define at least one container.",
            ));
        }
        Ok(())
    }

    fn custom(&self, ctx: &RequestContext, name: &str, id: &str) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let app_id = id.rsplit_once('/').map(|(a, _)| a).unwrap_or_default();
        let Some(rec) = engine.get(sb, APP, &app_id.to_ascii_lowercase()) else {
            return Err(CloudError::not_found(format!(
                "The Resource 'Microsoft.App/containerApps/{}' was not found.",
                last(app_id)
            ))
            .with_code("ResourceNotFound"));
        };
        match name {
            "ContainerApps_ListSecrets" => {
                let secrets = rec.body["properties"]["configuration"]["secrets"].clone();
                Ok(OpOutput::json(json!({
                    "value": if secrets.is_array() { secrets } else { json!([]) }
                })))
            }
            "ContainerApps_Start" | "ContainerApps_Stop" => {
                let mut body = rec.body.clone();
                let state = if name.ends_with("Start") {
                    "Running"
                } else {
                    "Stopped"
                };
                body["properties"]["runningStatus"] = json!(state);
                let mut out = engine.replace(sb, rec, body)?.body;
                redact(&mut out);
                Ok(OpOutput::json(out))
            }
            _ => Err(CloudError::not_implemented("containerapps", name)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ContainerApps {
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
        let id = arm_id(&input.path);
        let Some(binding) = meta.crud else {
            return self.custom(ctx, meta.name, &id);
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let key = id.to_ascii_lowercase();
        match binding.verb {
            CrudVerb::Delete => {
                if engine.get(sb, binding.resource, &key).is_none() {
                    return Ok(OpOutput::empty(204));
                }
                if binding.resource == ENV {
                    let used = engine.list(sb, APP, "").into_iter().any(|a| {
                        let p = &a.body["properties"];
                        p["managedEnvironmentId"]
                            .as_str()
                            .or(p["environmentId"].as_str())
                            .is_some_and(|e| e.to_ascii_lowercase() == key)
                    });
                    if used {
                        return Err(CloudError::conflict(
                            "The managed environment still contains container apps.",
                        )
                        .with_code("ManagedEnvironmentHasContainerApps"));
                    }
                }
            }
            CrudVerb::Upsert => self.precheck_upsert(ctx, binding.resource, &id, &input.body)?,
            _ => {}
        }
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match (binding.resource, binding.verb) {
            (ty, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, ty, &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    if ty == ENV {
                        shape_env(&id, &mut body);
                    } else {
                        let env = body["properties"]["managedEnvironmentId"]
                            .as_str()
                            .or(body["properties"]["environmentId"].as_str())
                            .and_then(|e| engine.get(sb, ENV, &e.to_ascii_lowercase()))
                            .map(|r| r.body);
                        shape_app(&id, env.as_ref(), &mut body);
                    }
                    out.body = Body::Json(engine.replace(sb, rec, body)?.body);
                }
            }
            (_, CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            _ => {}
        }
        if binding.resource == APP {
            if let Body::Json(b) = &mut out.body {
                redact(b);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_single_apps_and_pages() {
        let app =
            json!({"properties": {"configuration": {"secrets": [{"name": "a", "value": "s"}]}}});
        let mut page = json!({"value": [app.clone()]});
        let mut one = app;
        redact(&mut one);
        redact(&mut page);
        assert_eq!(
            one["properties"]["configuration"]["secrets"][0],
            json!({"name": "a"})
        );
        assert_eq!(
            page["value"][0]["properties"]["configuration"]["secrets"][0],
            json!({"name": "a"})
        );
    }
}
