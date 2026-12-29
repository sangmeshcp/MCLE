//! Backup and restore. A backup is a handle to a copy the emulator keeps, so it restores into any
//! vault of the sandbox that made it.

use super::{KeyVaultData, Kind, View, CERTIFICATES, KEYS, SECRETS};
use mcle_engine_secrets::Secret;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

const BACKUP: &str = "kv_backup";
const PREFIX: &str = "mcle-kv-backup:";

fn invalid() -> CloudError {
    CloudError::invalid("The backup blob is not one this emulator made for this object type.")
        .with_code("BadParameter")
}

impl KeyVaultData {
    /// Deletes a key and its material, keeping material that a backup can still restore.
    pub(super) fn purge_key(
        &self,
        ctx: &RequestContext,
        vault: &str,
        name: &str,
        record: &CrudRecord,
    ) {
        let sb = &ctx.sandbox;
        let backups = self.engine().list(sb, BACKUP, "backup:");
        for v in record.body["versions"].as_array().into_iter().flatten() {
            let material = Self::material_of(vault, name, v);
            let held = backups.iter().any(|b| {
                b.body["materials"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|m| m == material.as_str()))
            });
            if !held {
                self.keys.delete(sb, &material);
            }
        }
        self.engine().delete(sb, KEYS.ty, &record.id);
    }

    /// The kms engine key of a version: a restored version names the one it was backed up with.
    pub(super) fn material_of(vault: &str, name: &str, version: &Value) -> String {
        match version["material"].as_str() {
            Some(m) => m.to_string(),
            None => Self::material(vault, name, version["version"].as_str().unwrap_or_default()),
        }
    }

    pub(super) fn backup_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        vault: &str,
        view: &View,
    ) -> Result<Value, CloudError> {
        let kind = if op.ends_with("Secret") {
            SECRETS
        } else if op.ends_with("Key") {
            KEYS
        } else {
            CERTIFICATES
        };
        if op.starts_with("Backup") {
            let param = match kind.path {
                "secrets" => "secret-name",
                "keys" => "key-name",
                _ => "certificate-name",
            };
            let name = input.param(param).unwrap_or_default();
            return self.backup(ctx, vault, kind, name);
        }
        self.restore(ctx, vault, kind, view, &input.body)
    }

    /// One object's record, and for secrets its versions.
    fn snapshot(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: Kind,
        name: &str,
    ) -> Result<Value, CloudError> {
        let r = self.live(ctx, vault, kind, name)?;
        let mut out = json!({"kind": kind.path, "body": r.body, "materials": []});
        if kind.path == "secrets" {
            let s = self.versions.get(&ctx.sandbox, &r.id);
            if s.deleted.is_some() {
                return Err(Self::not_found(kind, name, vault));
            }
            out["secret"] =
                serde_json::to_value(s).map_err(|e| CloudError::internal(e.to_string()))?;
        }
        if kind.path == "keys" {
            let mut materials = Vec::new();
            for v in out["body"]["versions"].as_array_mut().into_iter().flatten() {
                let material = Self::material_of(vault, name, v);
                v["material"] = json!(material);
                materials.push(json!(material));
            }
            out["materials"] = Value::Array(materials);
        }
        Ok(out)
    }

    fn backup(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: Kind,
        name: &str,
    ) -> Result<Value, CloudError> {
        let r = self.live(ctx, vault, kind, name)?;
        let name = r.body["name"].as_str().unwrap_or(name).to_string();
        if r.body["managed"] == true {
            return Err(CloudError::invalid(
                "This object belongs to a certificate; back up the certificate.",
            )
            .with_code("BadParameter"));
        }
        let mut copy = self.snapshot(ctx, vault, kind, &name)?;
        if kind.path == "certificates" {
            let key = self.snapshot(ctx, vault, KEYS, &name);
            let secret = self.snapshot(ctx, vault, SECRETS, &name);
            if let (Ok(key), Ok(secret)) = (key, secret) {
                copy["materials"] = key["materials"].clone();
                copy["key"] = key;
                copy["secretCopy"] = secret;
            }
        }
        let token = self.host.ids.hex(48);
        let t = CrudTarget {
            id: format!("backup:{token}"),
            name: token.clone(),
            parent: "backup:".into(),
        };
        self.engine().create(&ctx.sandbox, BACKUP, &t, copy)?;
        let blob = super::keys::b64(format!("{PREFIX}{token}").as_bytes());
        Ok(json!({ "value": blob }))
    }

    fn restore(
        &self,
        ctx: &RequestContext,
        vault: &str,
        kind: Kind,
        view: &View,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let bytes = super::keys::unb64(body, "value")?;
        let token = String::from_utf8(bytes).map_err(|_| invalid())?;
        let token = token.strip_prefix(PREFIX).ok_or_else(invalid)?;
        let copy = self
            .engine()
            .get(&ctx.sandbox, BACKUP, &format!("backup:{token}"))
            .ok_or_else(invalid)?
            .body;
        if copy["kind"] != kind.path {
            return Err(invalid());
        }
        let name = copy["body"]["name"]
            .as_str()
            .ok_or_else(invalid)?
            .to_string();
        let mut parts = vec![(kind, &copy)];
        if kind.path == "certificates" {
            parts.push((KEYS, &copy["key"]));
            parts.push((SECRETS, &copy["secretCopy"]));
        }
        for (k, _) in &parts {
            if self.record(ctx, vault, *k, &name).is_some() {
                return Err(CloudError::conflict(format!(
                    "{} {name} already exists in this vault.",
                    k.noun
                ))
                .with_code("Conflict"));
            }
        }
        for (k, part) in &parts {
            let t = CrudTarget {
                id: Self::record_id(vault, *k, &name),
                name: name.clone(),
                parent: format!("vault:{}/{}/", vault.to_ascii_lowercase(), k.path),
            };
            self.engine()
                .create(&ctx.sandbox, k.ty, &t, part["body"].clone())?;
            if k.path == "secrets" {
                let secret: Secret = serde_json::from_value(part["secret"].clone())
                    .map_err(|e| CloudError::internal(e.to_string()))?;
                self.versions
                    .adopt(&ctx.sandbox, &t.id, secret)
                    .map_err(|e| CloudError::internal(format!("{e:?}")))?;
            }
        }
        self.restored(ctx, vault, kind, &name, view)
    }
}
