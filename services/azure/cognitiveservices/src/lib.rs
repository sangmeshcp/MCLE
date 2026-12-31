#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{adopt, arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const ACCOUNT: &str = "account";
const DELETED: &str = "deleted-account";
const KEYS: &str = "account-keys";

/// `/subscriptions/{s}/resourceGroups/{rg}/providers/{ns}/accounts/{name}` as the id the
/// soft-deleted account is read and purged by.
fn deleted_id(account_id: &str, location: &str) -> Option<String> {
    let parts: Vec<&str> = account_id.trim_start_matches('/').split('/').collect();
    let (sub, rg, name) = (parts.get(1)?, parts.get(3)?, parts.last()?);
    Some(format!(
        "/subscriptions/{sub}/providers/Microsoft.CognitiveServices/locations/{location}/resourceGroups/{rg}/deletedAccounts/{name}"
    ))
}

fn not_found(name: &str) -> CloudError {
    CloudError::not_found(format!(
        "The Resource 'Microsoft.CognitiveServices/accounts/{name}' was not found."
    ))
    .with_code("ResourceNotFound")
}

/// Generic ARM CRUD; an account reports its endpoint and access keys.
pub struct CognitiveServices {
    generic: GenericCrudFacade,
    host: Host,
    rotations: std::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(CognitiveServices {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        rotations: std::sync::Mutex::new(()),
    })
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for CognitiveServices {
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
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let id = arm_id(&input.path);
        if meta.name.starts_with("DeletedAccounts_") {
            let key = id.to_ascii_lowercase();
            let name = id.rsplit('/').next().unwrap_or_default();
            if meta.name == "DeletedAccounts_List" {
                let items: Vec<_> = engine
                    .list(sb, DELETED, "")
                    .into_iter()
                    .filter(|r| {
                        r.id.starts_with(&format!(
                            "{}/providers/",
                            &key[..key.find("/providers").unwrap_or(0)]
                        ))
                    })
                    .map(|r| r.body)
                    .collect();
                return Ok(OpOutput::json(json!({ "value": items })));
            }
            let rec = engine
                .get(sb, DELETED, &key)
                .ok_or_else(|| not_found(name))?;
            if meta.name == "DeletedAccounts_Purge" {
                engine.delete(sb, DELETED, &rec.id);
                return Ok(OpOutput::json(json!({})));
            }
            return Ok(OpOutput::json(rec.body));
        }
        adopt(engine, sb, "Microsoft.CognitiveServices/accounts", ACCOUNT)?;
        if matches!(meta.name, "Accounts_ListKeys" | "Accounts_RegenerateKey") {
            let account = id.rsplit_once('/').map(|(a, _)| a).unwrap_or_default();
            let akey = account.to_ascii_lowercase();
            engine
                .get(sb, ACCOUNT, &akey)
                .ok_or_else(|| not_found(account.rsplit('/').next().unwrap_or_default()))?;
            let _guard = self
                .rotations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stored = engine.get(sb, KEYS, &akey);
            let mut gens = stored.as_ref().map(|r| r.body.clone()).unwrap_or(json!({}));
            if meta.name == "Accounts_RegenerateKey" {
                let slot = match input.body["keyName"].as_str() {
                    Some(k) if k.eq_ignore_ascii_case("Key1") => "key1",
                    Some(k) if k.eq_ignore_ascii_case("Key2") => "key2",
                    _ => {
                        return Err(CloudError::invalid("keyName must be Key1 or Key2.")
                            .with_code("InvalidRequestContent"))
                    }
                };
                gens[slot] = json!(gens[slot].as_u64().unwrap_or(0) + 1);
                match stored {
                    Some(r) => {
                        engine.replace(sb, r, gens.clone())?;
                    }
                    None => {
                        let t = CrudTarget {
                            id: akey.clone(),
                            name: account.rsplit('/').next().unwrap_or_default().to_string(),
                            parent: akey.clone(),
                        };
                        engine.create(sb, KEYS, &t, gens.clone())?.ok_or_else(|| {
                            CloudError::internal("account keys were written concurrently")
                        })?;
                    }
                }
            }
            let k = |slot: u8, label: &str| {
                let n = gens[label].as_u64().unwrap_or(0);
                key(&format!("{account}#{n}"), slot)
            };
            return Ok(OpOutput::json(
                json!({"key1": k(1, "key1"), "key2": k(2, "key2")}),
            ));
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("cognitiveservices", meta.name))?;
        if binding.resource == ACCOUNT {
            let p = input.body.get("properties");
            if p.is_some_and(|p| !p.is_object()) {
                return Err(CloudError::invalid("properties must be an object.")
                    .with_code("InvalidRequestContent"));
            }
        }
        if binding.resource == "deployment" {
            let lower = id.to_ascii_lowercase();
            let account = lower
                .match_indices('/')
                .nth(8)
                .map_or(lower.as_str(), |(i, _)| &lower[..i]);
            if engine.get(sb, ACCOUNT, account).is_none() {
                return Err(not_found(account.rsplit('/').next().unwrap_or_default()));
            }
            if binding.verb == CrudVerb::Upsert
                && input.body["properties"]["model"]["name"]
                    .as_str()
                    .is_none_or(|n| n.trim().is_empty())
            {
                return Err(
                    CloudError::invalid("The deployment model name is required.")
                        .with_code("InvalidRequestContent"),
                );
            }
        }
        let previous = engine.get(sb, ACCOUNT, &id.to_ascii_lowercase());
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            (ACCOUNT, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, ACCOUNT, &id.to_ascii_lowercase()) {
                    let name = id.rsplit('/').next().unwrap_or_default();
                    let mut body = rec.body.clone();
                    let p = &mut body["properties"];
                    let host = p["customSubDomainName"]
                        .as_str()
                        .unwrap_or(name)
                        .to_ascii_lowercase();
                    p["endpoint"] = json!(format!("https://{host}.cognitiveservices.azure.com/"));
                    p["internalId"] = json!(key(&id, 3)
                        .chars()
                        .filter(char::is_ascii_alphanumeric)
                        .take(32)
                        .collect::<String>());
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            (ACCOUNT, CrudVerb::Delete) => {
                delete_descendants(engine, sb, &id);
                engine.delete(sb, KEYS, &id.to_ascii_lowercase());
                if let Some(prev) = previous {
                    let location = prev.body["location"].as_str().unwrap_or("eastus");
                    if let Some(did) = deleted_id(&id, location) {
                        let mut body = prev.body.clone();
                        body["id"] = json!(did);
                        body["type"] = json!("Microsoft.CognitiveServices/deletedAccounts");
                        body["properties"]["deletionDate"] = json!(self
                            .host
                            .clock
                            .now()
                            .format(&time::format_description::well_known::Rfc3339)
                            .unwrap_or_default());
                        let t = CrudTarget {
                            id: did.to_ascii_lowercase(),
                            name: prev.name.clone(),
                            parent: String::new(),
                        };
                        engine.delete(sb, DELETED, &t.id);
                        engine.create(sb, DELETED, &t, body)?;
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
