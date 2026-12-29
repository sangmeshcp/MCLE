#![forbid(unsafe_code)]

mod crypto;
#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_engine_kms::{Hash, KmsEngine, Padding};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const VAULT: usize = 0;
const KEY: usize = 1;
const VERSION: usize = 2;

static KINDS: [Kind; 3] = [
    Kind::new("Vault", "Vaults", "vaultId", "vault", "ACTIVE"),
    Kind::new("Key", "Keys", "keyId", "key", "ENABLED"),
    Kind::new(
        "KeyVersion",
        "KeyVersions",
        "keyVersionId",
        "keyversion",
        "ENABLED",
    ),
];

/// Days a scheduled deletion waits when the request names no time.
const DELETION_DAYS: i64 = 30;

/// Key Management: vaults and the master encryption keys in them. Each key's material is a
/// kms engine key (`oci/<key OCID>`) whose versions carry their key version OCIDs.
pub struct Kms {
    ocids: Ocids,
    keys: KmsEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Kms {
        ocids: Ocids::new(host),
        keys: KmsEngine::new(host),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "Vault" => defaults(
            b,
            json!({"vaultType": "DEFAULT", "isPrimary": true, "isVaultReplicable": false, "replicaDetails": null, "externalKeyManagerMetadataSummary": null, "restoredFromVaultId": null, "timeOfDeletion": null}),
        ),
        "Key" => defaults(
            b,
            json!({"protectionMode": "HSM", "isPrimary": true, "isAutoRotationEnabled": false, "autoKeyRotationDetails": null, "replicaDetails": null, "externalKeyReferenceDetails": null, "restoredFromKeyId": null, "timeOfDeletion": null}),
        ),
        _ => {}
    }
    Ok(())
}

impl Kms {
    /// The vault whose management or crypto endpoint the request was sent to. Keys live on
    /// their vault's own endpoint, so the host is what names the vault.
    fn vault_of(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let host = input
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("host"))
            .map(|(_, v)| v.split(':').next().unwrap_or_default().to_string())
            .unwrap_or_default();
        let slug = host.split('-').next().unwrap_or_default();
        self.ocids
            .all(ctx, &KINDS[VAULT], None)
            .into_iter()
            .find(|v| v["x-mcle-slug"] == slug)
            .ok_or_else(|| ocid::not_found("Vault", &host))
    }

    fn create_vault(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let id = self.ocids.new_ocid(ctx, KINDS[VAULT].ocid);
        let hex = id.rsplit('.').next().unwrap_or_default();
        let slug = format!("a{}", &hex[..12]);
        let region = Ocids::region(ctx);
        let host = |kind: &str| format!("https://{slug}-{kind}.kms.{region}.oraclecloud.com");
        defaults(
            &mut b,
            json!({
                "id": id,
                "managementEndpoint": host("management"),
                "cryptoEndpoint": host("crypto"),
                "x-mcle-slug": slug,
            }),
        );
        fill(&KINDS[VAULT], &mut b)?;
        self.ocids.create(ctx, &KINDS[VAULT], b).map(show)
    }

    fn create_key(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let vault = self.vault_of(ctx, input)?;
        if vault["lifecycleState"] != "ACTIVE" {
            return Err(ocid::conflict("The vault is not active"));
        }
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let shape = b.get("keyShape").cloned().unwrap_or_default();
        let spec = crypto::spec(&shape)?;
        let imported = match b.remove("wrappedImportKey") {
            None => None,
            Some(w) => Some(self.unwrap(ctx, &vault, &w)?),
        };
        let id = self.ocids.new_ocid(ctx, KINDS[KEY].ocid);
        let sb = &ctx.sandbox;
        let first = self
            .keys
            .create(sb, &material(&id), spec, imported.clone())
            .map_err(|e| crypto::engine_error(e, "key"))?;
        b.insert("id".into(), json!(id));
        b.insert("vaultId".into(), vault["id"].clone());
        fill(&KINDS[KEY], &mut b)?;
        let origin = if imported.is_some() {
            "EXTERNAL"
        } else {
            "INTERNAL"
        };
        let version = self.new_version(ctx, &Value::Object(b.clone()), &first.id, origin)?;
        b.insert("currentKeyVersion".into(), version["id"].clone());
        self.ocids.create(ctx, &KINDS[KEY], b).map(ocid::one)
    }

    fn new_version(
        &self,
        ctx: &RequestContext,
        key: &Value,
        engine_id: &str,
        origin: &str,
    ) -> Result<Value, CloudError> {
        let key_id = key["id"].as_str().unwrap_or_default();
        let mat = material(key_id);
        let sb = &ctx.sandbox;
        let mut v = Map::new();
        let id = self.ocids.new_ocid(ctx, KINDS[VERSION].ocid);
        v.insert("id".into(), json!(id));
        v.insert("keyId".into(), key["id"].clone());
        v.insert("vaultId".into(), key["vaultId"].clone());
        v.insert("compartmentId".into(), key["compartmentId"].clone());
        v.insert("origin".into(), json!(origin));
        v.insert("isPrimary".into(), json!(true));
        let public = self.keys.public_key(sb, &mat, Some(engine_id)).ok();
        v.insert("publicKey".into(), json!(public.map(|p| p.pem())));
        self.keys
            .set_meta(sb, &mat, engine_id, json!({"ocid": id}))
            .map_err(|e| crypto::engine_error(e, "key"))?;
        self.ocids.create(ctx, &KINDS[VERSION], v)
    }

    /// The vault's RSA wrapping key, created on first use.
    fn wrapping_key(&self, ctx: &RequestContext, vault: &Value) -> Result<Value, CloudError> {
        let vault_id = vault["id"].as_str().unwrap_or_default();
        let name = format!("oci/wrap/{vault_id}");
        let sb = &ctx.sandbox;
        if self.keys.get(sb, &name).is_none() {
            let created = self
                .keys
                .create(sb, &name, mcle_engine_kms::KeySpec::Rsa(4096), None);
            if let Err(e) = created {
                if e != mcle_engine_kms::KmsError::KeyExists {
                    return Err(crypto::engine_error(e, "wrapping key"));
                }
            }
        }
        let k = self
            .keys
            .get(sb, &name)
            .ok_or_else(|| CloudError::internal("wrapping key"))?;
        let pem = self
            .keys
            .public_key(sb, &name, None)
            .map_err(|e| crypto::engine_error(e, "wrapping key"))?
            .pem();
        let hex = vault_id.rsplit('.').next().unwrap_or_default();
        Ok(json!({
            "id": format!("ocid1.key.oc1.{}.wrap{hex}", Ocids::region(ctx)),
            "compartmentId": vault["compartmentId"],
            "vaultId": vault_id,
            "lifecycleState": "ENABLED",
            "publicKey": pem,
            "timeCreated": mcle_cloud_oci::ts(k.versions.first().map_or(time::OffsetDateTime::UNIX_EPOCH, |v| v.created)),
        }))
    }

    /// Key material from a `WrappedImportKey`, unwrapped with the vault's wrapping key.
    fn unwrap(
        &self,
        ctx: &RequestContext,
        vault: &Value,
        wrapped: &Value,
    ) -> Result<Vec<u8>, CloudError> {
        if wrapped["wrappingAlgorithm"].as_str() != Some("RSA_OAEP_SHA256") {
            return Err(ocid::invalid(
                "Only the RSA_OAEP_SHA256 wrapping algorithm is supported by this emulator.",
            ));
        }
        self.wrapping_key(ctx, vault)?;
        let data = base64::engine::general_purpose::STANDARD
            .decode(wrapped["keyMaterial"].as_str().unwrap_or_default())
            .map_err(|_| ocid::invalid("keyMaterial must be base64-encoded."))?;
        let name = format!("oci/wrap/{}", vault["id"].as_str().unwrap_or_default());
        self.keys
            .rsa_decrypt(
                &ctx.sandbox,
                &name,
                None,
                Padding::Oaep(Hash::Sha256),
                &data,
            )
            .map_err(|_| {
                ocid::invalid(
                    "The key material could not be unwrapped with the vault's wrapping key.",
                )
            })
    }

    fn add_version(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        imported: bool,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("keyId").unwrap_or_default();
        let key = self.ocids.get(ctx, &KINDS[KEY], id)?;
        let raw = if imported {
            let vault = self.ocids.get(
                ctx,
                &KINDS[VAULT],
                key["vaultId"].as_str().unwrap_or_default(),
            )?;
            Some(self.unwrap(ctx, &vault, &input.body["wrappedImportKey"])?)
        } else {
            None
        };
        let created = self
            .keys
            .add_version(&ctx.sandbox, &material(id), raw, true)
            .map_err(|e| crypto::engine_error(e, "key"))?;
        let origin = if imported { "EXTERNAL" } else { "INTERNAL" };
        let version = self.new_version(ctx, &key, &created.id, origin)?;
        self.ocids.update(
            ctx,
            &KINDS[KEY],
            id,
            &json!({"currentKeyVersion": version["id"]}),
        )?;
        Ok(ocid::one(version))
    }

    fn version_deletion(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        schedule: bool,
    ) -> Result<OpOutput, CloudError> {
        let key_id = input.param("keyId").unwrap_or_default();
        let id = input.param("keyVersionId").unwrap_or_default();
        let key = self.ocids.get(ctx, &KINDS[KEY], key_id)?;
        let rec = self
            .ocids
            .record(ctx, &KINDS[VERSION], id)
            .ok_or_else(|| ocid::not_found("KeyVersion", id))?;
        let mat = material(key_id);
        let sb = &ctx.sandbox;
        let engine_id = crypto::engine_version(&self.keys, sb, &mat, Some(id))?.unwrap_or_default();
        let mut body = rec.body.clone();
        if schedule {
            if key["currentKeyVersion"] == json!(id) {
                return Err(ocid::conflict("The current key version cannot be deleted."));
            }
            let at = match input.body["timeOfDeletion"].as_str() {
                Some(t) => {
                    time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)
                        .map_err(|_| ocid::invalid("timeOfDeletion is not a valid time."))?
                }
                None => {
                    time::OffsetDateTime::parse(
                        &self.ocids.now(),
                        &time::format_description::well_known::Rfc3339,
                    )
                    .map_err(|_| CloudError::internal("clock"))?
                        + time::Duration::days(DELETION_DAYS)
                }
            };
            self.keys
                .schedule_destroy(sb, &mat, &engine_id, Some(at))
                .map_err(|e| crypto::engine_error(e, "key version"))?;
            body["lifecycleState"] = json!("PENDING_DELETION");
            body["timeOfDeletion"] = json!(mcle_cloud_oci::ts(at));
        } else {
            self.keys
                .cancel_destroy(sb, &mat, &engine_id)
                .and_then(|_| self.keys.set_enabled(sb, &mat, &engine_id, true))
                .map_err(|e| crypto::engine_error(e, "key version"))?;
            body["lifecycleState"] = json!("ENABLED");
            body["timeOfDeletion"] = Value::Null;
        }
        self.ocids.put(ctx, rec, body).map(ocid::one)
    }

    fn crypto(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let key_id = input.body["keyId"]
            .as_str()
            .ok_or_else(|| ocid::invalid("keyId is required."))?;
        let key = self.ocids.get(ctx, &KINDS[KEY], key_id)?;
        if key["lifecycleState"] != "ENABLED" {
            return Err(ocid::conflict(format!(
                "The key {key_id} is in state {}.",
                key["lifecycleState"].as_str().unwrap_or_default()
            )));
        }
        crypto::operate(&self.keys, &ctx.sandbox, op, &material(key_id), &input.body)
            .map(OpOutput::json)
    }

    /// Sets the state of a vault or key, with the deletion time a schedule asks for.
    fn set_state(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        k: usize,
        state: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param(KINDS[k].param).unwrap_or_default();
        let mut patch = json!({"lifecycleState": state, "timeOfDeletion": null});
        if state == "PENDING_DELETION" {
            let when = input.body["timeOfDeletion"].as_str().map_or_else(
                || {
                    let t = self.ocids.now();
                    let days = time::Duration::days(DELETION_DAYS);
                    time::OffsetDateTime::parse(&t, &time::format_description::well_known::Rfc3339)
                        .map(|d| mcle_cloud_oci::ts(d + days))
                        .unwrap_or(t)
                },
                str::to_string,
            );
            patch["timeOfDeletion"] = json!(when);
        }
        let cur = self.ocids.get(ctx, &KINDS[k], id)?;
        let rec = self
            .ocids
            .record(ctx, &KINDS[k], id)
            .ok_or_else(|| ocid::not_found(KINDS[k].noun, id))?;
        let mut body = cur;
        for (f, v) in patch.as_object().into_iter().flatten() {
            body[f] = v.clone();
        }
        self.ocids.put(ctx, rec, body).map(show)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        match op {
            "CreateVault" => self.create_vault(ctx, input),
            "CreateKey" | "ImportKey" => self.create_key(ctx, input),
            "ImportKeyVersion" => self.add_version(ctx, input, true),
            "ScheduleKeyVersionDeletion" => self.version_deletion(ctx, input, true),
            "CancelKeyVersionDeletion" => self.version_deletion(ctx, input, false),
            "GetVaultUsage" => {
                let id = input.param("vaultId").unwrap_or_default();
                self.ocids.get(ctx, &KINDS[VAULT], id)?;
                let count = |kind: usize| {
                    let all = self.ocids.all(ctx, &KINDS[kind], None);
                    let of_vault = all.iter().filter(|v| v["vaultId"] == id);
                    let software = of_vault.clone().filter(|v| {
                        let key = v["keyId"].as_str().or(v["id"].as_str());
                        key.and_then(|k| self.ocids.record(ctx, &KINDS[KEY], k))
                            .is_some_and(|k| k.body["protectionMode"] == "SOFTWARE")
                    });
                    (software.count(), of_vault.count())
                };
                let (software_keys, keys) = count(KEY);
                let (software_versions, versions) = count(VERSION);
                Ok(OpOutput::json(json!({
                    "keyCount": keys - software_keys,
                    "keyVersionCount": versions - software_versions,
                    "softwareKeyCount": software_keys,
                    "softwareKeyVersionCount": software_versions,
                })))
            }
            "GetWrappingKey" => {
                let vault = self.vault_of(ctx, input)?;
                self.wrapping_key(ctx, &vault).map(OpOutput::json)
            }
            "Encrypt" | "Decrypt" | "GenerateDataEncryptionKey" | "Sign" | "Verify" => {
                self.crypto(ctx, op, input)
            }
            "ListKeys" => {
                let vault = self.vault_of(ctx, input)?;
                let keys = self.ocids.list(ctx, &KINDS[KEY], input);
                Ok(OpOutput::json(Value::Array(
                    keys.into_iter()
                        .filter(|k| k["vaultId"] == vault["id"])
                        .collect(),
                )))
            }
            "CreateKeyVersion" => self.add_version(ctx, input, false),
            "ScheduleVaultDeletion" => self.set_state(ctx, input, VAULT, "PENDING_DELETION"),
            "CancelVaultDeletion" => self.set_state(ctx, input, VAULT, "ACTIVE"),
            "ScheduleKeyDeletion" => self.set_state(ctx, input, KEY, "PENDING_DELETION"),
            "CancelKeyDeletion" | "EnableKey" => self.set_state(ctx, input, KEY, "ENABLED"),
            "DisableKey" => self.set_state(ctx, input, KEY, "DISABLED"),
            "GetVault" | "UpdateVault" | "ListVaults" => self
                .ocids
                .serve(ctx, &KINDS, op, input, &fill)
                .unwrap_or_else(|| Err(CloudError::not_implemented("kms", op)))
                .map(hide_slug),
            _ => self
                .ocids
                .serve(ctx, &KINDS, op, input, &fill)
                .unwrap_or_else(|| Err(CloudError::not_implemented("kms", op))),
        }
    }
}

fn material(key_id: &str) -> String {
    format!("oci/{key_id}")
}

/// A vault without the endpoint slug MCLE keeps on its record.
fn show(v: Value) -> OpOutput {
    hide_slug(ocid::one(v))
}

fn hide_slug(mut out: OpOutput) -> OpOutput {
    let strip = |v: &mut Value| {
        if let Some(m) = v.as_object_mut() {
            m.remove("x-mcle-slug");
        }
    };
    if let mcle_sdk::Body::Json(body) = &mut out.body {
        match body {
            Value::Array(items) => items.iter_mut().for_each(strip),
            v => strip(v),
        }
    }
    out
}

// One change at a time: a handler reads records, changes them and writes them back.
// Making a key can take a while: waiting for this one leaves the worker free.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[async_trait::async_trait]
impl ServiceFacade for Kms {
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
        self.handle(ctx, meta.name, &input)
    }
}
