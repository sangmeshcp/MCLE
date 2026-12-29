#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_config::{ConfigEngine, ConfigError, Precondition, Put, Revision};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::util::{percent_decode, percent_encode};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const STORE: &str = "store";
const REPLICA: &str = "replica";
const KV_TYPE: &str = "Microsoft.AppConfiguration/configurationStores/keyValues";

/// Stores are ARM records; their key-values (`keyValues/{key}${label}`) are the same
/// config-engine items the data plane at `<store>.azconfig.io` serves.
pub struct AppConfiguration {
    generic: GenericCrudFacade,
    config: ConfigEngine,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(AppConfiguration {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        config: ConfigEngine::new(host),
    })
}

fn valid_replica_name(name: &str) -> bool {
    let edge = |c: char| c.is_ascii_alphanumeric();
    (1..=50).contains(&name.len())
        && name.chars().all(|c| edge(c) || c == '-')
        && name.starts_with(edge)
        && name.ends_with(edge)
}

fn prefix(store: &str) -> String {
    format!("azure/{}|", store.to_ascii_lowercase())
}

fn item_key(store: &str, key: &str, label: Option<&str>) -> String {
    format!(
        "{}{}|{}",
        prefix(store),
        percent_encode(key),
        percent_encode(label.unwrap_or_default())
    )
}

fn not_found(what: &str) -> CloudError {
    CloudError::not_found(format!("The Resource '{what}' was not found."))
        .with_code("ResourceNotFound")
}

fn config_error(e: ConfigError) -> CloudError {
    match e {
        ConfigError::NotFound | ConfigError::NoSuchVersion => not_found(KV_TYPE),
        ConfigError::Locked => {
            CloudError::conflict("The key-value is read-only.").with_code("Conflict")
        }
        ConfigError::PreconditionFailed => CloudError::invalid("The ETag does not match.")
            .with_code("PreconditionFailed")
            .with_status(412),
        e => CloudError::internal(format!("{e:?}")),
    }
}

/// The store ARM id and the `{key}${label}` name in a `keyValues` path.
fn key_value_path(id: &str) -> Option<(String, String, Option<String>)> {
    let lower = id.to_ascii_lowercase();
    let at = lower.find("/keyvalues/")?;
    let store = id[..at].to_string();
    let name = percent_decode(&id[at + "/keyvalues/".len()..]);
    let (k, l) = match name.split_once('$') {
        Some((k, l)) if !l.is_empty() => (k.to_string(), Some(l.to_string())),
        Some((k, _)) => (k.to_string(), None),
        None => (name, None),
    };
    Some((store, k, l))
}

fn key_value_json(
    store_id: &str,
    key: &str,
    label: Option<&str>,
    rev: &Revision,
    locked: bool,
) -> Value {
    let name = match label {
        Some(l) => format!("{key}${l}"),
        None => key.to_string(),
    };
    json!({
        "id": format!("{store_id}/keyValues/{name}"),
        "name": name,
        "type": KV_TYPE,
        "properties": {
            "key": key,
            "label": label,
            "value": rev.value,
            "contentType": rev.content_type,
            "eTag": rev.etag,
            "lastModified": rev.modified.format(&Rfc3339).unwrap_or_default(),
            "locked": locked,
            "tags": rev.tags,
        },
    })
}

impl AppConfiguration {
    fn store_name(id: &str) -> String {
        id.rsplit('/').next().unwrap_or_default().to_string()
    }

    fn require_store(&self, ctx: &RequestContext, store_id: &str) -> Result<(), CloudError> {
        self.generic
            .engine()
            .get(&ctx.sandbox, STORE, &store_id.to_ascii_lowercase())
            .map(|_| ())
            .ok_or_else(|| {
                not_found(&format!(
                    "Microsoft.AppConfiguration/configurationStores/{}",
                    Self::store_name(store_id)
                ))
            })
    }

    fn keys(store_id: &str) -> Value {
        let name = Self::store_name(store_id);
        let endpoint = format!("https://{}.azconfig.io", name.to_ascii_lowercase());
        let entry = |label: &str, slot: u8, read_only: bool| {
            let id = format!("{}-{slot}", &key(store_id, slot)[..4]);
            let secret = key(store_id, slot + if read_only { 2 } else { 0 });
            json!({
                "id": id,
                "name": label,
                "value": secret,
                "connectionString": format!("Endpoint={endpoint};Id={id};Secret={secret}"),
                "lastModified": "2026-01-01T00:00:00+00:00",
                "readOnly": read_only,
            })
        };
        json!({"value": [
            entry("Primary", 1, false),
            entry("Secondary", 2, false),
            entry("Primary Read Only", 1, true),
            entry("Secondary Read Only", 2, true),
        ]})
    }

    fn key_value(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = arm_id(&input.path);
        let (store_id, k, l) =
            key_value_path(&id).ok_or_else(|| CloudError::invalid("Missing key-value name"))?;
        self.require_store(ctx, &store_id)?;
        let store = Self::store_name(&store_id);
        let ek = item_key(&store, &k, l.as_deref());
        let sb = &ctx.sandbox;
        match op {
            "KeyValues_Get" => {
                let item = self.config.get(sb, &ek).ok_or_else(|| not_found(KV_TYPE))?;
                let rev = item.current().ok_or_else(|| not_found(KV_TYPE))?;
                Ok(OpOutput::json(key_value_json(
                    &store_id,
                    &k,
                    l.as_deref(),
                    rev,
                    item.locked,
                )))
            }
            "KeyValues_CreateOrUpdate" => {
                let p = &input.body["properties"];
                let tags: BTreeMap<String, String> = p["tags"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                let put = Put {
                    value: p["value"].as_str().unwrap_or_default().to_string(),
                    content_type: p["contentType"].as_str().map(str::to_string),
                    tags,
                    meta: Value::Null,
                };
                let rev = self
                    .config
                    .put(sb, &ek, put, Precondition::Any, None)
                    .map_err(config_error)?;
                Ok(OpOutput::json(key_value_json(
                    &store_id,
                    &k,
                    l.as_deref(),
                    &rev,
                    false,
                )))
            }
            _ => match self.config.delete(sb, &ek, Precondition::Any) {
                Ok(_) => Ok(OpOutput::empty(200)),
                Err(ConfigError::NotFound) => Ok(OpOutput::empty(204)),
                Err(e) => Err(config_error(e)),
            },
        }
    }

    fn name_available(&self, ctx: &RequestContext, input: &OpInput) -> Value {
        let name = input.body["name"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let valid = (5..=50).contains(&name.len())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !valid {
            return json!({"nameAvailable": false, "reason": "Invalid", "message": "The specified name is invalid."});
        }
        let taken = !global_names::available(
            self.generic.engine(),
            &ctx.sandbox,
            "Microsoft.AppConfiguration/configurationStores",
            &name,
        );
        if taken {
            json!({"nameAvailable": false, "reason": "AlreadyExists", "message": "The specified name is already in use."})
        } else {
            json!({"nameAvailable": true, "message": null, "reason": null})
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for AppConfiguration {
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
        let sb = &ctx.sandbox;
        match meta.name {
            "ConfigurationStores_ListKeys" | "ConfigurationStores_RegenerateKey" => {
                let id = arm_id(&input.path);
                let store = id
                    .rsplit_once('/')
                    .map(|(s, _)| s)
                    .unwrap_or(&id)
                    .to_string();
                self.require_store(ctx, &store)?;
                let all = Self::keys(&store);
                if meta.name.ends_with("RegenerateKey") {
                    let want = input.body["id"].as_str().unwrap_or_default();
                    return all["value"]
                        .as_array()
                        .and_then(|a| a.iter().find(|k| k["id"] == want).cloned())
                        .map(OpOutput::json)
                        .ok_or_else(|| {
                            CloudError::invalid("The key id is invalid.").with_code("InvalidKeyId")
                        });
                }
                return Ok(OpOutput::json(all));
            }
            "Operations_CheckNameAvailability" | "Operations_RegionalCheckNameAvailability" => {
                return Ok(OpOutput::json(self.name_available(ctx, &input)));
            }
            "ConfigurationStores_PurgeDeleted" => return Ok(OpOutput::empty(200)),
            "ConfigurationStores_GetDeleted" => {
                return Err(CloudError::not_found("The deleted store was not found.")
                    .with_code("ResourceNotFound"));
            }
            n if n.starts_with("KeyValues_") => return self.key_value(ctx, n, &input),
            _ => {}
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("appconfiguration", meta.name))?;
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        if binding.resource == REPLICA {
            let store_id = replica_store_id(&id, binding.verb == CrudVerb::List);
            self.require_store(ctx, &store_id)?;
            if matches!(binding.verb, CrudVerb::Upsert | CrudVerb::Update) {
                let name = Self::store_name(&id);
                if !valid_replica_name(&name) {
                    return Err(CloudError::invalid(
                        "Replica name must be 1-50 characters of letters, digits and hyphens, starting and ending with a letter or digit.",
                    )
                    .with_code("InvalidReplicaName"));
                }
                if input.body["location"]
                    .as_str()
                    .is_none_or(|l| l.trim().is_empty())
                {
                    return Err(CloudError::invalid("The replica location is required.")
                        .with_code("InvalidRequestContent"));
                }
                if let Some(p) = input.body.get("properties") {
                    if !(p.is_object() || p.is_null()) {
                        return Err(CloudError::invalid(
                            "The replica properties must be an object.",
                        )
                        .with_code("InvalidRequestContent"));
                    }
                }
            }
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            (REPLICA, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, REPLICA, &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    body["properties"]["endpoint"] = json!(format!(
                        "https://{}-{}.azconfig.io",
                        Self::store_name(&replica_store_id(&id, false)).to_ascii_lowercase(),
                        Self::store_name(&id).to_ascii_lowercase()
                    ));
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            (STORE, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, STORE, &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    body["properties"]["endpoint"] = json!(format!(
                        "https://{}.azconfig.io",
                        Self::store_name(&id).to_ascii_lowercase()
                    ));
                    // Terraform sends an empty object for no customer-managed key.
                    let encryption = &body["properties"]["encryption"]["keyVaultProperties"];
                    if encryption.as_object().is_some_and(|o| o.is_empty()) {
                        if let Some(props) = body["properties"].as_object_mut() {
                            props.remove("encryption");
                        }
                    }
                    if body["properties"]["creationDate"].is_null() {
                        body["properties"]["creationDate"] =
                            body["systemData"]["createdAt"].clone();
                    }
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            (STORE, CrudVerb::Delete) => {
                delete_descendants(engine, sb, &id);
                for (k, _) in self.config.list_all(sb, &prefix(&Self::store_name(&id))) {
                    self.config.purge(sb, &k);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

/// Parent store id of a replica path; the `replicas` segment matches case-insensitively.
fn replica_store_id(id: &str, list: bool) -> String {
    let lower = id.to_ascii_lowercase();
    let cut = if list {
        lower.strip_suffix("/replicas").map(str::len)
    } else {
        lower.rfind("/replicas/")
    };
    cut.map_or_else(|| id.to_string(), |n| id[..n].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_value_names() {
        let id = "/subscriptions/s/resourceGroups/g/providers/Microsoft.AppConfiguration/configurationStores/c/keyValues/app%3Aurl$prod";
        let (store, k, l) = key_value_path(id).unwrap_or_default();
        assert!(store.ends_with("/configurationStores/c"));
        assert_eq!((k.as_str(), l.as_deref()), ("app:url", Some("prod")));
        assert_eq!(
            key_value_path(&format!("{store}/keyValues/x$")).map(|t| t.2),
            Some(None)
        );
    }
}
