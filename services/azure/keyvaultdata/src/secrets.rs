//! Key Vault secrets on the secrets engine. The CRUD record (`kv_secret`) holds the secret's
//! name for listing; versions, their enabled state and soft deletion are the engine's.

use super::{KeyVaultData, View, RETENTION_DAYS, SECRET, SECRETS};
use mcle_engine_secrets::{
    Deletion, NewVersion, Secret, SecretsError, Selector, Version, VersionState,
};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext, SandboxId};
use serde_json::{json, Map, Value};
use time::{Duration, OffsetDateTime};

fn not_found(name: &str, vault: &str) -> CloudError {
    CloudError::not_found(format!(
        "A secret with (name/id) {name} was not found in this key vault. vault: {vault}"
    ))
    .with_code("SecretNotFound")
}

fn deleted_not_found(name: &str) -> CloudError {
    CloudError::not_found(format!("Deleted secret not found: {name}")).with_code("SecretNotFound")
}

fn disabled(op: &str) -> CloudError {
    CloudError::new(
        ErrorKind::AccessDenied,
        format!("Operation {op} is not allowed on a disabled secret."),
    )
    .with_code("Forbidden")
}

fn engine_error(e: SecretsError) -> CloudError {
    CloudError::internal(format!("{e:?}"))
}

fn epoch(t: OffsetDateTime) -> i64 {
    t.unix_timestamp()
}

fn parent(vault: &str) -> String {
    format!("vault:{}/secrets/", vault.to_ascii_lowercase())
}

/// The wire form of a version: `attributes.enabled` follows the engine's state.
fn wire(v: &Version) -> Value {
    let mut out = v.meta.clone();
    out["version"] = json!(v.id);
    out["attributes"]["enabled"] = json!(v.state == VersionState::Enabled);
    if let Some(Value::Object(p)) = &v.payload {
        if let Some(x) = p.get("value") {
            out["value"] = x.clone();
        }
    }
    out
}

impl KeyVaultData {
    fn secret_record(&self, sb: &SandboxId, vault: &str, name: &str) -> Option<CrudRecord> {
        let id = Self::record_id(vault, SECRETS, name);
        if self.versions.purge_due(sb, &id) {
            self.engine().delete(sb, SECRET, &id);
            self.versions.purge(sb, &id);
            return None;
        }
        let rec = self.engine().get(sb, SECRET, &id)?;
        Some(self.migrate_secret(sb, rec))
    }

    /// Moves versions and deletion that records from before the secrets engine kept inline.
    fn migrate_secret(&self, sb: &SandboxId, rec: CrudRecord) -> CrudRecord {
        let Some(old) = rec.body.get("versions").and_then(Value::as_array) else {
            return rec;
        };
        let time = |v: &Value| {
            v.as_i64()
                .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok())
                .unwrap_or(rec.created)
        };
        let versions = old
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let mut meta = v.clone();
                if let Some(o) = meta.as_object_mut() {
                    o.remove("value");
                    o.remove("version");
                }
                let enabled = v["attributes"]["enabled"].as_bool().unwrap_or(true);
                Version {
                    id: v["version"].as_str().unwrap_or_default().to_string(),
                    seq: i as u64 + 1,
                    labels: Vec::new(),
                    state: if enabled {
                        VersionState::Enabled
                    } else {
                        VersionState::Disabled
                    },
                    payload: Some(json!({"value": v["value"]})),
                    created: time(&v["attributes"]["created"]),
                    destroy_at: None,
                    destroyed: None,
                    meta,
                }
            })
            .collect();
        let d = &rec.body["deleted"];
        let secret = Secret {
            versions,
            deleted: (!d.is_null()).then(|| Deletion {
                at: time(&d["deletedDate"]),
                purge_at: time(&d["scheduledPurgeDate"]),
            }),
            ..Secret::default()
        };
        if self.versions.adopt(sb, &rec.id, secret).is_err() {
            return rec;
        }
        let body = json!({"name": rec.body["name"]});
        self.engine().replace(sb, rec.clone(), body).unwrap_or(rec)
    }

    /// The secret's versions, failing unless it exists and is not deleted.
    fn live_secret(
        &self,
        sb: &SandboxId,
        vault: &str,
        name: &str,
    ) -> Result<(CrudRecord, Secret), CloudError> {
        let rec = self
            .secret_record(sb, vault, name)
            .ok_or_else(|| not_found(name, vault))?;
        let s = self.versions.get(sb, &rec.id);
        if s.deleted.is_some() {
            return Err(not_found(name, vault));
        }
        Ok((rec, s))
    }

    fn deleted_secret(
        &self,
        sb: &SandboxId,
        vault: &str,
        name: &str,
    ) -> Result<(CrudRecord, Secret, Deletion), CloudError> {
        let rec = self
            .secret_record(sb, vault, name)
            .ok_or_else(|| deleted_not_found(name))?;
        let s = self.versions.get(sb, &rec.id);
        let d = s.deleted.ok_or_else(|| deleted_not_found(name))?;
        Ok((rec, s, d))
    }

    fn pick<'a>(s: &'a Secret, wanted: Option<&str>) -> Option<&'a Version> {
        match wanted.filter(|w| !w.is_empty()) {
            None => s.find(Selector::Latest),
            Some(w) => s.versions.iter().find(|v| v.id.eq_ignore_ascii_case(w)),
        }
    }

    fn with_deletion(view: &View, name: &str, mut out: Value, d: &Deletion) -> Value {
        out["recoveryId"] = json!(format!("{}/deletedsecrets/{name}", view.base));
        out["deletedDate"] = json!(epoch(d.at));
        out["scheduledPurgeDate"] = json!(epoch(d.purge_at));
        out
    }

    pub(super) fn secret_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        vault: &str,
        view: &View,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let b = &input.body;
        let name = input.param("secret-name").unwrap_or_default().to_string();
        let wanted = input.param("secret-version");
        Ok(match op {
            "SetSecret" => {
                let rec = match self.secret_record(sb, vault, &name) {
                    Some(r) if self.versions.get(sb, &r.id).deleted.is_some() => {
                        return Err(CloudError::conflict(format!(
                            "Secret {name} is currently in a deleted but recoverable state, and its name cannot be reused; in this state, the secret can only be recovered or purged."
                        ))
                        .with_code("Conflict"));
                    }
                    Some(r) => r,
                    None => {
                        let t = CrudTarget {
                            id: Self::record_id(vault, SECRETS, &name),
                            name: name.clone(),
                            parent: parent(vault),
                        };
                        self.engine()
                            .create(sb, SECRET, &t, json!({"name": name}))?
                            .ok_or_else(|| {
                                CloudError::conflict(format!("Secret {name} already exists."))
                            })?
                    }
                };
                let mut meta = json!({"attributes": self.attributes(&b["attributes"], None)});
                for k in ["contentType", "tags"] {
                    if !b[k].is_null() {
                        meta[k] = b[k].clone();
                    }
                }
                let enabled = b["attributes"]["enabled"].as_bool().unwrap_or(true);
                let new = NewVersion {
                    id: Some(self.host.ids.hex(32)),
                    payload: json!({"value": b["value"]}),
                    labels: Vec::new(),
                    meta,
                };
                let (mut v, _) = self
                    .versions
                    .add_version(sb, &rec.id, new, None)
                    .map_err(engine_error)?;
                if !enabled {
                    v = self
                        .versions
                        .set_state(sb, &rec.id, &v.id, VersionState::Disabled)
                        .map_err(engine_error)?;
                }
                view.secret(&name, &wire(&v), true)
            }
            "GetSecret" | "GetCurrentSecret" => {
                let (_, s) = self.live_secret(sb, vault, &name)?;
                let v = Self::pick(&s, wanted).ok_or_else(|| not_found(&name, vault))?;
                if v.state != VersionState::Enabled {
                    return Err(disabled("get"));
                }
                view.secret(&name, &wire(v), true)
            }
            "UpdateSecret" | "UpdateCurrentSecret" => {
                let (rec, s) = self.live_secret(sb, vault, &name)?;
                let v = Self::pick(&s, wanted).ok_or_else(|| not_found(&name, vault))?;
                let mut meta = Map::new();
                meta.insert(
                    "attributes".into(),
                    self.attributes(&b["attributes"], Some(&v.meta["attributes"])),
                );
                for k in ["contentType", "tags"] {
                    if !b[k].is_null() {
                        meta.insert(k.into(), b[k].clone());
                    }
                }
                let id = v.id.clone();
                self.versions
                    .set_meta(sb, &rec.id, &id, Value::Object(meta))
                    .map_err(engine_error)?;
                let v = match b["attributes"]["enabled"].as_bool() {
                    Some(on) => {
                        let st = if on {
                            VersionState::Enabled
                        } else {
                            VersionState::Disabled
                        };
                        self.versions.set_state(sb, &rec.id, &id, st)
                    }
                    None => self
                        .versions
                        .get(sb, &rec.id)
                        .find(Selector::Id(&id))
                        .cloned()
                        .ok_or(SecretsError::NoSuchVersion),
                }
                .map_err(engine_error)?;
                view.secret(&name, &wire(&v), false)
            }
            "GetSecrets" | "GetDeletedSecrets" => {
                let deleted = op == "GetDeletedSecrets";
                let value: Vec<Value> = self
                    .engine()
                    .list(sb, SECRET, &parent(vault))
                    .into_iter()
                    .filter_map(|r| {
                        let n = r.body["name"].as_str()?.to_string();
                        let rec = self.secret_record(sb, vault, &n)?;
                        let s = self.versions.get(sb, &rec.id);
                        if s.deleted.is_some() != deleted {
                            return None;
                        }
                        let item = view.secret_item(&n, &wire(s.find(Selector::Latest)?), false);
                        Some(match &s.deleted {
                            Some(d) => Self::with_deletion(view, &n, item, d),
                            None => item,
                        })
                    })
                    .collect();
                json!({"value": value, "nextLink": null})
            }
            "GetSecretVersions" => {
                let (_, s) = self.live_secret(sb, vault, &name)?;
                let value: Vec<Value> = s
                    .versions
                    .iter()
                    .map(|v| view.secret_item(&name, &wire(v), true))
                    .collect();
                json!({"value": value, "nextLink": null})
            }
            "DeleteSecret" => {
                let (rec, s) = self.live_secret(sb, vault, &name)?;
                let d = self
                    .versions
                    .schedule_deletion(sb, &rec.id, Duration::days(RETENTION_DAYS))
                    .map_err(engine_error)?;
                let latest = s.find(Selector::Latest).map(wire).unwrap_or_default();
                Self::with_deletion(view, &name, view.secret(&name, &latest, false), &d)
            }
            "GetDeletedSecret" => {
                let (_, s, d) = self.deleted_secret(sb, vault, &name)?;
                let latest = s.find(Selector::Latest).map(wire).unwrap_or_default();
                Self::with_deletion(view, &name, view.secret(&name, &latest, false), &d)
            }
            "PurgeDeletedSecret" => {
                let (rec, _, _) = self.deleted_secret(sb, vault, &name)?;
                self.engine().delete(sb, SECRET, &rec.id);
                self.versions.purge(sb, &rec.id);
                Value::Null
            }
            "RecoverDeletedSecret" => {
                let (rec, s, _) = self.deleted_secret(sb, vault, &name)?;
                self.versions.restore(sb, &rec.id).map_err(engine_error)?;
                let latest = s.find(Selector::Latest).map(wire).unwrap_or_default();
                view.secret(&name, &latest, false)
            }
            _ => return Err(CloudError::not_implemented("keyvaultdata", op)),
        })
    }
}
