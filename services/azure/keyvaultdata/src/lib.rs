#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod secrets;

use base64::Engine as _;
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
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
const RETENTION_DAYS: i64 = 90;

/// Key Vault secrets and keys, addressed by the vault's host (`<vault>.vault.azure.net`).
/// Each object keeps its versions; deleting one keeps it recoverable until it is purged.
/// Secret versions are the secrets engine's. Keys are real RSA or EC key pairs; only their
/// public half is ever returned.
pub struct KeyVaultData {
    generic: GenericCrudFacade,
    versions: SecretsEngine,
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

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn strip_zeros(b: &[u8]) -> &[u8] {
    let i = b.iter().position(|x| *x != 0).unwrap_or(b.len());
    &b[i..]
}

/// The public half of a new key, as a JSON Web Key (without `kid`).
fn generate(kty: &str, size: Option<u64>, crv: Option<&str>) -> Result<Value, CloudError> {
    match kty {
        "RSA" | "RSA-HSM" => {
            use rsa::traits::PublicKeyParts;
            let bits = size.unwrap_or(2048);
            if ![2048, 3072, 4096].contains(&bits) {
                return Err(CloudError::invalid(format!("Invalid key size {bits}."))
                    .with_code("BadParameter"));
            }
            let key = rsa::PrivateKey::new(&mut SystemRng, bits as usize)
                .map_err(|e| CloudError::internal(e.to_string()))?;
            Ok(json!({
                "kty": kty,
                "n": b64(strip_zeros(&key.n().to_be_bytes())),
                "e": b64(strip_zeros(&key.e().to_be_bytes())),
            }))
        }
        "EC" | "EC-HSM" => {
            use ring::signature::{
                EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING,
                ECDSA_P384_SHA384_FIXED_SIGNING,
            };
            let crv = crv.unwrap_or("P-256");
            let (alg, len) = match crv {
                "P-256" => (&ECDSA_P256_SHA256_FIXED_SIGNING, 32),
                "P-384" => (&ECDSA_P384_SHA384_FIXED_SIGNING, 48),
                other => {
                    return Err(CloudError::invalid(format!(
                        "The curve '{other}' is not supported by this emulator."
                    ))
                    .with_code("BadParameter"))
                }
            };
            let rng = ring::rand::SystemRandom::new();
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng)
                .map_err(|_| CloudError::internal("EC key generation failed"))?;
            let pair = EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng)
                .map_err(|_| CloudError::internal("EC key generation failed"))?;
            let point = pair.public_key().as_ref();
            Ok(json!({
                "kty": kty,
                "crv": crv,
                "x": b64(&point[1..1 + len]),
                "y": b64(&point[1 + len..]),
            }))
        }
        other => Err(
            CloudError::invalid(format!("The key type '{other}' is not supported."))
                .with_code("BadParameter"),
        ),
    }
}

/// The system RNG (through `ring`) for RSA key generation.
struct SystemRng;

#[derive(Debug)]
struct RngFailed;

impl std::fmt::Display for RngFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("system RNG failed")
    }
}

impl std::error::Error for RngFailed {}

impl rsa::rand_core::TryRng for SystemRng {
    type Error = RngFailed;
    fn try_next_u32(&mut self) -> Result<u32, RngFailed> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn try_next_u64(&mut self) -> Result<u64, RngFailed> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), RngFailed> {
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), dst).map_err(|_| RngFailed)
    }
}

impl rsa::rand_core::TryCryptoRng for SystemRng {}

fn default_ops(kty: &str) -> Value {
    if kty.starts_with("EC") {
        json!(["sign", "verify"])
    } else {
        json!([
            "encrypt",
            "decrypt",
            "sign",
            "verify",
            "wrapKey",
            "unwrapKey"
        ])
    }
}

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
        if !v["tags"].is_null() {
            out["tags"] = v["tags"].clone();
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
        if !v["tags"].is_null() {
            out["tags"] = v["tags"].clone();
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

    async fn handle(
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
            "CreateKey" => {
                let kty = b["kty"].as_str().unwrap_or("RSA");
                let mut jwk = generate(kty, b["key_size"].as_u64(), b["crv"].as_str())?;
                jwk["key_ops"] = if b["key_ops"].is_array() {
                    b["key_ops"].clone()
                } else {
                    default_ops(kty)
                };
                let mut v = json!({
                    "version": new_version(),
                    "key": jwk,
                    "attributes": self.attributes(&b["attributes"], None),
                });
                if !b["tags"].is_null() {
                    v["tags"] = b["tags"].clone();
                }
                self.add_version(ctx, &vault, kind, &name, v.clone())?;
                view.key(&name, &v)
            }
            "GetSecret" | "GetKey" | "GetCurrentSecret" | "GetCurrentKey" => {
                let r = self.live(ctx, &vault, kind, &name)?;
                let v = Self::version(&r, wanted)
                    .ok_or_else(|| Self::not_found(kind, &name, &vault))?;
                view.render(kind, &name, v, true)
            }
            "UpdateSecret" | "UpdateKey" => {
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
                engine.delete(sb, kind.ty, &r.id);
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
        self.handle(ctx, meta.name, &input).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_public_keys() {
        let ec = generate("EC", None, Some("P-256")).unwrap();
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(ec["x"].as_str().unwrap())
                .unwrap()
                .len(),
            32
        );
        assert!(generate("EC", None, Some("P-521")).is_err());
        assert!(generate("oct", None, None).is_err());
    }
}
