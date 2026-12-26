#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const SERVICE: &str = "service";
const DELETED: &str = "deleted-service";
/// The service record a soft-delete keeps so `restore: true` can bring it back.
const DELETED_STATE: &str = "deleted-service-state";
const SETTING: &str = "setting";

const DEFAULT_POLICY: &str = "<policies>\r\n  <inbound></inbound>\r\n  <backend>\r\n    <forward-request />\r\n  </backend>\r\n  <outbound></outbound>\r\n</policies>";

/// Settings every service has: the default body, and the record type ARM reports.
fn setting_default(op: &str, name: &str) -> Option<(&'static str, serde_json::Value)> {
    Some(match op.split('_').next()? {
        "SignInSettings" => ("portalsettings", json!({"enabled": false})),
        "SignUpSettings" => (
            "portalsettings",
            json!({"enabled": false, "termsOfService": {"enabled": false, "consentRequired": false, "text": ""}}),
        ),
        "DelegationSettings" => (
            "portalsettings",
            json!({"url": "", "subscriptions": {"enabled": false}, "userRegistration": {"enabled": false}}),
        ),
        "TenantAccess" => (
            "tenant",
            json!({"id": name, "principalId": "integration", "enabled": false}),
        ),
        "Policy" => (
            "policies",
            json!({"format": "xml", "value": DEFAULT_POLICY}),
        ),
        _ => return None,
    })
}

/// Generic ARM CRUD; a service reports its gateway and portal URLs, and a deleted service
/// stays soft-deleted until purged.
pub struct ApiManagement {
    generic: GenericCrudFacade,
    host: Host,
    settings: std::sync::Mutex<()>,
    /// Serializes service create, restore, delete and purge so tombstones stay consistent.
    lifecycle: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(ApiManagement {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        settings: std::sync::Mutex::new(()),
        lifecycle: tokio::sync::Mutex::new(()),
    })
}

fn deleted_id(service_id: &str, location: &str) -> Option<String> {
    let parts: Vec<&str> = service_id.trim_start_matches('/').split('/').collect();
    let (sub, name) = (parts.get(1)?, parts.last()?);
    Some(format!(
        "/subscriptions/{sub}/providers/Microsoft.ApiManagement/locations/{location}/deletedservices/{name}"
    ))
}

fn check_if_match(input: &OpInput, current: &str) -> Result<(), CloudError> {
    match input.header("if-match") {
        Some(m) if m != "*" && m != current => Err(CloudError::new(
            mcle_sdk::error::ErrorKind::Conflict,
            "The ETag specified in the If-Match header does not match the current entity tag.",
        )
        .with_code("PreconditionFailed")
        .with_status(412)),
        _ => Ok(()),
    }
}

/// Resource-group-scoped ARM id truncated to its first named resource (`.../providers/<ns>/<type>/<name>`).
fn top_level_resource(id: &str) -> &str {
    let mut end = id.len();
    for (n, (i, _)) in id.match_indices('/').enumerate() {
        if n == 8 {
            end = i;
            break;
        }
    }
    &id[..end]
}

fn valid_service_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=50).contains(&b.len())
        && b[0].is_ascii_alphabetic()
        && b[b.len() - 1] != b'-'
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
}

/// A new service needs a valid name, publisher details and a SKU; a restore carries only the name.
fn validate_service(id: &str, body: &serde_json::Value, exists: bool) -> Result<(), CloudError> {
    let name = id.rsplit('/').next().unwrap_or_default();
    if !valid_service_name(name) {
        return Err(CloudError::invalid(format!(
            "The name '{name}' is not valid: use 1-50 letters, digits or hyphens, starting with a letter."
        ))
        .with_code("ValidationError"));
    }
    if exists || body["properties"]["restore"] == true {
        return Ok(());
    }
    let p = &body["properties"];
    let missing = |v: &serde_json::Value| v.as_str().is_none_or(|s| s.trim().is_empty());
    for (field, v) in [
        ("publisherEmail", &p["publisherEmail"]),
        ("publisherName", &p["publisherName"]),
        ("sku.name", &body["sku"]["name"]),
    ] {
        if missing(v) {
            return Err(
                CloudError::invalid(format!("Required property '{field}' is missing."))
                    .with_code("ValidationError"),
            );
        }
    }
    Ok(())
}

impl ApiManagement {
    fn setting(
        &self,
        ctx: &RequestContext,
        op: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<Option<OpOutput>, CloudError> {
        let id = match op.rsplit('_').next() {
            Some("ListSecrets" | "RegeneratePrimaryKey" | "RegenerateSecondaryKey") => {
                id.rsplit_once('/').map(|(a, _)| a).unwrap_or(id)
            }
            _ => id,
        };
        let name = id.rsplit('/').next().unwrap_or_default();
        let Some((kind, default)) = setting_default(op, name) else {
            return Ok(None);
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let service = format!(
            "/subscriptions/{}/resourceGroups/{}/providers/Microsoft.ApiManagement/service/{}",
            input.param("subscriptionId").unwrap_or_default(),
            input.param("resourceGroupName").unwrap_or_default(),
            input.param("serviceName").unwrap_or_default(),
        );
        if engine
            .get(sb, SERVICE, &service.to_ascii_lowercase())
            .is_none()
        {
            return Err(CloudError::not_found(format!(
                "The Resource 'Microsoft.ApiManagement/service/{}' was not found.",
                service.rsplit('/').next().unwrap_or_default()
            ))
            .with_code("ResourceNotFound"));
        }
        let key = id.to_ascii_lowercase();
        let _guard = self
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stored = engine.get(sb, SETTING, &key);
        let mut props = stored
            .as_ref()
            .map(|r| r.body["properties"].clone())
            .unwrap_or(default);
        let view = |props: &serde_json::Value| {
            let mut shown = props.clone();
            if let Some(o) = shown.as_object_mut() {
                o.remove("validationKey");
            }
            json!({"id": id, "name": name, "type": format!("Microsoft.ApiManagement/service/{kind}"), "properties": shown})
        };
        let generation = stored
            .as_ref()
            .map(|r| r.body["_keys"].clone())
            .unwrap_or(json!({}));
        let slot_key = |slot: u8, label: &str| {
            let n = generation[label].as_u64().unwrap_or(0);
            mcle_cloud_azure::sas::key(&format!("{id}#{n}"), slot)
        };
        let verb = op.rsplit('_').next().unwrap_or_default();
        let etag = |generation: u64| format!("\"{generation}\"");
        let current = etag(stored.as_ref().map(|r| r.generation).unwrap_or(0));
        match verb {
            "CreateOrUpdate" | "Update" | "Create" => {
                if kind == "policies"
                    && input.body["properties"]["value"]
                        .as_str()
                        .is_none_or(|v| v.trim().is_empty())
                {
                    return Err(CloudError::invalid(
                        "Required property 'value' is missing for the policy.",
                    )
                    .with_code("ValidationError"));
                }
                check_if_match(input, &current)?;
                if let Some(o) = input.body["properties"].as_object() {
                    for (k, v) in o {
                        props[k] = v.clone();
                    }
                }
                let mut body = json!({"id": id, "name": name, "type": format!("Microsoft.ApiManagement/service/{kind}"), "properties": props, "_keys": generation});
                let written = match stored {
                    Some(r) => engine.replace(sb, r, body.clone())?.generation,
                    None => {
                        let t = CrudTarget {
                            id: key,
                            name: name.to_string(),
                            parent: service.to_ascii_lowercase(),
                        };
                        engine
                            .create(sb, SETTING, &t, body.clone())?
                            .map(|r| r.generation)
                            .unwrap_or(1)
                    }
                };
                body["properties"] = view(&props)["properties"].clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("_keys");
                }
                Ok(Some(if verb == "Update" && kind == "portalsettings" {
                    OpOutput::empty(204)
                } else {
                    OpOutput::json(body).with_header("ETag", etag(written))
                }))
            }
            "Delete" => {
                if stored.is_some() {
                    check_if_match(input, &current)?;
                }
                if let Some(r) = stored {
                    engine.delete(sb, SETTING, &r.id);
                }
                Ok(Some(OpOutput::json(json!({}))))
            }
            "GetEntityTag" => Ok(Some(OpOutput::json(json!({})).with_header("ETag", current))),
            "RegeneratePrimaryKey" | "RegenerateSecondaryKey" => {
                let label = if verb == "RegeneratePrimaryKey" {
                    "primary"
                } else {
                    "secondary"
                };
                let mut keys = generation.clone();
                keys[label] = json!(keys[label].as_u64().unwrap_or(0) + 1);
                let mut body = view(&props);
                body["properties"] = props.clone();
                body["_keys"] = keys;
                match stored {
                    Some(r) => {
                        engine.replace(sb, r, body)?;
                    }
                    None => {
                        let t = CrudTarget {
                            id: key,
                            name: name.to_string(),
                            parent: service.to_ascii_lowercase(),
                        };
                        engine.create(sb, SETTING, &t, body)?;
                    }
                }
                Ok(Some(OpOutput::empty(204)))
            }
            "ListSecrets" => {
                let validation = props["validationKey"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| mcle_cloud_azure::sas::key(id, 3));
                let keys = json!({
                    "primaryKey": slot_key(1, "primary"),
                    "secondaryKey": slot_key(2, "secondary"),
                    "validationKey": validation,
                });
                let mut out = props.clone();
                if let (Some(o), Some(k)) = (out.as_object_mut(), keys.as_object()) {
                    o.extend(k.clone());
                }
                Ok(Some(OpOutput::json(out)))
            }
            _ => Ok(Some(
                OpOutput::json(view(&props)).with_header("ETag", current),
            )),
        }
    }

    fn require_service(&self, ctx: &RequestContext, id: &str) -> Result<(), CloudError> {
        let lower = id.to_ascii_lowercase();
        let service = top_level_resource(&lower);
        if self
            .generic
            .engine()
            .get(&ctx.sandbox, SERVICE, service)
            .is_some()
        {
            return Ok(());
        }
        Err(CloudError::not_found(format!(
            "The Resource 'Microsoft.ApiManagement/service/{}' was not found.",
            service.rsplit('/').next().unwrap_or_default()
        ))
        .with_code("ResourceNotFound"))
    }

    fn now(&self) -> String {
        self.host
            .clock
            .now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ApiManagement {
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
        let lifecycle = meta.name == "DeletedServices_Purge"
            || meta.crud.is_some_and(|b| {
                b.resource == SERVICE && matches!(b.verb, CrudVerb::Upsert | CrudVerb::Delete)
            });
        let _lifecycle = match lifecycle {
            true => Some(self.lifecycle.lock().await),
            false => None,
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let id = arm_id(&input.path);
        if meta.name == "ApiManagementService_CheckNameAvailability" {
            let name = input.body["name"].as_str().unwrap_or_default();
            let (reason, message) = if !global_names::valid_label(name, 1, 50, true) {
                ("Invalid", "The service name is not valid.")
            } else if !global_names::available(engine, sb, "Microsoft.ApiManagement/service", name)
            {
                ("AlreadyExists", "The service name is already in use.")
            } else {
                ("Valid", "")
            };
            return Ok(OpOutput::json(json!({
                "nameAvailable": reason == "Valid", "reason": reason, "message": message,
            })));
        }
        if meta.name.starts_with("DeletedServices_") {
            if meta.name == "DeletedServices_ListBySubscription" {
                let prefix = id.to_ascii_lowercase();
                let prefix = format!(
                    "{}/providers/",
                    &prefix[..prefix.find("/providers").unwrap_or(0)]
                );
                let items: Vec<_> = engine
                    .list(sb, DELETED, "")
                    .into_iter()
                    .filter(|r| r.id.starts_with(&prefix))
                    .map(|r| r.body)
                    .collect();
                return Ok(OpOutput::json(json!({ "value": items })));
            }
            let name = id.rsplit('/').next().unwrap_or_default();
            let rec = engine
                .get(sb, DELETED, &id.to_ascii_lowercase())
                .ok_or_else(|| {
                    CloudError::not_found(format!(
                        "Api Management service {name} was not found in the deleted services."
                    ))
                    .with_code("ResourceNotFound")
                })?;
            if meta.name == "DeletedServices_Purge" {
                engine.delete(sb, DELETED, &rec.id);
                engine.delete(sb, DELETED_STATE, &rec.id);
                return Ok(OpOutput::json(json!({})));
            }
            return Ok(OpOutput::json(rec.body));
        }
        if let Some(out) = self.setting(ctx, meta.name, &id, &input)? {
            return Ok(out);
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("apimanagement", meta.name))?;
        let previous = engine.get(sb, SERVICE, &id.to_ascii_lowercase());
        if binding.resource == SERVICE && binding.verb == CrudVerb::Upsert && previous.is_none() {
            let name = id.rsplit('/').next().unwrap_or_default();
            let sub = input
                .param("subscriptionId")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let prefix = format!("/subscriptions/{sub}/providers/");
            let tombstone = engine
                .list(sb, DELETED, "")
                .into_iter()
                .find(|r| r.id.starts_with(&prefix) && r.name.eq_ignore_ascii_case(name));
            if let Some(tomb) = &tombstone {
                if input.body["properties"]["restore"] == true {
                    let original = tomb.body["properties"]["serviceId"]
                        .as_str()
                        .unwrap_or_default();
                    if !original.eq_ignore_ascii_case(&id) {
                        return Err(CloudError::invalid(format!(
                            "Api Management service {name} can only be restored to {original}."
                        ))
                        .with_code("InvalidParameters"));
                    }
                    let state = engine.get(sb, DELETED_STATE, &tomb.id).ok_or_else(|| {
                        CloudError::not_found(format!(
                            "Api Management service {name} has no state to restore."
                        ))
                        .with_code("ResourceNotFound")
                    })?;
                    let t = CrudTarget {
                        id: id.to_ascii_lowercase(),
                        name: state.name.clone(),
                        parent: state.body["parent"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    };
                    let rec = engine
                        .create(sb, SERVICE, &t, state.body["service"].clone())?
                        .ok_or_else(|| {
                            CloudError::internal("service was recreated concurrently")
                        })?;
                    engine.delete(sb, DELETED, &tomb.id);
                    engine.delete(sb, DELETED_STATE, &tomb.id);
                    return Ok(OpOutput::json(rec.body));
                }
            }
            if tombstone.is_some() {
                return Err(CloudError::new(
                    mcle_sdk::error::ErrorKind::Conflict,
                    format!("Api Management service {name} is soft-deleted. Purge or restore it before creating it again."),
                )
                .with_code("ServiceAlreadyExistsInSoftDeletedState")
                .with_status(409));
            }
        }
        if binding.resource == "named_value" {
            self.require_service(ctx, &id)?;
            if binding.verb == CrudVerb::Upsert
                && input.body["properties"]["displayName"]
                    .as_str()
                    .is_none_or(|n| n.trim().is_empty())
            {
                return Err(
                    CloudError::invalid("Required property 'displayName' is missing.")
                        .with_code("ValidationError"),
                );
            }
        }
        if binding.resource == SERVICE && binding.verb == CrudVerb::Upsert {
            validate_service(&id, &input.body, previous.is_some())?;
        }
        let mut out = self.generic.serve(ctx, meta, input).await?;
        if binding.resource == "named_value" {
            let redact = |v: &mut serde_json::Value| {
                if v["properties"]["secret"] == true {
                    if let Some(p) = v["properties"].as_object_mut() {
                        p.remove("value");
                    }
                }
            };
            if let Body::Json(body) = &mut out.body {
                match body["value"].as_array_mut() {
                    Some(items) => items.iter_mut().for_each(redact),
                    None => redact(body),
                }
            }
        }
        match (binding.resource, binding.verb) {
            (SERVICE, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, SERVICE, &id.to_ascii_lowercase()) {
                    let name = id
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let mut body = rec.body.clone();
                    let created = previous
                        .as_ref()
                        .and_then(|p| {
                            p.body["properties"]["createdAtUtc"]
                                .as_str()
                                .map(String::from)
                        })
                        .unwrap_or_else(|| self.now());
                    let p = &mut body["properties"];
                    p["createdAtUtc"] = json!(created);
                    p["gatewayUrl"] = json!(format!("https://{name}.azure-api.net"));
                    p["gatewayRegionalUrl"] =
                        json!(format!("https://{name}-eastus-01.regional.azure-api.net"));
                    p["portalUrl"] = json!(format!("https://{name}.portal.azure-api.net"));
                    p["developerPortalUrl"] =
                        json!(format!("https://{name}.developer.azure-api.net"));
                    p["managementApiUrl"] =
                        json!(format!("https://{name}.management.azure-api.net"));
                    p["scmUrl"] = json!(format!("https://{name}.scm.azure-api.net"));
                    p["publicIPAddresses"] = json!(["20.0.0.1"]);
                    if p["hostnameConfigurations"].is_null() {
                        p["hostnameConfigurations"] = json!([{
                            "type": "Proxy", "hostName": format!("{name}.azure-api.net"),
                            "negotiateClientCertificate": false, "defaultSslBinding": true,
                            "certificateSource": "BuiltIn",
                        }]);
                    }
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            (SERVICE, CrudVerb::Delete) => {
                delete_descendants(engine, sb, &id);
                if let Some(prev) = previous {
                    let location = prev.body["location"].as_str().unwrap_or("eastus");
                    if let Some(did) = deleted_id(&id, location) {
                        let body = json!({
                            "id": did, "name": prev.name, "location": location,
                            "type": "Microsoft.ApiManagement/deletedservices",
                            "properties": {"serviceId": id, "deletionDate": self.now(), "scheduledPurgeDate": self.now()},
                        });
                        let t = CrudTarget {
                            id: did.to_ascii_lowercase(),
                            name: prev.name.clone(),
                            parent: String::new(),
                        };
                        engine.delete(sb, DELETED, &t.id);
                        engine.create(sb, DELETED, &t, body)?;
                        engine.delete(sb, DELETED_STATE, &t.id);
                        let state = json!({"service": prev.body, "parent": prev.parent});
                        engine.create(sb, DELETED_STATE, &t, state)?;
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
