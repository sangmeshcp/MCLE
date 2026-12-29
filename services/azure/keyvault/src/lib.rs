#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::shaper::{adopt, arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CloudId, CrudVerb, Host, LroBehavior, OpId, OpInput, OpMeta,
    OpOutput, RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const VAULT: &str = "vault";
const DELETED: &str = "deleted_vault";
const POLICY_KINDS: [&str; 4] = ["keys", "secrets", "certificates", "storage"];

/// Generic ARM CRUD for vaults. A vault gets its data-plane URI; deleting one keeps it
/// soft-deleted (with its id and purge date) until it is purged; access policies are edited
/// in place through `accessPolicies/{add|replace|remove}`.
pub struct KeyVault {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(KeyVault {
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

pub fn vault_uri(name: &str) -> String {
    format!("https://{}.vault.azure.net/", name.to_ascii_lowercase())
}

/// 3-24 characters of letters, digits and single hyphens, starting with a letter and ending
/// with a letter or digit.
fn valid_vault_name(name: &str) -> bool {
    let b = name.as_bytes();
    (3..=24).contains(&b.len())
        && b[0].is_ascii_alphabetic()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        && !name.contains("--")
}

fn last(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or_default()
}

fn subscription(id: &str) -> &str {
    id.split('/').nth(2).unwrap_or_default()
}

fn same_principal(a: &Value, b: &Value) -> bool {
    let k = |v: &Value, f: &str| v[f].as_str().unwrap_or_default().to_ascii_lowercase();
    ["tenantId", "objectId", "applicationId"]
        .iter()
        .all(|f| k(a, f) == k(b, f))
}

/// Apply an access-policy edit: `add` unions permissions into a matching entry, `replace`
/// swaps it, `remove` drops it.
fn edit_policies(current: &[Value], kind: &str, changes: &[Value]) -> Vec<Value> {
    let mut out = current.to_vec();
    for change in changes {
        let pos = out.iter().position(|p| same_principal(p, change));
        match (kind, pos) {
            ("remove", Some(i)) => {
                out.remove(i);
            }
            ("add", Some(i)) => {
                for k in POLICY_KINDS {
                    let mut perms: Vec<Value> = out[i]["permissions"][k]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    for p in change["permissions"][k].as_array().into_iter().flatten() {
                        let lower = p.as_str().unwrap_or_default().to_ascii_lowercase();
                        if !perms
                            .iter()
                            .any(|x| x.as_str().unwrap_or_default().eq_ignore_ascii_case(&lower))
                        {
                            perms.push(p.clone());
                        }
                    }
                    if !perms.is_empty() {
                        out[i]["permissions"][k] = json!(perms);
                    }
                }
            }
            ("replace", Some(i)) => out[i] = change.clone(),
            ("add" | "replace", None) => out.push(change.clone()),
            _ => {}
        }
    }
    out
}

impl KeyVault {
    fn now(&self) -> time::OffsetDateTime {
        self.host.clock.now()
    }

    fn deleted_id(sub: &str, location: &str, name: &str) -> String {
        format!(
            "/subscriptions/{sub}/providers/microsoft.keyvault/locations/{}/deletedvaults/{}",
            location.to_ascii_lowercase(),
            name.to_ascii_lowercase()
        )
    }

    fn not_found(name: &str) -> CloudError {
        CloudError::not_found(format!("Vault {name} not found")).with_code("ResourceNotFound")
    }

    fn custom(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        match name {
            "Vaults_CheckNameAvailability" => {
                let wanted = input.body["name"].as_str().unwrap_or_default();
                if !valid_vault_name(wanted) {
                    return Ok(OpOutput::json(json!({"nameAvailable": false,
                        "reason": "AccountNameInvalid",
                        "message": format!("'{wanted}' is not a valid vault name.")})));
                }
                let taken =
                    !global_names::available(engine, sb, "Microsoft.KeyVault/vaults", wanted);
                Ok(OpOutput::json(if taken {
                    json!({"nameAvailable": false, "reason": "AlreadyExists",
                        "message": format!("The vault name '{wanted}' is already in use.")})
                } else {
                    json!({"nameAvailable": true})
                }))
            }
            "Vaults_UpdateAccessPolicy" => {
                let cut = id
                    .to_ascii_lowercase()
                    .rfind("/accesspolicies/")
                    .unwrap_or(id.len());
                let (vault_id, kind) =
                    (&id[..cut], id[cut..].rsplit('/').next().unwrap_or_default());
                let vault_id = vault_id.to_ascii_lowercase();
                let rec = engine
                    .get(sb, VAULT, &vault_id)
                    .ok_or_else(|| Self::not_found(last(&vault_id)))?;
                let kind = kind.to_ascii_lowercase();
                if !matches!(kind.as_str(), "add" | "replace" | "remove") {
                    return Err(CloudError::invalid(
                        "The access policy operation must be add, replace or remove.",
                    )
                    .with_code("InvalidRequestContent"));
                }
                let changes = input.body["properties"]["accessPolicies"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let current = rec.body["properties"]["accessPolicies"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let policies = edit_policies(&current, &kind, &changes);
                let mut body = rec.body.clone();
                body["properties"]["accessPolicies"] = json!(policies);
                let rec = engine.replace(sb, rec, body)?;
                Ok(OpOutput::json(json!({
                    "id": format!("{}/accessPolicies/{kind}", rec.body["id"].as_str().unwrap_or_default()),
                    "type": "Microsoft.KeyVault/vaults/accessPolicies",
                    "properties": {"accessPolicies": rec.body["properties"]["accessPolicies"]},
                })))
            }
            "Vaults_GetDeleted" => engine
                .get(sb, DELETED, &id.to_ascii_lowercase())
                .map(|r| OpOutput::json(r.body))
                .ok_or_else(|| {
                    CloudError::not_found(format!("Vault {} not found", last(id)))
                        .with_code("ResourceNotFound")
                }),
            "Vaults_ListDeleted" => {
                let sub = subscription(id).to_ascii_lowercase();
                let value: Vec<Value> = engine
                    .list(sb, DELETED, "/")
                    .into_iter()
                    .filter(|r| subscription(&r.id).eq_ignore_ascii_case(&sub))
                    .map(|r| r.body)
                    .collect();
                Ok(OpOutput::json(json!({"value": value})))
            }
            "Vaults_PurgeDeleted" => {
                let target = id.strip_suffix("/purge").unwrap_or(id).to_ascii_lowercase();
                engine.delete(sb, DELETED, &target).ok_or_else(|| {
                    CloudError::not_found(format!("Vault {} not found", last(&target)))
                        .with_code("ResourceNotFound")
                })?;
                let op =
                    self.host
                        .lro
                        .start(sb, CloudId::AZURE, LroBehavior::Delete, None, Value::Null);
                let mut out = OpOutput::empty(202);
                out.headers
                    .extend(mcle_cloud_azure::lro_headers(&op, &ctx.public_base_url));
                Ok(out)
            }
            _ => Err(CloudError::not_implemented("keyvault", name)),
        }
    }

    /// Keep a deleted vault recoverable until it is purged.
    fn soft_delete(&self, ctx: &RequestContext, vault: &Value) -> Result<(), CloudError> {
        if vault["properties"]["enableSoftDelete"] == json!(false) {
            return Ok(());
        }
        let vault_id = vault["id"].as_str().unwrap_or_default();
        let name = last(vault_id);
        let location = vault["location"].as_str().unwrap_or("eastus");
        let id = Self::deleted_id(subscription(vault_id), location, name);
        let days = vault["properties"]["softDeleteRetentionInDays"]
            .as_i64()
            .unwrap_or(90);
        let now = self.now();
        let fmt = |t: time::OffsetDateTime| t.format(&Rfc3339).unwrap_or_default();
        let body = json!({
            "id": format!(
                "/subscriptions/{}/providers/Microsoft.KeyVault/locations/{location}/deletedVaults/{name}",
                subscription(vault_id)
            ),
            "name": name,
            "type": "Microsoft.KeyVault/deletedVaults",
            "properties": {
                "vaultId": vault_id,
                "location": location,
                "deletionDate": fmt(now),
                "scheduledPurgeDate": fmt(now + time::Duration::days(days)),
                "tags": vault["tags"],
                "purgeProtectionEnabled": vault["properties"]["enablePurgeProtection"] == json!(true),
            },
        });
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if let Some(old) = engine.get(sb, DELETED, &id) {
            engine.replace(sb, old, body)?;
        } else {
            let t = CrudTarget {
                id: id.clone(),
                name: name.to_ascii_lowercase(),
                parent: id
                    .rsplit_once('/')
                    .map(|(p, _)| p)
                    .unwrap_or_default()
                    .to_string()
                    + "/",
            };
            engine.create(sb, DELETED, &t, body)?;
        }
        Ok(())
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for KeyVault {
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
        adopt(
            self.generic.engine(),
            &ctx.sandbox,
            "Microsoft.KeyVault/vaults",
            VAULT,
        )?;
        let Some(binding) = meta.crud else {
            return self.custom(ctx, meta.name, &id, &input);
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let key = id.to_ascii_lowercase();
        if binding.verb == CrudVerb::Upsert {
            if !valid_vault_name(last(&id)) {
                return Err(CloudError::invalid(format!(
                    "The vault name '{}' is invalid. Use 3-24 letters, digits and hyphens, starting with a letter.",
                    last(&id)
                ))
                .with_code("VaultNameNotValid"));
            }
            if input.body["properties"]["tenantId"]
                .as_str()
                .is_none_or(|t| t.trim().is_empty())
            {
                return Err(CloudError::invalid("The vault tenantId is required.")
                    .with_code("InvalidRequestContent"));
            }
        }
        let before = engine.get(sb, VAULT, &key);
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                if let Some(rec) = engine.get(sb, VAULT, &key) {
                    let mut body = rec.body.clone();
                    body["properties"]["vaultUri"] = json!(vault_uri(last(&id)));
                    if body["properties"]["enablePurgeProtection"] == json!(false) {
                        body["properties"]
                            .as_object_mut()
                            .map(|p| p.remove("enablePurgeProtection"));
                    }
                    let deleted = Self::deleted_id(
                        subscription(&id),
                        body["location"].as_str().unwrap_or_default(),
                        last(&id),
                    );
                    engine.delete(sb, DELETED, &deleted);
                    out.body = Body::Json(engine.replace(sb, rec, body)?.body);
                }
            }
            CrudVerb::Delete => {
                if let Some(v) = before {
                    self.soft_delete(ctx, &v.body)?;
                }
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
    fn access_policy_edits() {
        let p = |obj: &str, secrets: &[&str]| json!({"tenantId": "t", "objectId": obj, "permissions": {"secrets": secrets}});
        let current = vec![p("a", &["Get"])];
        let added = edit_policies(
            &current,
            "add",
            &[p("a", &["get", "List"]), p("b", &["Set"])],
        );
        assert_eq!(added[0]["permissions"]["secrets"], json!(["Get", "List"]));
        assert_eq!(added.len(), 2);
        let replaced = edit_policies(&added, "replace", &[p("a", &["Delete"])]);
        assert_eq!(replaced[0]["permissions"]["secrets"], json!(["Delete"]));
        let removed = edit_policies(&replaced, "remove", &[p("a", &[])]);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0]["objectId"], "b");
    }
}
