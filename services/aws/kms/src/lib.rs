#![forbid(unsafe_code)]

mod crypto;
#[path = "../gen/mod.rs"]
pub mod gen;
mod grants;
mod multiregion;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_kms::{KeySpec, KmsEngine, KmsError, VersionState};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::{Duration, OffsetDateTime};

/// Key metadata and aliases are generic CRUD records; key material and every cryptographic
/// operation are the kms engine's, keyed by `aws/{record id}`.
pub struct Kms {
    generic: GenericCrudFacade,
    keys: KmsEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Kms {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        keys: KmsEngine::new(host),
        host: host.clone(),
    })
}

const KEY: &str = "key";
const ALIAS: &str = "alias";

pub(crate) fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

pub(crate) fn validation(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "ValidationException", msg)
}

fn not_found(msg: impl Into<String>) -> CloudError {
    CloudError::not_found(msg).with_code("NotFoundException")
}

fn invalid_state(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::Conflict, "KMSInvalidStateException", msg)
}

pub(crate) fn unsupported(msg: impl Into<String>) -> CloudError {
    err(
        ErrorKind::InvalidArgument,
        "UnsupportedOperationException",
        msg,
    )
}

pub(crate) fn invalid_usage(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidKeyUsageException", msg)
}

fn invalid_ciphertext() -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidCiphertextException", "")
}

pub(crate) fn engine_error(e: KmsError) -> CloudError {
    match e {
        KmsError::NoSuchKey | KmsError::NoSuchVersion => not_found("Key does not exist"),
        KmsError::KeyExists => err(ErrorKind::AlreadyExists, "AlreadyExistsException", ""),
        KmsError::NotEnabled(_) => invalid_state("The key material is not available"),
        KmsError::WrongKeyType => invalid_usage("The key does not support this operation"),
        KmsError::Unsupported(m) => unsupported(m),
        KmsError::InvalidCiphertext => invalid_ciphertext(),
        KmsError::InvalidInput(m) => validation(m),
        KmsError::Store(m) => CloudError::internal(m),
    }
}

pub(crate) fn epoch(t: OffsetDateTime) -> Value {
    json!(t.unix_timestamp_nanos() as f64 / 1e9)
}

pub(crate) fn blob(input: &OpInput, field: &str) -> Result<Vec<u8>, CloudError> {
    let s = input
        .body_str(field)
        .ok_or_else(|| validation(format!("{field} is required")))?;
    B64.decode(s)
        .map_err(|_| validation(format!("{field} is not valid base64")))
}

/// The encryption context as additional authenticated data: its pairs sorted by key.
pub(crate) fn context(input: &OpInput, field: &str) -> Vec<u8> {
    let Some(m) = input.body.get(field).and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut pairs: Vec<(&String, &Value)> = m.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    serde_json::to_vec(&pairs).unwrap_or_default()
}

impl Kms {
    fn scope(ctx: &RequestContext) -> (String, String) {
        match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        }
    }

    fn alias_target(&self, ctx: &RequestContext, name: &str) -> Option<String> {
        let (account, region) = Self::scope(ctx);
        self.generic
            .engine()
            .list(&ctx.sandbox, ALIAS, &format!("{account}/{region}"))
            .into_iter()
            .find(|r| r.body["AliasName"] == name)
            .and_then(|r| r.body["TargetKeyId"].as_str().map(str::to_string))
    }

    /// The bare key id that `KeyId` names: a key id, key ARN, alias name or alias ARN.
    fn key_id(&self, ctx: &RequestContext, key_id: &str) -> Option<String> {
        let tail = if key_id.starts_with("arn:") {
            key_id.splitn(6, ':').nth(5)?
        } else {
            key_id
        };
        if let Some(id) = tail.strip_prefix("key/") {
            return Some(id.to_string());
        }
        if tail.starts_with("alias/") {
            return self.alias_target(ctx, tail);
        }
        Some(tail.to_string())
    }

    /// The key's record, deleting the key first when its deletion date has passed.
    pub(crate) fn find(
        &self,
        ctx: &RequestContext,
        key_id: &str,
    ) -> Result<CrudRecord, CloudError> {
        let missing = || not_found(format!("Key '{key_id}' does not exist"));
        let id = self.key_id(ctx, key_id).ok_or_else(missing)?;
        let (account, region) = Self::scope(ctx);
        let load = || {
            self.generic
                .engine()
                .get(&ctx.sandbox, KEY, &format!("{account}/{region}/{id}"))
                .ok_or_else(missing)
        };
        let mut rec = load()?;
        if multiregion::is_multi_region(&rec) {
            // A replica elsewhere that is due changes what this Region sees.
            for other in self.regions(ctx, &rec).replicas {
                if let Some(other) = self.record_in(ctx, &rec, &other) {
                    if self.deletion_due(&other) {
                        self.reap(ctx, &other)?;
                    }
                }
            }
            rec = load()?;
        }
        if self.deletion_due(&rec) {
            self.reap(ctx, &rec)?;
            return Err(missing());
        }
        if self.is_replica(ctx, &rec) {
            // Rotation is the primary's.
            let primary = self.regions(ctx, &rec).primary;
            if let Some(primary) = self.record_in(ctx, &rec, &primary) {
                self.rotate_due(ctx, primary);
            }
            return Ok(rec);
        }
        Ok(self.rotate_due(ctx, rec))
    }

    fn arn(rec: &CrudRecord) -> String {
        rec.body["Arn"].as_str().unwrap_or_default().to_string()
    }

    pub(crate) fn save(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<CrudRecord, CloudError> {
        self.generic.engine().replace(&ctx.sandbox, rec, body)
    }

    /// The key, which must be enabled and have `usage`.
    pub(crate) fn usable(
        &self,
        ctx: &RequestContext,
        key_id: &str,
        usage: &str,
    ) -> Result<CrudRecord, CloudError> {
        let rec = self.find(ctx, key_id)?;
        let arn = Self::arn(&rec);
        match rec.body["KeyState"].as_str().unwrap_or_default() {
            "Enabled" => {}
            "Disabled" => {
                return Err(err(
                    ErrorKind::Conflict,
                    "DisabledException",
                    format!("{arn} is disabled."),
                ))
            }
            "PendingDeletion" => return Err(invalid_state(format!("{arn} is pending deletion."))),
            "PendingImport" => return Err(invalid_state(format!("{arn} is pending import."))),
            s => return Err(invalid_state(format!("{arn} is {s}."))),
        }
        if rec.body["KeyUsage"] != usage {
            return Err(invalid_usage(format!(
                "{arn} key usage is {} which is not valid for this operation.",
                rec.body["KeyUsage"].as_str().unwrap_or_default()
            )));
        }
        Ok(rec)
    }

    /// Applies automatic rotation that has come due.
    fn rotate_due(&self, ctx: &RequestContext, rec: CrudRecord) -> CrudRecord {
        let now = self.host.clock.now();
        let Some(next) = rec.body["NextRotationDate"].as_f64() else {
            return rec;
        };
        if rec.body["KeyRotationEnabled"] != true || next > now.unix_timestamp() as f64 {
            return rec;
        }
        let days = rec.body["RotationPeriodInDays"].as_i64().unwrap_or(365);
        if self.rotate(ctx, &rec, "AUTOMATIC").is_err() {
            return rec;
        }
        let mut body = rec.body.clone();
        body["NextRotationDate"] = epoch(now + Duration::days(days));
        self.save(ctx, rec.clone(), body).unwrap_or(rec)
    }

    fn rotate(&self, ctx: &RequestContext, rec: &CrudRecord, kind: &str) -> Result<(), CloudError> {
        let key = Self::engine_key(rec);
        let v = self
            .keys
            .add_version(&ctx.sandbox, &key, None, true)
            .map_err(engine_error)?;
        self.keys
            .set_meta(
                &ctx.sandbox,
                &key,
                &v.id,
                json!({"RotationType": kind, "RotationDate": epoch(v.created)}),
            )
            .map_err(engine_error)
    }

    /// Fills the fields a key's spec and usage decide, and creates its key material.
    fn create_key(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        rec: CrudRecord,
    ) -> Result<Value, CloudError> {
        let spec_name = input
            .body_str("KeySpec")
            .or(input.body_str("CustomerMasterKeySpec"))
            .unwrap_or("SYMMETRIC_DEFAULT");
        let spec = crypto::key_spec(spec_name)?;
        let usage = input.body_str("KeyUsage").unwrap_or(match spec {
            KeySpec::Hmac(_) => "GENERATE_VERIFY_MAC",
            KeySpec::EcP256 | KeySpec::EcP384 => "SIGN_VERIFY",
            _ => "ENCRYPT_DECRYPT",
        });
        let ok = matches!(
            (spec, usage),
            (KeySpec::Symmetric, "ENCRYPT_DECRYPT")
                | (KeySpec::Rsa(_), "ENCRYPT_DECRYPT" | "SIGN_VERIFY")
                | (KeySpec::EcP256 | KeySpec::EcP384, "SIGN_VERIFY")
                | (KeySpec::EcP256, "KEY_AGREEMENT")
                | (KeySpec::Hmac(_), "GENERATE_VERIFY_MAC")
        );
        if !ok {
            self.generic.engine().delete(&ctx.sandbox, KEY, &rec.id);
            return Err(validation(format!(
                "KeyUsage {usage} is not compatible with KeySpec {spec_name}"
            )));
        }
        let origin = input.body_str("Origin").unwrap_or("AWS_KMS");
        let rec = if input.body["MultiRegion"] == true {
            if origin != "AWS_KMS" {
                self.generic.engine().delete(&ctx.sandbox, KEY, &rec.id);
                return Err(unsupported(
                    "This emulator does not support multi-Region keys with imported material",
                ));
            }
            self.make_primary(ctx, rec)?
        } else {
            rec
        };
        let key = Self::engine_key(&rec);
        let made = match origin {
            "AWS_KMS" => self.keys.create(&ctx.sandbox, &key, spec, None).map(|_| ()),
            "EXTERNAL" if spec == KeySpec::Symmetric => {
                self.keys.create_empty(&ctx.sandbox, &key, spec)
            }
            _ => {
                self.generic.engine().delete(&ctx.sandbox, KEY, &rec.id);
                return Err(unsupported(format!(
                    "Origin {origin} is not supported for KeySpec {spec_name} by this emulator"
                )));
            }
        };
        if let Err(e) = made {
            self.generic.engine().delete(&ctx.sandbox, KEY, &rec.id);
            return Err(engine_error(e));
        }
        let mut body = rec.body.clone();
        if let Some(o) = body.as_object_mut() {
            for f in [
                "EncryptionAlgorithms",
                "SigningAlgorithms",
                "MacAlgorithms",
                "KeyAgreementAlgorithms",
            ] {
                o.remove(f);
            }
        }
        body["KeySpec"] = json!(spec_name);
        body["CustomerMasterKeySpec"] = json!(spec_name);
        body["KeyUsage"] = json!(usage);
        body["Origin"] = json!(origin);
        let (field, algs) = crypto::algorithms(spec, usage);
        body[field] = json!(algs);
        if origin == "EXTERNAL" {
            body["KeyState"] = json!("PendingImport");
            body["Enabled"] = json!(false);
        }
        let rec = self.save(ctx, rec, body)?;
        let mut metadata = rec.body.clone();
        if multiregion::is_multi_region(&rec) {
            metadata["MultiRegionConfiguration"] = self.configuration(ctx, &rec);
        }
        Ok(json!({"KeyMetadata": metadata}))
    }

    fn set_state(
        &self,
        ctx: &RequestContext,
        key_id: &str,
        enable: bool,
    ) -> Result<Value, CloudError> {
        let rec = self.find(ctx, key_id)?;
        let state = rec.body["KeyState"].as_str().unwrap_or_default();
        if !matches!(state, "Enabled" | "Disabled") {
            return Err(invalid_state(format!("{} is {state}.", Self::arn(&rec))));
        }
        let mut body = rec.body.clone();
        body["KeyState"] = json!(if enable { "Enabled" } else { "Disabled" });
        body["Enabled"] = json!(enable);
        self.save(ctx, rec, body)?;
        Ok(json!({}))
    }

    fn schedule_deletion(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let rec = self.find(ctx, input.body_str("KeyId").unwrap_or_default())?;
        if matches!(
            rec.body["KeyState"].as_str(),
            Some("PendingDeletion" | "PendingReplicaDeletion")
        ) {
            return Err(invalid_state(format!(
                "{} is pending deletion.",
                Self::arn(&rec)
            )));
        }
        let days = input.body["PendingWindowInDays"].as_i64().unwrap_or(30);
        if !(7..=30).contains(&days) {
            return Err(validation("PendingWindowInDays must be between 7 and 30."));
        }
        let at = self.host.clock.now() + Duration::days(days);
        let waits = multiregion::is_multi_region(&rec)
            && !self.is_replica(ctx, &rec)
            && !self.regions(ctx, &rec).replicas.is_empty();
        let mut body = rec.body.clone();
        body["Enabled"] = json!(false);
        body["PendingDeletionWindowInDays"] = json!(days);
        if waits {
            body["KeyState"] = json!("PendingReplicaDeletion");
            let rec = self.save(ctx, rec, body)?;
            return Ok(json!({
                "KeyId": Self::arn(&rec),
                "KeyState": "PendingReplicaDeletion",
                "PendingWindowInDays": days,
            }));
        }
        body["KeyState"] = json!("PendingDeletion");
        body["DeletionDate"] = epoch(at);
        let rec = self.save(ctx, rec, body)?;
        Ok(json!({
            "KeyId": Self::arn(&rec),
            "DeletionDate": epoch(at),
            "KeyState": "PendingDeletion",
            "PendingWindowInDays": days,
        }))
    }

    fn cancel_deletion(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let rec = self.find(ctx, input.body_str("KeyId").unwrap_or_default())?;
        if !matches!(
            rec.body["KeyState"].as_str(),
            Some("PendingDeletion" | "PendingReplicaDeletion")
        ) {
            return Err(invalid_state(format!(
                "{} is not pending deletion.",
                Self::arn(&rec)
            )));
        }
        let mut body = rec.body.clone();
        if let Some(o) = body.as_object_mut() {
            o.remove("DeletionDate");
            o.remove("PendingDeletionWindowInDays");
        }
        body["KeyState"] = json!("Disabled");
        let rec = self.save(ctx, rec, body)?;
        Ok(json!({"KeyId": Self::arn(&rec)}))
    }

    fn rotation_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let rec = self.find(ctx, input.body_str("KeyId").unwrap_or_default())?;
        let key = Self::engine_key(&rec);
        let symmetric = rec.body["KeySpec"] == "SYMMETRIC_DEFAULT";
        let imported = rec.body["Origin"] == "EXTERNAL";
        let rec = if self.is_replica(ctx, &rec) {
            if op.starts_with("Enable") || op.starts_with("Disable") || op.starts_with("Rotate") {
                return Err(unsupported(format!(
                    "{} is a replica key; rotate the primary key",
                    Self::arn(&rec)
                )));
            }
            let primary = self.regions(ctx, &rec).primary;
            match self.record_in(ctx, &rec, &primary) {
                Some(primary) if op == "GetKeyRotationStatus" => primary,
                _ => rec,
            }
        } else {
            rec
        };
        match op {
            "EnableKeyRotation" | "RotateKeyOnDemand" if !symmetric || imported => Err(
                unsupported(format!("{} does not support key rotation", Self::arn(&rec))),
            ),
            "EnableKeyRotation" => {
                let days = input.body["RotationPeriodInDays"].as_i64().unwrap_or(365);
                if !(90..=2560).contains(&days) {
                    return Err(validation(
                        "RotationPeriodInDays must be between 90 and 2560.",
                    ));
                }
                let mut body = rec.body.clone();
                body["KeyRotationEnabled"] = json!(true);
                body["RotationPeriodInDays"] = json!(days);
                body["NextRotationDate"] = epoch(self.host.clock.now() + Duration::days(days));
                self.save(ctx, rec, body)?;
                Ok(json!({}))
            }
            "DisableKeyRotation" => {
                let mut body = rec.body.clone();
                body["KeyRotationEnabled"] = json!(false);
                if let Some(o) = body.as_object_mut() {
                    o.remove("NextRotationDate");
                }
                self.save(ctx, rec, body)?;
                Ok(json!({}))
            }
            "GetKeyRotationStatus" => {
                let mut out = json!({
                    "KeyId": Self::arn(&rec),
                    "KeyRotationEnabled": rec.body["KeyRotationEnabled"] == true,
                });
                for f in ["RotationPeriodInDays", "NextRotationDate"] {
                    if !rec.body[f].is_null() && rec.body["KeyRotationEnabled"] == true {
                        out[f] = rec.body[f].clone();
                    }
                }
                Ok(out)
            }
            "RotateKeyOnDemand" => {
                self.rotate(ctx, &rec, "ON_DEMAND")?;
                Ok(json!({"KeyId": rec.name}))
            }
            _ => {
                let k = self.keys.get(&ctx.sandbox, &key);
                let rotations: Vec<Value> = k
                    .iter()
                    .flat_map(|k| k.versions.iter().skip(1))
                    .map(|v| {
                        json!({
                            "KeyId": rec.name,
                            "RotationDate": v.meta["RotationDate"],
                            "RotationType": v.meta["RotationType"],
                        })
                    })
                    .collect();
                Ok(json!({"Rotations": rotations, "Truncated": false}))
            }
        }
    }

    fn version_ok(&self, ctx: &RequestContext, rec: &CrudRecord) -> bool {
        self.keys
            .get(&ctx.sandbox, &Self::engine_key(rec))
            .and_then(|k| k.primary().map(|v| v.state == VersionState::Enabled))
            .unwrap_or(false)
    }

    fn custom(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let key_id = input.body_str("KeyId").unwrap_or_default();
        match op {
            "CreateGrant"
            | "ListGrants"
            | "ListRetirableGrants"
            | "RevokeGrant"
            | "RetireGrant" => self.grant_op(ctx, op, input),
            "EnableKey" => self.set_state(ctx, key_id, true),
            "DisableKey" => self.set_state(ctx, key_id, false),
            "ScheduleKeyDeletion" => self.schedule_deletion(ctx, input),
            "CancelKeyDeletion" => self.cancel_deletion(ctx, input),
            "ReplicateKey" => self.replicate(ctx, input),
            "UpdatePrimaryRegion" => self.update_primary(ctx, input),
            "EnableKeyRotation"
            | "DisableKeyRotation"
            | "GetKeyRotationStatus"
            | "RotateKeyOnDemand"
            | "ListKeyRotations" => self.rotation_op(ctx, op, input),
            "UntagResource" => {
                let rec = self.find(ctx, key_id)?;
                let drop: Vec<&Value> = input.body["TagKeys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .collect();
                let mut body = rec.body.clone();
                if let Some(t) = body["Tags"].as_array_mut() {
                    t.retain(|t| !drop.contains(&&t["TagKey"]));
                }
                self.save(ctx, rec, body)?;
                Ok(json!({}))
            }
            "ListKeyPolicies" => {
                self.find(ctx, key_id)?;
                Ok(json!({"PolicyNames": ["default"], "Truncated": false}))
            }
            "GenerateRandom" => {
                let n = input.body["NumberOfBytes"].as_u64().unwrap_or(0);
                if !(1..=1024).contains(&n) {
                    return Err(validation("NumberOfBytes must be between 1 and 1024."));
                }
                let b = self.keys.random(n as usize).map_err(engine_error)?;
                Ok(json!({"Plaintext": B64.encode(b)}))
            }
            "GetParametersForImport" | "ImportKeyMaterial" | "DeleteImportedKeyMaterial" => {
                self.import_op(ctx, op, input)
            }
            _ => self.crypto_op(ctx, op, input),
        }
    }

    fn import_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let rec = self.find(ctx, input.body_str("KeyId").unwrap_or_default())?;
        if rec.body["Origin"] != "EXTERNAL" {
            return Err(unsupported(format!(
                "{} origin is not EXTERNAL",
                Self::arn(&rec)
            )));
        }
        let key = Self::engine_key(&rec);
        match op {
            "GetParametersForImport" => {
                let (token, public) =
                    crypto::wrapping_key(&self.keys, &self.host, &ctx.sandbox, input)?;
                let valid_to = self.host.clock.now() + Duration::hours(24);
                let mut body = rec.body.clone();
                body["_import"] = json!({
                    "token": token,
                    "alg": input.body_str("WrappingAlgorithm"),
                    "validTo": epoch(valid_to),
                });
                let rec = self.save(ctx, rec, body)?;
                Ok(json!({
                    "KeyId": Self::arn(&rec),
                    "ImportToken": B64.encode(token.as_bytes()),
                    "PublicKey": B64.encode(public),
                    "ParametersValidTo": epoch(valid_to),
                }))
            }
            "ImportKeyMaterial" => {
                let token = String::from_utf8(blob(input, "ImportToken")?).unwrap_or_default();
                let pending = &rec.body["_import"];
                if pending["token"] != token.as_str() {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "InvalidImportTokenException",
                        "The import token is not valid for this key",
                    ));
                }
                let now = self.host.clock.now().unix_timestamp() as f64;
                if pending["validTo"].as_f64().is_some_and(|t| t < now) {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "ExpiredImportTokenException",
                        "The import token has expired",
                    ));
                }
                let material = crypto::unwrap_material(
                    &self.keys,
                    &ctx.sandbox,
                    &token,
                    pending["alg"].as_str().unwrap_or_default(),
                    &blob(input, "EncryptedKeyMaterial")?,
                )?;
                let k = self.keys.get(&ctx.sandbox, &key);
                let done = match k.as_ref().and_then(|k| k.primary()) {
                    Some(v) => self.keys.reimport(&ctx.sandbox, &key, &v.id, material),
                    None => self
                        .keys
                        .add_version(&ctx.sandbox, &key, Some(material), true)
                        .map(|_| ()),
                };
                done.map_err(|e| match e {
                    KmsError::InvalidInput(m) => err(
                        ErrorKind::InvalidArgument,
                        "IncorrectKeyMaterialException",
                        m,
                    ),
                    e => engine_error(e),
                })?;
                self.keys.delete(&ctx.sandbox, &token);
                let mut body = rec.body.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("_import");
                }
                body["KeyState"] = json!("Enabled");
                body["Enabled"] = json!(true);
                body["ExpirationModel"] = json!(input
                    .body_str("ExpirationModel")
                    .unwrap_or("KEY_MATERIAL_DOES_NOT_EXPIRE"));
                if let Some(t) = input.body.get("ValidTo") {
                    body["ValidTo"] = t.clone();
                }
                self.save(ctx, rec, body)?;
                Ok(json!({}))
            }
            _ => {
                if let Some(v) = self
                    .keys
                    .get(&ctx.sandbox, &key)
                    .and_then(|k| k.primary().cloned())
                {
                    self.keys
                        .schedule_destroy(&ctx.sandbox, &key, &v.id, None)
                        .map_err(engine_error)?;
                }
                let mut body = rec.body.clone();
                body["KeyState"] = json!("PendingImport");
                body["Enabled"] = json!(false);
                self.save(ctx, rec, body)?;
                Ok(json!({}))
            }
        }
    }

    fn crypto_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        crypto::serve(self, ctx, op, input)
    }

    pub(crate) fn keys(&self) -> &KmsEngine {
        &self.keys
    }

    pub(crate) fn arn_of(rec: &CrudRecord) -> String {
        Self::arn(rec)
    }

    pub(crate) fn material_ok(
        &self,
        ctx: &RequestContext,
        rec: &CrudRecord,
    ) -> Result<(), CloudError> {
        if self.version_ok(ctx, rec) {
            Ok(())
        } else {
            Err(invalid_state(format!(
                "{} key material is not available",
                Self::arn(rec)
            )))
        }
    }

    /// Rewrites the key reference of a CRUD operation to the bare key id.
    fn normalize(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &mut OpInput,
    ) -> Result<(), CloudError> {
        let field = match op {
            "CreateAlias" | "UpdateAlias" => "TargetKeyId",
            "CreateKey" | "ListKeys" | "ListAliases" | "DeleteAlias" => return Ok(()),
            _ => "KeyId",
        };
        if let Some(k) = input.body_str(field).map(str::to_string) {
            let rec = self.find(ctx, &k)?;
            input.body[field] = json!(rec.name);
        }
        Ok(())
    }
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
        if matches!(meta.name, "TagResource" | "UntagResource") {
            let key = input.body_str("KeyId").unwrap_or_default();
            if mcle_cloud_aws::foreign_arn(&ctx.scope, key) {
                return Err(not_found(format!("Key '{key}' does not exist")));
            }
        }
        if meta.crud.is_none() {
            return Ok(OpOutput::json(self.custom(ctx, meta.name, &input)?));
        }
        let mut input = input;
        self.normalize(ctx, meta.name, &mut input)?;
        let keep = input.clone();
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if meta.name == "CreateKey" {
            let Body::Json(v) = &out.body else {
                return Ok(out);
            };
            let id = v["KeyMetadata"]["KeyId"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let rec = self.find(ctx, &id)?;
            out.body = Body::Json(self.create_key(ctx, &keep, rec)?);
        }
        if meta.name == "DescribeKey" {
            let rec = self.find(ctx, keep.body_str("KeyId").unwrap_or_default())?;
            if multiregion::is_multi_region(&rec) {
                if let Body::Json(v) = &mut out.body {
                    v["KeyMetadata"]["MultiRegionConfiguration"] = self.configuration(ctx, &rec);
                }
            }
        }
        if meta.name == "ListAliases" {
            if let (Some(k), Body::Json(v)) = (keep.body_str("KeyId"), &mut out.body) {
                let id = self.find(ctx, k)?.name;
                if let Some(a) = v["Aliases"].as_array_mut() {
                    a.retain(|x| x["TargetKeyId"] == id.as_str());
                }
            }
        }
        if let Body::Json(v) = &mut out.body {
            if let Some(o) = v["KeyMetadata"].as_object_mut() {
                o.remove("_import");
                o.remove("NextRotationDate");
                o.remove("RotationPeriodInDays");
                o.remove("KeyRotationEnabled");
            }
        }
        Ok(out)
    }
}
