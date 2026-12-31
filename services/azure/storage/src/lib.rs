#![forbid(unsafe_code)]

mod data_resources;
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::account_keys;
use mcle_cloud_azure::global_names;
use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_cloud_azure::storage_props;
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_engine_object::ObjectEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const ACCOUNT: &str = "account";
const SERVICE: &str = "service_properties";
const ROTATION: &str = "key_rotation";

/// Generic ARM CRUD for storage accounts and blob containers. An account gets its endpoints,
/// a globally unique name and regenerable keys; its blob, file, queue and table services each
/// have one `default` set of properties.
pub struct Storage {
    generic: GenericCrudFacade,
    objects: ObjectEngine,
    data: data_resources::DataResources,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Storage {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        objects: ObjectEngine::new(host),
        data: data_resources::DataResources::new(host),
        host: host.clone(),
    })
}

/// Public endpoints for an account (`https://<name>.blob.core.windows.net/`, …).
pub fn endpoints(name: &str, suffix: &str) -> Value {
    let n = name.to_ascii_lowercase();
    let e = |svc: &str| json!(format!("https://{n}{suffix}.{svc}.core.windows.net/"));
    json!({"blob": e("blob"), "queue": e("queue"), "table": e("table"), "file": e("file"),
        "web": json!(format!("https://{n}{suffix}.z13.web.core.windows.net/")), "dfs": e("dfs")})
}

fn geo_redundant(sku: &str) -> bool {
    sku.contains("GRS") || sku.contains("GZRS")
}

fn pair(region: &str) -> &'static str {
    match region {
        "eastus" => "westus",
        "westus" => "eastus",
        "eastus2" => "centralus",
        "westeurope" => "northeurope",
        "northeurope" => "westeurope",
        _ => "westus",
    }
}

/// Which service-properties singleton an operation addresses, and its defaults.
fn service_kind(op: &str) -> Option<(&'static str, Value)> {
    Some(match op.split('_').next()? {
        "BlobServices" => (
            "blobServices",
            json!({"cors": {"corsRules": []}, "deleteRetentionPolicy": {"enabled": false, "allowPermanentDelete": false}}),
        ),
        "FileServices" => (
            "fileServices",
            json!({"cors": {"corsRules": []}, "shareDeleteRetentionPolicy": {"enabled": true, "days": 7}, "protocolSettings": {"smb": {}}}),
        ),
        "QueueServices" => ("queueServices", json!({"cors": {"corsRules": []}})),
        "TableServices" => ("tableServices", json!({"cors": {"corsRules": []}})),
        _ => return None,
    })
}

fn valid_account_name(name: &str) -> bool {
    (3..=24).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn invalid_name(name: &str) -> CloudError {
    CloudError::invalid(format!(
        "{name} is not a valid storage account name. Storage account name must be between 3 and 24 characters in length and use numbers and lower-case letters only."
    ))
    .with_code("AccountNameInvalid")
}

fn valid_container_name(name: &str) -> bool {
    (3..=63).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn not_found(account: &str) -> CloudError {
    CloudError::not_found(format!("The storage account {account} was not found."))
        .with_code("StorageAccountNotFound")
}

impl Storage {
    fn engine(&self) -> &CrudEngine {
        self.generic.engine()
    }

    fn account(&self, sb: &SandboxId, id: &str) -> Result<Value, CloudError> {
        self.engine()
            .get(sb, ACCOUNT, &id.to_ascii_lowercase())
            .map(|r| r.body)
            .ok_or_else(|| not_found(id.rsplit('/').next().unwrap_or_default()))
    }

    fn keys(&self, sb: &SandboxId, account: &str) -> Value {
        let id = format!("{}/keyrotation", account.to_ascii_lowercase());
        let n = self
            .engine()
            .get(sb, ROTATION, &id)
            .map(|r| r.body)
            .unwrap_or_else(|| json!({}));
        let created = self
            .engine()
            .get(sb, ACCOUNT, &account.to_ascii_lowercase())
            .and_then(|r| {
                r.body["properties"]["creationTime"]
                    .as_str()
                    .map(String::from)
            })
            .unwrap_or_default();
        let k = |name: &str, slot: u8| {
            json!({"keyName": name, "permissions": "FULL", "creationTime": created,
                "value": key(&format!("{}#{name}#{}", account.to_ascii_lowercase(), n[name].as_u64().unwrap_or(0)), slot)})
        };
        let keys = json!({"keys": [k("key1", 1), k("key2", 2)]});
        let values: Vec<String> = [0, 1]
            .iter()
            .filter_map(|i| keys["keys"][i]["value"].as_str().map(str::to_string))
            .collect();
        let name = account.rsplit('/').next().unwrap_or(account);
        account_keys::record(&self.host, sb, name, &values);
        keys
    }

    fn regenerate(&self, sb: &SandboxId, account: &str, name: &str) -> Result<(), CloudError> {
        if !matches!(name, "key1" | "key2") {
            return Err(CloudError::invalid(format!("Invalid keyName '{name}'.")));
        }
        let engine = self.engine();
        let id = format!("{}/keyrotation", account.to_ascii_lowercase());
        match engine.get(sb, ROTATION, &id) {
            Some(r) => {
                let mut body = r.body.clone();
                body[name] = json!(body[name].as_u64().unwrap_or(0) + 1);
                engine.replace(sb, r, body)?;
            }
            None => {
                let t = CrudTarget {
                    id: id.clone(),
                    name: "keyrotation".into(),
                    parent: format!("{}/", account.to_ascii_lowercase()),
                };
                engine.create(sb, ROTATION, &t, json!({ name: 1 }))?;
            }
        }
        Ok(())
    }

    fn service_properties(
        &self,
        sb: &SandboxId,
        op: &str,
        account: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (kind, defaults) =
            service_kind(op).ok_or_else(|| CloudError::internal("not a service op"))?;
        let acct = self.account(sb, account)?;
        let display = format!("{account}/{kind}/default");
        let id = display.to_ascii_lowercase();
        let engine = self.engine();
        let stored = engine.get(sb, SERVICE, &id);
        let render = |props: &Value| {
            let mut out = json!({"id": display, "name": "default",
                "type": format!("Microsoft.Storage/storageAccounts/{kind}"), "properties": props});
            if matches!(kind, "blobServices" | "fileServices") {
                out["sku"] = acct["sku"].clone();
            }
            out
        };
        if op.ends_with("_SetServiceProperties") {
            let props = input.body["properties"].clone();
            let mut merged = stored.as_ref().map(|r| r.body.clone()).unwrap_or(defaults);
            if let (Some(m), Some(p)) = (merged.as_object_mut(), props.as_object()) {
                for (k, v) in p {
                    m.insert(k.clone(), v.clone());
                }
            }
            match stored {
                Some(r) => {
                    engine.replace(sb, r, merged.clone())?;
                }
                None => {
                    let t = CrudTarget {
                        id: id.clone(),
                        name: "default".into(),
                        parent: format!("{}/", account.to_ascii_lowercase()),
                    };
                    engine.create(sb, SERVICE, &t, merged.clone())?;
                }
            }
            return Ok(OpOutput::json(render(&merged)));
        }
        let props = stored.map(|r| r.body).unwrap_or(defaults);
        Ok(OpOutput::json(if op.ends_with("_List") {
            json!({"value": [render(&props)]})
        } else {
            render(&props)
        }))
    }

    fn custom(
        &self,
        ctx: &RequestContext,
        op: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        if op == "StorageAccounts_CheckNameAvailability" {
            let wanted = input.body["name"].as_str().unwrap_or_default();
            if !valid_account_name(wanted) {
                return Ok(OpOutput::json(json!({"nameAvailable": false,
                    "reason": "AccountNameInvalid",
                    "message": format!("{wanted} is not a valid storage account name. Storage account name must be between 3 and 24 characters in length and use numbers and lower-case letters only.")})));
            }
            let taken = !global_names::available(
                self.engine(),
                sb,
                "Microsoft.Storage/storageAccounts",
                wanted,
            );
            return Ok(OpOutput::json(if taken {
                json!({"nameAvailable": false, "reason": "AlreadyExists",
                    "message": format!("The storage account named {wanted} is already taken.")})
            } else {
                json!({"nameAvailable": true})
            }));
        }
        // Everything else lives under an account: `.../storageAccounts/{name}/...`.
        let lower = id.to_ascii_lowercase();
        let cut = lower
            .find("/storageaccounts/")
            .map(|i| i + "/storageaccounts/".len())
            .ok_or_else(|| CloudError::invalid("not a storage account path"))?;
        let end = lower[cut..]
            .find('/')
            .map(|i| cut + i)
            .unwrap_or(lower.len());
        let account = &id[..end];
        if service_kind(op).is_some() {
            return self.service_properties(sb, op, account, input);
        }
        let acct = self.account(sb, account)?;
        if op.starts_with("Queue_") {
            return self.data.queue(sb, op, account, input);
        }
        if op.starts_with("Table_") {
            return self.data.table(sb, op, account, input);
        }
        Ok(match op {
            "StorageAccounts_ListKeys" => OpOutput::json(self.keys(sb, account)),
            "StorageAccounts_RegenerateKey" => {
                self.regenerate(
                    sb,
                    account,
                    input.body["keyName"].as_str().unwrap_or_default(),
                )?;
                OpOutput::json(self.keys(sb, account))
            }
            "StorageAccounts_GetCustomerInitiatedMigration" => OpOutput::json(json!({
                "id": format!("{account}/accountMigrations/default"),
                "name": "default",
                "type": "Microsoft.Storage/storageAccounts/accountMigrations",
                "properties": {"targetSkuName": acct["sku"]["name"], "migrationStatus": "Complete"},
            })),
            _ => return Err(CloudError::not_implemented("storage", op)),
        })
    }

    fn shape_account(&self, id: &str, body: &mut Value) {
        let name = id.rsplit('/').next().unwrap_or_default().to_string();
        let location = body["location"]
            .as_str()
            .unwrap_or("eastus")
            .to_ascii_lowercase();
        let sku = body["sku"]["name"]
            .as_str()
            .unwrap_or("Standard_LRS")
            .to_string();
        if body["sku"]["tier"].is_null() {
            body["sku"]["tier"] = json!(if sku.starts_with("Premium") {
                "Premium"
            } else {
                "Standard"
            });
        }
        let p = &mut body["properties"];
        p["primaryEndpoints"] = endpoints(&name, "");
        p["primaryLocation"] = json!(location);
        p["statusOfPrimary"] = json!("available");
        if p["creationTime"].is_null() {
            p["creationTime"] = json!(self.host.clock.now().format(&Rfc3339).unwrap_or_default());
        }
        if p["keyCreationTime"].is_null() {
            p["keyCreationTime"] = json!({"key1": p["creationTime"], "key2": p["creationTime"]});
        }
        let obj = p.as_object_mut();
        if geo_redundant(&sku) {
            if let Some(o) = obj {
                o.insert("secondaryLocation".into(), json!(pair(&location)));
                o.insert("statusOfSecondary".into(), json!("available"));
                if sku.contains("RA") {
                    o.insert("secondaryEndpoints".into(), endpoints(&name, "-secondary"));
                } else {
                    o.remove("secondaryEndpoints");
                }
            }
        } else if let Some(o) = obj {
            for k in [
                "secondaryLocation",
                "statusOfSecondary",
                "secondaryEndpoints",
            ] {
                o.remove(k);
            }
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Storage {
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
        let engine = self.engine();
        let sb = &ctx.sandbox;
        if binding.verb == CrudVerb::Delete
            && engine
                .get(sb, binding.resource, &id.to_ascii_lowercase())
                .is_none()
        {
            return Ok(OpOutput::empty(204));
        }
        if binding.resource == ACCOUNT && binding.verb == CrudVerb::Upsert {
            let name = id.rsplit('/').next().unwrap_or_default();
            if !valid_account_name(name) {
                return Err(invalid_name(name));
            }
        }
        if binding.resource == "container" && binding.verb == CrudVerb::Upsert {
            let lower = id.to_ascii_lowercase();
            if let Some(end) = lower.find("/blobservices/") {
                self.account(sb, &id[..end])?;
            }
            let name = id.rsplit('/').next().unwrap_or_default();
            if !valid_container_name(name) {
                return Err(CloudError::invalid(format!(
                    "The specified resource name {name} is not valid."
                ))
                .with_code("InvalidResourceName"));
            }
        }
        if matches!(binding.resource, "file_share" | "encryption_scope")
            && binding.verb != CrudVerb::List
        {
            let lower = id.to_ascii_lowercase();
            if let Some(end) = lower
                .find("/fileservices/")
                .or_else(|| lower.find("/encryptionscopes/"))
            {
                self.account(sb, &id[..end])?;
            }
            let name = id.rsplit('/').next().unwrap_or_default();
            if binding.resource == "file_share"
                && binding.verb == CrudVerb::Upsert
                && !valid_container_name(name)
            {
                return Err(CloudError::invalid(format!(
                    "The specified resource name {name} is not valid."
                ))
                .with_code("InvalidResourceName"));
            }
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            (ACCOUNT, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, ACCOUNT, &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    self.shape_account(&id, &mut body);
                    out.body = Body::Json(engine.replace(sb, rec, body)?.body);
                }
            }
            (_, CrudVerb::Upsert) => {
                if let Some(rec) = engine.get(sb, binding.resource, &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    body["properties"]["lastModifiedTime"] =
                        json!(rec.updated.format(&Rfc3339).unwrap_or_default());
                    out.body = Body::Json(engine.replace(sb, rec, body)?.body);
                }
            }
            (_, CrudVerb::Delete) => {
                storage_props::purge_blobs(engine, &self.objects, sb, &id);
                delete_descendants(engine, sb, &id);
            }
            _ => {}
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_redundancy() {
        assert_eq!(
            endpoints("Acct", "")["blob"],
            "https://acct.blob.core.windows.net/"
        );
        assert!(geo_redundant("Standard_RAGRS"));
        assert!(!geo_redundant("Standard_ZRS"));
    }
}
