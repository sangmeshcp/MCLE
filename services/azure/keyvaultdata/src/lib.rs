#![forbid(unsafe_code)]

mod backup;
mod certificates;
#[path = "../gen/mod.rs"]
pub mod gen;
mod keys;
mod secrets;
mod x509;

use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_engine_kms::KmsEngine;
use mcle_engine_secrets::SecretsEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const SECRET: &str = "kv_secret";
const KEY: &str = "kv_key";
const CONTACTS: &str = "kv_certificate_contacts";
const CERTIFICATE: &str = "kv_certificate";
const RETENTION_DAYS: i64 = 90;

/// Key Vault secrets and keys, addressed by the vault's host (`<vault>.vault.azure.net`).
/// Each object keeps its versions; deleting one keeps it recoverable until it is purged.
/// Secret versions are the secrets engine's. Each key version is a key in the kms engine;
/// only its public half is ever returned.
pub struct KeyVaultData {
    generic: GenericCrudFacade,
    versions: SecretsEngine,
    keys: KmsEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(KeyVaultData {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            Arc::new(NoShaper),
        ),
        versions: SecretsEngine::new(host),
        keys: KmsEngine::new(host),
        host: host.clone(),
    })
}

/// Which kind of object an operation works on, and how the API names it.
#[derive(Clone, Copy)]
struct Kind {
    ty: &'static str,
    path: &'static str,
    deleted_path: &'static str,
    noun: &'static str,
}

const SECRETS: Kind = Kind {
    ty: SECRET,
    path: "secrets",
    deleted_path: "deletedsecrets",
    noun: "Secret",
};
const KEYS: Kind = Kind {
    ty: KEY,
    path: "keys",
    deleted_path: "deletedkeys",
    noun: "Key",
};

const CERTIFICATES: Kind = Kind {
    ty: CERTIFICATE,
    path: "certificates",
    deleted_path: "deletedcertificates",
    noun: "Certificate",
};

impl KeyVaultData {
    fn engine(&self) -> &CrudEngine {
        self.generic.engine()
    }

    fn now(&self) -> i64 {
        self.host.clock.now().unix_timestamp()
    }

    fn not_found(kind: Kind, name: &str, vault: &str) -> CloudError {
        CloudError::not_found(format!(
            "A {} with (name/id) {name} was not found in this key vault. vault: {vault}",
            kind.noun.to_ascii_lowercase()
        ))
        .with_code(format!("{}NotFound", kind.noun))
    }

    fn record_id(vault: &str, kind: Kind, name: &str) -> String {
        format!(
            "vault:{}/{}/{}",
            vault.to_ascii_lowercase(),
            kind.path,
            name.to_ascii_lowercase()
        )
    }

    /// The kms engine key that holds one key version's material.
    fn material(vault: &str, name: &str, version: &str) -> String {
        format!(
            "azure/{}/{}/{}",
            vault.to_ascii_lowercase(),
            name.to_ascii_lowercase(),
            version.to_ascii_lowercase()
        )
    }

    fn record(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: Kind,
        name: &str,
    ) -> Option<CrudRecord> {
        self.engine()
            .get(&ctx.sandbox, kind.ty, &Self::record_id(vault, kind, name))
    }

    /// A live (not soft-deleted) object, or the service's not-found error.
    fn live(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: Kind,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.record(ctx, vault, kind, name)
            .filter(|r| r.body["deleted"].is_null())
            .ok_or_else(|| Self::not_found(kind, name, vault))
    }

    fn deleted(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: Kind,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.record(ctx, vault, kind, name)
            .filter(|r| !r.body["deleted"].is_null())
            .ok_or_else(|| {
                CloudError::not_found(format!(
                    "Deleted {} not found: {name}",
                    kind.noun.to_ascii_lowercase()
                ))
                .with_code(format!("{}NotFound", kind.noun))
            })
    }

    fn attributes(&self, given: &Value, previous: Option<&Value>) -> Value {
        let now = self.now();
        let mut a = previous.cloned().unwrap_or_else(|| {
            json!({"enabled": true, "created": now, "recoveryLevel": "Recoverable+Purgeable",
                "recoverableDays": RETENTION_DAYS})
        });
        if let Some(g) = given.as_object() {
            for (k, v) in g {
                if !v.is_null()
                    && !matches!(
                        k.as_str(),
                        "created" | "updated" | "recoveryLevel" | "recoverableDays"
                    )
                {
                    a[k] = v.clone();
                }
            }
        }
        a["updated"] = json!(now);
        a
    }

    /// Add a new current version to an object, creating it if needed.
    fn add_version(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: Kind,
        name: &str,
        version: Value,
    ) -> Result<CrudRecord, CloudError> {
        let engine = self.engine();
        let sb = &ctx.sandbox;
        match self.record(ctx, vault, kind, name) {
            Some(r) if !r.body["deleted"].is_null() => Err(CloudError::conflict(format!(
                "{} {name} is currently in a deleted but recoverable state, and its name cannot be reused; in this state, the {} can only be recovered or purged.",
                kind.noun,
                kind.noun.to_ascii_lowercase()
            ))
            .with_code("Conflict")),
            Some(r) => {
                let mut body = r.body.clone();
                if !body["versions"].is_array() {
                    body["versions"] = json!([]);
                }
                body["versions"]
                    .as_array_mut()
                    .ok_or_else(|| CloudError::internal("corrupt record"))?
                    .push(version);
                engine.replace(sb, r, body)
            }
            None => {
                let id = Self::record_id(vault, kind, name);
                let t = CrudTarget {
                    id: id.clone(),
                    name: name.to_string(),
                    parent: format!("vault:{}/{}/", vault.to_ascii_lowercase(), kind.path),
                };
                engine
                    .create(sb, kind.ty, &t, json!({"name": name, "versions": [version]}))?
                    .ok_or_else(|| CloudError::conflict(format!("{} {name} already exists.", kind.noun)))
            }
        }
    }

    fn version<'a>(record: &'a CrudRecord, wanted: Option<&str>) -> Option<&'a Value> {
        let versions = record.body["versions"].as_array()?;
        match wanted.filter(|v| !v.is_empty()) {
            None => versions.last(),
            Some(w) => versions.iter().find(|v| {
                v["version"]
                    .as_str()
                    .is_some_and(|x| x.eq_ignore_ascii_case(w))
            }),
        }
    }
}

/// Renders objects with the ids of the vault the client addressed.
struct View<'a> {
    base: &'a str,
}

impl View<'_> {
    fn secret(&self, name: &str, v: &Value, with_value: bool) -> Value {
        let mut out = Map::new();
        if with_value {
            out.insert("value".into(), v["value"].clone());
        }
        out.insert(
            "id".into(),
            json!(format!(
                "{}/secrets/{name}/{}",
                self.base,
                v["version"].as_str().unwrap_or_default()
            )),
        );
        out.insert("attributes".into(), v["attributes"].clone());
        for k in ["contentType", "tags"] {
            if !v[k].is_null() {
                out.insert(k.into(), v[k].clone());
            }
        }
        // A certificate's secret names the key that shares its version.
        if v["managed"] == true {
            out.insert("managed".into(), json!(true));
            out.insert(
                "kid".into(),
                json!(format!(
                    "{}/keys/{}",
                    self.base,
                    v["kid"].as_str().unwrap_or_default()
                )),
            );
        }
        Value::Object(out)
    }

    fn secret_item(&self, name: &str, v: &Value, versioned: bool) -> Value {
        let mut out = self.secret(name, v, false);
        if !versioned {
            out["id"] = json!(format!("{}/secrets/{name}", self.base));
        }
        out
    }

    fn key(&self, name: &str, v: &Value) -> Value {
        let mut jwk = v["key"].clone();
        jwk["kid"] = json!(format!(
            "{}/keys/{name}/{}",
            self.base,
            v["version"].as_str().unwrap_or_default()
        ));
        let mut out = json!({"key": jwk, "attributes": v["attributes"]});
        for k in ["tags", "managed"] {
            if !v[k].is_null() {
                out[k] = v[k].clone();
            }
        }
        out
    }

    fn key_item(&self, name: &str, v: &Value, versioned: bool) -> Value {
        let kid = if versioned {
            format!(
                "{}/keys/{name}/{}",
                self.base,
                v["version"].as_str().unwrap_or_default()
            )
        } else {
            format!("{}/keys/{name}", self.base)
        };
        let mut out = json!({"kid": kid, "attributes": v["attributes"]});
        for k in ["tags", "managed"] {
            if !v[k].is_null() {
                out[k] = v[k].clone();
            }
        }
        out
    }

    fn render(&self, kind: Kind, name: &str, v: &Value, with_value: bool) -> Value {
        match kind.ty {
            SECRET => self.secret(name, v, with_value),
            _ => self.key(name, v),
        }
    }

    fn item(&self, kind: Kind, name: &str, v: &Value, versioned: bool) -> Value {
        match kind.ty {
            SECRET => self.secret_item(name, v, versioned),
            _ => self.key_item(name, v, versioned),
        }
    }

    fn with_deletion(&self, kind: Kind, name: &str, mut out: Value, deleted: &Value) -> Value {
        out["recoveryId"] = json!(format!("{}/{}/{name}", self.base, kind.deleted_path));
        out["deletedDate"] = deleted["deletedDate"].clone();
        out["scheduledPurgeDate"] = deleted["scheduledPurgeDate"].clone();
        out
    }
}

impl KeyVaultData {
    /// A certificate's key and secret change through the certificate only.
    fn refuse_managed(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        vault: &str,
    ) -> Result<(), CloudError> {
        let changes = [
            "Set", "Create", "Import", "Rotate", "Update", "Delete", "Recover", "Purge",
        ];
        if !changes.iter().any(|c| op.starts_with(c)) || op.ends_with("RotationPolicy") {
            return Ok(());
        }
        let (kind, param) = if op.contains("Secret") {
            (SECRETS, "secret-name")
        } else {
            (KEYS, "key-name")
        };
        let managed = input
            .param(param)
            .and_then(|n| self.record(ctx, vault, kind, n))
            .is_some_and(|r| r.body["managed"] == true);
        if managed {
            return Err(CloudError::new(
                mcle_sdk::error::ErrorKind::AccessDenied,
                "Operation is not allowed: the object is managed by a certificate.",
            )
            .with_code("Forbidden"));
        }
        Ok(())
    }

    /// What a restore answers with.
    fn restored(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: Kind,
        name: &str,
        view: &View,
    ) -> Result<Value, CloudError> {
        let r = self.live(ctx, vault, kind, name)?;
        Ok(match kind.path {
            "secrets" => {
                let input = OpInput {
                    method: "GET".into(),
                    path: String::new(),
                    query: Vec::new(),
                    path_params: vec![("secret-name".into(), name.into())],
                    headers: Vec::new(),
                    body: Value::Null,
                    raw: Default::default(),
                };
                let mut out = self.secret_op(ctx, "GetSecret", &input, vault, view)?;
                if let Some(o) = out.as_object_mut() {
                    o.remove("value");
                }
                out
            }
            "keys" => view.key(name, Self::version(&r, None).unwrap_or(&Value::Null)),
            _ => {
                let v = Self::version(&r, None).cloned().unwrap_or_default();
                Self::bundle(view, name, &r, &v)
            }
        })
    }

    /// The vault's certificate contacts: one record per vault, absent until set.
    fn contacts(
        &self,
        ctx: &RequestContext,
        op: &str,
        vault: &str,
        base: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.engine();
        let sb = &ctx.sandbox;
        let id = format!("vault:{}/certificates/contacts", vault.to_ascii_lowercase());
        let current = engine.get(sb, CONTACTS, &id);
        let render = |contacts: &Value| {
            OpOutput::json(
                json!({"id": format!("{base}/certificates/contacts"), "contacts": contacts}),
            )
        };
        let missing = || CloudError::not_found("Contacts not found").with_code("ContactsNotFound");
        match op {
            "GetCertificateContacts" => current
                .map(|r| render(&r.body["contacts"]))
                .ok_or_else(missing),
            "DeleteCertificateContacts" => {
                let r = current.ok_or_else(missing)?;
                engine.delete(sb, CONTACTS, &id);
                Ok(render(&r.body["contacts"]))
            }
            _ => {
                let contacts = if body["contacts"].is_array() {
                    body["contacts"].clone()
                } else {
                    json!([])
                };
                let new = json!({"contacts": contacts});
                match current {
                    Some(r) => {
                        engine.replace(sb, r, new)?;
                    }
                    None => {
                        let t = CrudTarget {
                            id: id.clone(),
                            name: "contacts".into(),
                            parent: format!("vault:{}/certificates/", vault.to_ascii_lowercase()),
                        };
                        engine.create(sb, CONTACTS, &t, new)?;
                    }
                }
                Ok(render(&contacts))
            }
        }
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let host = input
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("host"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("vault.vault.azure.net");
        let vault = host.split('.').next().unwrap_or_default().to_string();
        let base = format!("https://{host}");
        let view = View { base: &base };
        if op.ends_with("CertificateContacts") {
            return self.contacts(ctx, op, &vault, &base, &input.body);
        }
        if op.starts_with("Backup") || op.starts_with("Restore") {
            return self
                .backup_op(ctx, op, input, &vault, &view)
                .map(OpOutput::json);
        }
        if op.contains("Certificate") {
            return self.certificate_op(ctx, op, input, &vault, &view);
        }
        self.refuse_managed(ctx, op, input, &vault)?;
        if op.contains("Secret") {
            return Ok(match self.secret_op(ctx, op, input, &vault, &view)? {
                Value::Null => OpOutput::empty(204),
                v => OpOutput::json(v),
            });
        }
        let kind = KEYS;
        let name = input
            .param(if kind.ty == SECRET {
                "secret-name"
            } else {
                "key-name"
            })
            .unwrap_or_default()
            .to_string();
        let wanted = input.param(if kind.ty == SECRET {
            "secret-version"
        } else {
            "key-version"
        });
        let engine = self.engine();
        let sb = &ctx.sandbox;
        let b = &input.body;
        let new_version = || self.host.ids.hex(32);
        let out = match op {
            "SetSecret" => {
                let mut v = json!({
                    "version": new_version(),
                    "value": b["value"],
                    "attributes": self.attributes(&b["attributes"], None),
                });
                for k in ["contentType", "tags"] {
                    if !b[k].is_null() {
                        v[k] = b[k].clone();
                    }
                }
                self.add_version(ctx, &vault, kind, &name, v.clone())?;
                view.secret(&name, &v, true)
            }
            "CreateKey" | "ImportKey" | "RotateKey" => {
                let version = new_version();
                let material = Self::material(&vault, &name, &version);
                let (kty, spec, imported) = match op {
                    "CreateKey" => {
                        let kty = b["kty"].as_str().unwrap_or("RSA");
                        (
                            kty.to_string(),
                            keys::spec(kty, b["key_size"].as_u64(), b["crv"].as_str())?,
                            None,
                        )
                    }
                    "ImportKey" => {
                        let jwk = &b["key"];
                        let (spec, der) = keys::import_material(jwk)?;
                        let mut kty = jwk["kty"]
                            .as_str()
                            .unwrap_or("RSA")
                            .trim_end_matches("-HSM")
                            .to_string();
                        if b["Hsm"] == json!(true) {
                            kty.push_str("-HSM");
                        }
                        (kty, spec, Some(der))
                    }
                    _ => {
                        let r = self.live(ctx, &vault, kind, &name)?;
                        let last = Self::version(&r, None)
                            .ok_or_else(|| Self::not_found(kind, &name, &vault))?;
                        let kty = last["key"]["kty"].as_str().unwrap_or("RSA").to_string();
                        (kty, keys::spec_of(&last["key"])?, None)
                    }
                };
                self.keys
                    .create(sb, &material, spec, imported)
                    .map_err(keys::engine_error)?;
                let mut jwk = self
                    .keys
                    .public_key(sb, &material, None)
                    .map_err(keys::engine_error)?
                    .jwk;
                jwk["kty"] = json!(kty);
                let ops = if op == "ImportKey" {
                    &b["key"]["key_ops"]
                } else {
                    &b["key_ops"]
                };
                jwk["key_ops"] = if ops.is_array() {
                    ops.clone()
                } else {
                    keys::default_ops(&kty)
                };
                let mut v = json!({
                    "version": version,
                    "key": jwk,
                    "attributes": self.attributes(&b["attributes"], None),
                });
                if !b["tags"].is_null() {
                    v["tags"] = b["tags"].clone();
                }
                if let Err(e) = self.add_version(ctx, &vault, kind, &name, v.clone()) {
                    self.keys.delete(sb, &material);
                    return Err(e);
                }
                view.key(&name, &v)
            }
            "encrypt" | "decrypt" | "sign" | "verify" | "wrapKey" | "unwrapKey" => {
                let r = self.live(ctx, &vault, kind, &name)?;
                let v = Self::version(&r, wanted)
                    .ok_or_else(|| Self::not_found(kind, &name, &vault))?;
                let version = v["version"].as_str().unwrap_or_default();
                let kid = format!("{base}/keys/{name}/{version}");
                keys::operate(
                    &self.keys,
                    sb,
                    op,
                    &Self::material_of(&vault, &name, v),
                    v,
                    &kid,
                    b,
                )?
            }
            "GetRandomBytes" => {
                let count = b["count"].as_u64().unwrap_or(0);
                if !(1..=128).contains(&count) {
                    return Err(CloudError::invalid("The count must be between 1 and 128.")
                        .with_code("BadParameter"));
                }
                let bytes = self
                    .keys
                    .random(count as usize)
                    .map_err(keys::engine_error)?;
                json!({"value": keys::b64(&bytes)})
            }
            "GetSecret" | "GetKey" | "GetCurrentSecret" | "GetCurrentKey" => {
                let r = self.live(ctx, &vault, kind, &name)?;
                let v = Self::version(&r, wanted)
                    .ok_or_else(|| Self::not_found(kind, &name, &vault))?;
                view.render(kind, &name, v, true)
            }
            "UpdateSecret" | "UpdateKey" | "UpdateCurrentSecret" | "UpdateCurrentKey" => {
                let r = self.live(ctx, &vault, kind, &name)?;
                let mut body = r.body.clone();
                let versions = body["versions"]
                    .as_array_mut()
                    .ok_or_else(|| CloudError::internal("corrupt record"))?;
                let i = match wanted.filter(|w| !w.is_empty()) {
                    None => versions.len().checked_sub(1),
                    Some(w) => versions.iter().position(|v| {
                        v["version"]
                            .as_str()
                            .is_some_and(|x| x.eq_ignore_ascii_case(w))
                    }),
                }
                .ok_or_else(|| Self::not_found(kind, &name, &vault))?;
                let v = &mut versions[i];
                v["attributes"] = self.attributes(&b["attributes"], Some(&v["attributes"]));
                for k in ["contentType", "tags"] {
                    if !b[k].is_null() {
                        v[k] = b[k].clone();
                    }
                }
                if b["key_ops"].is_array() {
                    v["key"]["key_ops"] = b["key_ops"].clone();
                }
                let v = v.clone();
                engine.replace(sb, r, body)?;
                view.render(kind, &name, &v, false)
            }
            "GetSecrets" | "GetKeys" => {
                let value: Vec<Value> = engine
                    .list(
                        sb,
                        kind.ty,
                        &format!("vault:{}/{}/", vault.to_ascii_lowercase(), kind.path),
                    )
                    .iter()
                    .filter(|r| r.body["deleted"].is_null())
                    .filter_map(|r| {
                        Some(view.item(
                            kind,
                            r.body["name"].as_str()?,
                            Self::version(r, None)?,
                            false,
                        ))
                    })
                    .collect();
                json!({"value": value, "nextLink": null})
            }
            "GetSecretVersions" | "GetKeyVersions" => {
                let r = self.live(ctx, &vault, kind, &name)?;
                let value: Vec<Value> = r.body["versions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| view.item(kind, &name, v, true))
                    .collect();
                json!({"value": value, "nextLink": null})
            }
            "DeleteSecret" | "DeleteKey" => {
                let r = self.live(ctx, &vault, kind, &name)?;
                let now = self.now();
                let deleted = json!({"deletedDate": now, "scheduledPurgeDate": now + RETENTION_DAYS * 86_400});
                let mut body = r.body.clone();
                body["deleted"] = deleted.clone();
                let r = engine.replace(sb, r, body)?;
                let v = Self::version(&r, None).cloned().unwrap_or_default();
                view.with_deletion(kind, &name, view.render(kind, &name, &v, false), &deleted)
            }
            "GetDeletedSecret" | "GetDeletedKey" => {
                let r = self.deleted(ctx, &vault, kind, &name)?;
                let v = Self::version(&r, None).cloned().unwrap_or_default();
                view.with_deletion(
                    kind,
                    &name,
                    view.render(kind, &name, &v, false),
                    &r.body["deleted"],
                )
            }
            "GetDeletedSecrets" | "GetDeletedKeys" => {
                let value: Vec<Value> = engine
                    .list(
                        sb,
                        kind.ty,
                        &format!("vault:{}/{}/", vault.to_ascii_lowercase(), kind.path),
                    )
                    .iter()
                    .filter(|r| !r.body["deleted"].is_null())
                    .filter_map(|r| {
                        let n = r.body["name"].as_str()?;
                        let item = view.item(kind, n, Self::version(r, None)?, false);
                        Some(view.with_deletion(kind, n, item, &r.body["deleted"]))
                    })
                    .collect();
                json!({"value": value, "nextLink": null})
            }
            "PurgeDeletedSecret" | "PurgeDeletedKey" => {
                let r = self.deleted(ctx, &vault, kind, &name)?;
                if kind.ty == KEY {
                    self.purge_key(ctx, &vault, &name, &r);
                } else {
                    engine.delete(sb, kind.ty, &r.id);
                }
                return Ok(OpOutput::empty(204));
            }
            "RecoverDeletedSecret" | "RecoverDeletedKey" => {
                let r = self.deleted(ctx, &vault, kind, &name)?;
                let mut body = r.body.clone();
                body.as_object_mut().map(|o| o.remove("deleted"));
                let r = engine.replace(sb, r, body)?;
                let v = Self::version(&r, None).cloned().unwrap_or_default();
                view.render(kind, &name, &v, false)
            }
            "GetKeyRotationPolicy" => {
                let r = self.live(ctx, &vault, kind, &name)?;
                let mut policy = r.body["rotationPolicy"].clone();
                if policy.is_null() {
                    let created = r.body["versions"][0]["attributes"]["created"].clone();
                    policy = json!({
                        "lifetimeActions": [{"trigger": {"timeBeforeExpiry": "P30D"}, "action": {"type": "Notify"}}],
                        "attributes": {"created": created, "updated": created},
                    });
                }
                policy["id"] = json!(format!("{base}/keys/{name}/rotationpolicy"));
                policy
            }
            "UpdateKeyRotationPolicy" => {
                let r = self.live(ctx, &vault, kind, &name)?;
                let now = self.now();
                let created = r.body["rotationPolicy"]["attributes"]["created"]
                    .as_i64()
                    .unwrap_or(now);
                let mut policy = json!({
                    "lifetimeActions": if b["lifetimeActions"].is_array() { b["lifetimeActions"].clone() } else { json!([]) },
                    "attributes": {"created": created, "updated": now},
                });
                if let Some(exp) = b["attributes"]["expiryTime"].as_str() {
                    policy["attributes"]["expiryTime"] = json!(exp);
                }
                let mut body = r.body.clone();
                body["rotationPolicy"] = policy.clone();
                engine.replace(sb, r, body)?;
                policy["id"] = json!(format!("{base}/keys/{name}/rotationpolicy"));
                policy
            }
            _ => return Err(CloudError::not_implemented("keyvaultdata", op)),
        };
        Ok(OpOutput::json(out))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
// Making a key can take a while: waiting for this one leaves the worker free.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[async_trait::async_trait]
impl ServiceFacade for KeyVaultData {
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
        let _turn = TURN.lock().await;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        // Key Vault clients first send a request without a token and authenticate against
        // the challenge in the 401 (the SDKs' ChallengeAuthPolicy).
        if input.header("authorization").is_none() {
            return Ok(OpOutput::json_status(
                401,
                json!({"error": {"code": "Unauthorized", "message": "AKV10000: Request is missing a Bearer or PoP token."}}),
            )
            .with_header(
                "WWW-Authenticate",
                format!(
                    "Bearer authorization=\"https://login.microsoftonline.com/{}\", resource=\"https://vault.azure.net\"",
                    mcle_cloud_azure::DEFAULT_TENANT
                ),
            ));
        }
        if meta.name == "VaultEndpoint" {
            return Err(CloudError::not_found("Not found.").with_code("NotFound"));
        }
        self.handle(ctx, meta.name, &input)
    }
}
