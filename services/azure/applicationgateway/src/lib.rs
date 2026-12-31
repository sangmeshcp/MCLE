#![forbid(unsafe_code)]
//! Application gateways. The children of a gateway live inline on it; each gets an id, and a
//! reference between them must resolve. No traffic is routed.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants, GENERIC_RESOURCE};
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const GATEWAY: &str = "application_gateway";

const CHILDREN: [&str; 21] = [
    "gatewayIPConfigurations",
    "authenticationCertificates",
    "trustedRootCertificates",
    "trustedClientCertificates",
    "sslCertificates",
    "frontendIPConfigurations",
    "frontendPorts",
    "probes",
    "backendAddressPools",
    "backendHttpSettingsCollection",
    "backendSettingsCollection",
    "httpListeners",
    "listeners",
    "sslProfiles",
    "urlPathMaps",
    "requestRoutingRules",
    "routingRules",
    "rewriteRuleSets",
    "redirectConfigurations",
    "privateLinkConfigurations",
    "loadDistributionPolicies",
];

fn invalid(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn items<'a>(body: &'a Value, collection: &str) -> &'a [Value] {
    body["properties"][collection]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

/// Gives every child its id, type and state, and drops what is never returned.
fn normalize(id: &str, etag: &str, body: &mut Value) {
    for collection in CHILDREN {
        let Some(list) = body["properties"][collection].as_array_mut() else {
            continue;
        };
        for item in list {
            if !item.is_object() {
                continue;
            }
            let name = item["name"].as_str().unwrap_or_default().to_string();
            item["id"] = json!(format!("{id}/{collection}/{name}"));
            item["type"] = json!(format!(
                "Microsoft.Network/applicationGateways/{collection}"
            ));
            item["etag"] = json!(etag);
            if !item["properties"].is_object() {
                item["properties"] = json!({});
            }
            item["properties"]["provisioningState"] = json!("Succeeded");
            let own = item["id"].as_str().unwrap_or_default().to_string();
            for rule in item["properties"]["pathRules"]
                .as_array_mut()
                .into_iter()
                .flatten()
            {
                let name = rule["name"].as_str().unwrap_or_default().to_string();
                rule["id"] = json!(format!("{own}/pathRules/{name}"));
            }
            if let Some(p) = item["properties"].as_object_mut() {
                if collection == "sslCertificates" {
                    p.remove("data");
                    p.remove("password");
                }
            }
        }
    }
    body["etag"] = json!(etag);
}

/// Every `{"id": …}` inside `v`.
fn references<'a>(v: &'a Value, depth: usize, out: &mut Vec<&'a str>) {
    if depth > 16 {
        return;
    }
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                match v.as_str() {
                    Some(id) if k == "id" => out.push(id),
                    _ => references(v, depth + 1, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|v| references(v, depth + 1, out)),
        _ => {}
    }
}

/// Whether a subnet or other resource outside the gateway exists, alone or inline on its parent.
fn exists(engine: &CrudEngine, sb: &SandboxId, id: &str) -> bool {
    let key = id.to_ascii_lowercase();
    if engine.get(sb, GENERIC_RESOURCE, &key).is_some() {
        return true;
    }
    let Some((network, name)) = key.rsplit_once("/subnets/") else {
        return false;
    };
    engine.get(sb, GENERIC_RESOURCE, network).is_some_and(|r| {
        r.body["properties"]["subnets"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| {
                s["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
    })
}

fn validate(engine: &CrudEngine, sb: &SandboxId, id: &str, body: &Value) -> Result<(), CloudError> {
    let p = &body["properties"];
    if p["sku"]["name"].as_str().is_none_or(str::is_empty) {
        return Err(invalid(
            "ApplicationGatewayPropertyNotSet",
            "sku is required.",
        ));
    }
    for required in ["gatewayIPConfigurations", "frontendIPConfigurations"] {
        if items(body, required).is_empty() {
            return Err(invalid(
                "ApplicationGatewayMustSpecifyOneProperty",
                format!("Application gateway must specify at least one of {required}."),
            ));
        }
    }
    let mut known = Vec::new();
    for collection in CHILDREN {
        for item in items(body, collection) {
            let name = item["name"].as_str().unwrap_or_default();
            if name.is_empty() || name.contains('/') {
                return Err(invalid(
                    "InvalidResourceName",
                    format!("Every item of {collection} needs a name."),
                ));
            }
            let child = format!("{id}/{collection}/{name}").to_ascii_lowercase();
            if known.contains(&child) {
                return Err(invalid(
                    "InvalidRequestFormat",
                    format!("Two items of {collection} are named {name}."),
                ));
            }
            known.push(child);
        }
    }
    let own = format!("{id}/").to_ascii_lowercase();
    let mut used = Vec::new();
    references(p, 0, &mut used);
    for reference in used {
        let lower = reference.to_ascii_lowercase();
        // A child's own id, which `normalize` rewrites, is among these.
        if let Some(rest) = lower.strip_prefix(&own) {
            // Path rules are children of a path map.
            if !rest.contains("/pathrules/") && !known.contains(&lower) {
                return Err(missing(reference, id));
            }
        }
    }
    for c in items(body, "gatewayIPConfigurations") {
        let subnet = c["properties"]["subnet"]["id"].as_str().unwrap_or_default();
        if !exists(engine, sb, subnet) {
            return Err(missing(subnet, id));
        }
    }
    for c in items(body, "frontendIPConfigurations") {
        for field in ["publicIPAddress", "subnet"] {
            if let Some(target) = c["properties"][field]["id"].as_str() {
                if !exists(engine, sb, target) {
                    return Err(missing(target, id));
                }
            }
        }
    }
    Ok(())
}

fn missing(target: &str, referrer: &str) -> CloudError {
    invalid(
        "InvalidResourceReference",
        format!(
            "Resource {target} referenced by resource {referrer} was not found. Please make \
             sure that the referenced resource exists."
        ),
    )
}

pub struct ApplicationGateway {
    generic: GenericCrudFacade,
    host: Host,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(ApplicationGateway {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        lock: tokio::sync::Mutex::new(()),
    })
}

impl ApplicationGateway {
    fn set_state(
        &self,
        ctx: &RequestContext,
        id: &str,
        state: &str,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        let resource = id.rsplit_once('/').map(|(r, _)| r).unwrap_or_default();
        let rec = engine
            .get(&ctx.sandbox, GATEWAY, &resource.to_ascii_lowercase())
            .ok_or_else(|| {
                CloudError::not_found(format!("The Resource '{resource}' was not found."))
                    .with_code("ResourceNotFound")
            })?;
        let mut body = rec.body.clone();
        body["properties"]["operationalState"] = json!(state);
        engine.replace(&ctx.sandbox, rec, body)?;
        Ok(OpOutput::json_status(200, Value::Null))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ApplicationGateway {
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
        let _guard = self.lock.lock().await;
        match meta.name {
            "ApplicationGateways_Start" => return self.set_state(ctx, &id, "Running"),
            "ApplicationGateways_Stop" => return self.set_state(ctx, &id, "Stopped"),
            _ => {}
        }
        let Some(binding) = meta.crud else {
            return Err(CloudError::not_implemented("applicationgateway", meta.name));
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let gateway = binding.resource == GATEWAY;
        let key = id.to_ascii_lowercase();
        let previous = engine.get(sb, GATEWAY, &key).map(|r| r.body);
        if gateway && binding.verb == CrudVerb::Upsert {
            validate(engine, sb, &id, &input.body)?;
        }
        let out = self.generic.serve(ctx, meta, input).await?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update if gateway => {
                let Some(rec) = engine.get(sb, GATEWAY, &key) else {
                    return Ok(out);
                };
                let mut body = rec.body.clone();
                let display = body["id"].as_str().unwrap_or(&id).to_string();
                let etag = format!("W/\"{}\"", self.host.ids.uuid());
                // A rewritten gateway keeps running or stays stopped.
                if let Some(state) = previous
                    .as_ref()
                    .map(|p| &p["properties"]["operationalState"])
                {
                    body["properties"]["operationalState"] = state.clone();
                }
                normalize(&display, &etag, &mut body);
                let rec = engine.replace(sb, rec, body)?;
                let mut out = out;
                out.body = Body::Json(rec.body);
                Ok(out)
            }
            CrudVerb::Delete => {
                delete_descendants(engine, sb, &id);
                Ok(out)
            }
            _ => Ok(out),
        }
    }
}
