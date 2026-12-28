//! Secret locks, automatic rotation, engine configurations and the Event Notifications
//! registration.

use crate::{bad, strip, Req, SecretsManager, CONFIG, CURRENT, PREVIOUS, REGISTRATION, SECRET};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::conflict;
use mcle_engine_secrets::Selector;
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

/// `(config_type, secret type, required fields)` of the configurations MCLE stores. Private
/// certificate authorities are not offered: they need a certificate to be issued.
const CONFIG_TYPES: [(&str, &str, &[&str]); 4] = [
    (
        "iam_credentials_configuration",
        "iam_credentials",
        &["api_key"],
    ),
    (
        "public_cert_configuration_ca_lets_encrypt",
        "public_cert",
        &["lets_encrypt_environment", "lets_encrypt_private_key"],
    ),
    (
        "public_cert_configuration_dns_cloud_internet_services",
        "public_cert",
        &["cloud_internet_services_crn"],
    ),
    (
        "public_cert_configuration_dns_classic_infrastructure",
        "public_cert",
        &[
            "classic_infrastructure_username",
            "classic_infrastructure_password",
        ],
    ),
];

/// A Secrets Manager collection page.
pub(crate) fn page(r: &Req, key: &str, items: Vec<Value>) -> OpOutput {
    let total = items.len();
    let n = |k: &str, d: usize| r.input.query(k).and_then(|v| v.parse().ok()).unwrap_or(d);
    let (limit, offset) = (n("limit", 200), n("offset", 0));
    let href = |o: usize| {
        json!({"href": format!(
            "https://{}.{}.secrets-manager.appdomain.cloud{}?limit={limit}&offset={o}",
            r.guid, r.region, r.input.path
        )})
    };
    let shown: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
    let last = total.saturating_sub(1) / limit.max(1) * limit;
    let mut out = json!({"total_count": total, "limit": limit, "offset": offset,
        "first": href(0), "last": href(last)});
    if offset + limit < total {
        out["next"] = href(offset + limit);
    }
    out[key] = json!(shown);
    OpOutput::json(out)
}

pub(crate) fn locks_of(s: &Value) -> Vec<Value> {
    s["_locks"].as_array().cloned().unwrap_or_default()
}

fn locked(msg: impl Into<String>) -> CloudError {
    conflict(msg.into())
        .with_code("secret_locked")
        .with_status(412)
}

impl SecretsManager {
    /// `412` while a lock keeps the previous version's data from being replaced.
    pub(crate) fn check_rotation_locks(&self, r: &Req, s: &Value) -> Result<(), CloudError> {
        let id = s["id"].as_str().unwrap_or_default();
        let stored = self.stored(r, id);
        let Some(prev) = stored.find(Selector::Label(PREVIOUS)) else {
            return Ok(());
        };
        if locks_of(s)
            .iter()
            .any(|l| l["version_id"] == prev.id.as_str())
        {
            return Err(locked(format!(
                "The previous version of secret {id} is locked, so it cannot be rotated"
            )));
        }
        Ok(())
    }

    fn alias_of(&self, r: &Req, secret: &str, version: &str) -> (&'static str, bool) {
        let stored = self.stored(r, secret);
        match stored.find(Selector::Id(version)) {
            Some(v) => (crate::alias(v), v.payload.is_some()),
            None => ("", false),
        }
    }

    fn lock_view(&self, r: &Req, s: &Value, l: &Value) -> Value {
        let mut out = l.clone();
        let id = s["id"].as_str().unwrap_or_default();
        let version = l["version_id"].as_str().unwrap_or_default();
        out["secret_id"] = json!(id);
        out["secret_group_id"] = s["secret_group_id"].clone();
        out["secret_version_id"] = json!(version);
        out["secret_version_alias"] = json!(self.alias_of(r, id, version).0);
        if let Some(m) = out.as_object_mut() {
            m.remove("version_id");
        }
        out
    }

    /// A secret's locks grouped by version.
    fn secret_locks(&self, r: &Req, s: &Value) -> Value {
        let id = s["id"].as_str().unwrap_or_default();
        let locks = locks_of(s);
        let mut versions: Vec<Value> = Vec::new();
        for v in self.stored(r, id).versions.iter().rev() {
            let names: Vec<Value> = locks
                .iter()
                .filter(|l| l["version_id"] == v.id.as_str())
                .map(|l| l["name"].clone())
                .collect();
            if !names.is_empty() {
                versions.push(json!({"version_id": v.id, "version_alias": crate::alias(v),
                    "locks": names, "payload_available": v.payload.is_some()}));
            }
        }
        json!({"secret_id": id, "secret_group_id": s["secret_group_id"], "secret_name": s["name"],
            "secret_type": s["secret_type"], "versions": versions})
    }

    fn save_locks(&self, r: &Req, id: &str, locks: Vec<Value>) -> Result<Value, CloudError> {
        let (s, ()) = self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
            x["locks_total"] = json!(locks.len());
            x["_locks"] = json!(locks);
            Ok(())
        })?;
        Ok(s)
    }

    pub(crate) fn locks(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        if op == "list_secrets_locks" {
            let groups: Option<Vec<&str>> = r.input.query("groups").map(|g| g.split(',').collect());
            let items = self
                .secrets(r)
                .iter()
                .filter(|s| !locks_of(s).is_empty())
                .filter(|s| {
                    groups
                        .as_ref()
                        .is_none_or(|g| g.iter().any(|x| s["secret_group_id"] == *x))
                })
                .map(|s| self.secret_locks(r, s))
                .collect();
            return Ok(page(r, "secrets_locks", items));
        }
        let of_version = op.contains("_version_");
        let sid = if of_version {
            r.input.param("secret_id")
        } else {
            r.input.param("id")
        }
        .unwrap_or_default();
        let s = self.secret(r, sid)?;
        let stored = self.stored(r, sid);
        let version = if of_version {
            let id = r.input.param("id").unwrap_or_default();
            let sel = match id {
                CURRENT | PREVIOUS => Selector::Label(id),
                _ => Selector::Id(id),
            };
            Some(
                stored
                    .find(sel)
                    .ok_or_else(|| not_found("Secret version", id))?
                    .id
                    .clone(),
            )
        } else {
            None
        };
        let mut locks = locks_of(&s);
        let mine = |l: &Value| {
            version
                .as_ref()
                .is_none_or(|v| l["version_id"] == v.as_str())
        };
        if op.starts_with("list") {
            let search = r.input.query("search");
            let items = locks
                .iter()
                .filter(|l| mine(l))
                .filter(|l| {
                    search.is_none_or(|t| l["name"].as_str().is_some_and(|n| n.contains(t)))
                })
                .map(|l| self.lock_view(r, &s, l))
                .collect();
            return Ok(page(r, "locks", items));
        }
        if op.starts_with("delete") {
            let names: Option<Vec<&str>> = r.input.query("name").map(|n| n.split(',').collect());
            locks.retain(|l| {
                !(mine(l)
                    && names
                        .as_ref()
                        .is_none_or(|n| n.iter().any(|x| l["name"] == *x)))
            });
            let s = self.save_locks(r, sid, locks)?;
            return Ok(OpOutput::json(self.secret_locks(r, &s)));
        }
        let target = match &version {
            Some(v) => v.clone(),
            None => stored
                .find(Selector::Label(CURRENT))
                .ok_or_else(|| not_found("Secret version", CURRENT))?
                .id
                .clone(),
        };
        let mode = r.input.query("mode");
        if !matches!(
            mode,
            None | Some("remove_previous" | "remove_previous_and_delete")
        ) {
            return Err(bad(
                "mode must be remove_previous or remove_previous_and_delete",
            ));
        }
        let wanted = r.input.body["locks"]
            .as_array()
            .filter(|l| !l.is_empty())
            .ok_or_else(|| bad("locks is required"))?;
        let now = self.now();
        let mut names = Vec::new();
        for w in wanted {
            let name = w["name"]
                .as_str()
                .filter(|n| !n.is_empty() && n.len() <= 64)
                .ok_or_else(|| bad("locks.name must be 1-64 characters"))?;
            let created = locks
                .iter()
                .find(|l| l["name"] == name && l["version_id"] == target.as_str())
                .map_or_else(|| json!(now), |l| l["created_at"].clone());
            locks.retain(|l| !(l["name"] == name && l["version_id"] == target.as_str()));
            locks.push(json!({"name": name, "version_id": target,
                "description": w["description"].as_str().unwrap_or_default(),
                "attributes": w.get("attributes").cloned().unwrap_or(json!({})),
                "created_at": created, "updated_at": now, "created_by": r.ctx.principal.id}));
            names.push(name);
        }
        let previous = stored
            .find(Selector::Label(PREVIOUS))
            .map(|v| v.id.clone())
            .filter(|p| *p != target);
        if let (Some(_), Some(prev)) = (mode, previous) {
            locks.retain(|l| {
                !(l["version_id"] == prev.as_str() && names.iter().any(|n| l["name"] == *n))
            });
            if mode == Some("remove_previous_and_delete")
                && !locks.iter().any(|l| l["version_id"] == prev.as_str())
            {
                self.versions
                    .destroy_version(&r.ctx.sandbox, &r.key(sid), &prev, None)
                    .map_err(crate::engine_error)?;
                self.versions
                    .set_labels(&r.ctx.sandbox, &r.key(sid), &prev, &[PREVIOUS.to_string()])
                    .map_err(crate::engine_error)?;
            }
        }
        let s = self.save_locks(r, sid, locks)?;
        Ok(OpOutput::json_status(201, self.secret_locks(r, &s)))
    }

    /// The next automatic rotation after `from` under a secret's policy, if it has one.
    pub(crate) fn next_rotation(
        rotation: &Value,
        from: OffsetDateTime,
    ) -> Result<Option<String>, CloudError> {
        if rotation["auto_rotate"] != true {
            return Ok(None);
        }
        let interval = rotation["interval"]
            .as_u64()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| bad("rotation.interval must be a positive number"))?;
        let days = match rotation["unit"].as_str() {
            Some("day") => interval,
            Some("month") => interval * 30,
            _ => return Err(bad("rotation.unit must be day or month")),
        };
        let next = from + Duration::days(days as i64);
        Ok(next.format(&Rfc3339).ok())
    }

    /// Performs a due automatic rotation: MCLE has no scheduler, so it happens on next access.
    pub(crate) fn rotate_if_due(&self, r: &Req, id: &str, s: Value) -> Result<Value, CloudError> {
        let now = self.host.clock.now();
        let due = s["next_rotation_date"]
            .as_str()
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
            .is_some_and(|t| t <= now);
        if !due || s["rotation"]["auto_rotate"] != true || self.check_rotation_locks(r, &s).is_err()
        {
            return Ok(s);
        }
        let ty = s["secret_type"].as_str().unwrap_or_default().to_string();
        let data = self.version_data(&ty, &Value::Null)?;
        let stamp = self.now();
        let v = self.add_version(r, id, data, None, &stamp)?;
        self.versions
            .set_meta(
                &r.ctx.sandbox,
                &r.key(id),
                &v.id,
                json!({"auto_rotated": true}),
            )
            .map_err(crate::engine_error)?;
        let next = Self::next_rotation(&s["rotation"], now)?;
        let total = self.stored(r, id).versions.len();
        let (s, ()) = self.records.modify(r.ctx, &SECRET, &r.key(id), |x| {
            x["versions_total"] = json!(total);
            x["next_rotation_date"] = json!(next);
            x["last_rotation_date"] = json!(stamp);
            x["updated_at"] = json!(stamp);
            Ok(())
        })?;
        Ok(s)
    }

    fn config_view(&self, c: &Value, full: bool) -> Value {
        // A single read returns the credentials, as the Terraform provider expects.
        let mut out = strip(c, &[]);
        if !full {
            if let Some(m) = out.as_object_mut() {
                m.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "config_type"
                            | "name"
                            | "secret_type"
                            | "created_by"
                            | "created_at"
                            | "updated_at"
                            | "lets_encrypt_environment"
                    )
                });
            }
        }
        out
    }

    pub(crate) fn configurations(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        let name = r.input.param("name").unwrap_or_default();
        let found = || {
            self.records
                .find(r.ctx, &CONFIG, &r.key(name))
                .ok_or_else(|| not_found("Configuration", name))
        };
        match op {
            "list_configurations" => {
                let types: Option<Vec<&str>> = r
                    .input
                    .query("secret_types")
                    .map(|t| t.split(',').collect());
                let items = self
                    .records
                    .children(r.ctx, &CONFIG, "/_instance", &r.guid)
                    .iter()
                    .filter(|c| {
                        types
                            .as_ref()
                            .is_none_or(|t| t.iter().any(|x| c["secret_type"] == *x))
                    })
                    .map(|c| self.config_view(c, false))
                    .collect();
                Ok(page(r, "configurations", items))
            }
            "create_configuration" => {
                let ty = body["config_type"]
                    .as_str()
                    .ok_or_else(|| bad("config_type is required"))?;
                let (_, secret_type, required) =
                    CONFIG_TYPES.iter().find(|c| c.0 == ty).ok_or_else(|| {
                        CloudError::not_implemented("secretsmanager", &format!("config_type {ty}"))
                    })?;
                let name = body["name"]
                    .as_str()
                    .filter(|n| (2..=128).contains(&n.len()))
                    .ok_or_else(|| bad("name must be 2-128 characters"))?;
                for f in *required {
                    if body[*f].as_str().is_none_or(str::is_empty) {
                        return Err(bad(format!("{f} is required")));
                    }
                }
                let now = self.now();
                let mut c: Map<String, Value> = body.as_object().cloned().unwrap_or_default();
                for (k, v) in [
                    ("secret_type", json!(secret_type)),
                    ("created_by", json!(r.ctx.principal.id)),
                    ("created_at", json!(now)),
                    ("updated_at", json!(now)),
                    ("_instance", json!(r.guid)),
                ] {
                    c.insert(k.into(), v);
                }
                let c = Value::Object(c);
                self.records
                    .create(r.ctx, &CONFIG, &r.key(name), c.clone())?;
                Ok(OpOutput::json_status(201, self.config_view(&c, true)))
            }
            "get_configuration" => Ok(OpOutput::json(self.config_view(&found()?, true))),
            "update_configuration" => {
                found()?;
                let now = self.now();
                let (c, ()) = self.records.modify(r.ctx, &CONFIG, &r.key(name), |c| {
                    for (k, v) in body.as_object().into_iter().flatten() {
                        if !matches!(k.as_str(), "name" | "config_type" | "secret_type")
                            && !k.starts_with('_')
                        {
                            c[k.as_str()] = v.clone();
                        }
                    }
                    c["updated_at"] = json!(now);
                    Ok(())
                })?;
                Ok(OpOutput::json(self.config_view(&c, true)))
            }
            "delete_configuration" => {
                found()?;
                self.records.delete(r.ctx, &CONFIG, &r.key(name))?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(CloudError::not_implemented("secretsmanager", op)),
        }
    }

    pub(crate) fn registration(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let found = self.records.find(r.ctx, &REGISTRATION, &r.guid);
        match op {
            "create_notifications_registration" => {
                let crn = r.input.body["event_notifications_instance_crn"]
                    .as_str()
                    .ok_or_else(|| bad("event_notifications_instance_crn is required"))?;
                if r.input.body["event_notifications_source_name"]
                    .as_str()
                    .is_none_or(str::is_empty)
                {
                    return Err(bad("event_notifications_source_name is required"));
                }
                let guid = crn.split(':').nth(7).unwrap_or_default();
                if self
                    .records
                    .instance(r.ctx, "event-notifications", guid)
                    .is_none()
                {
                    return Err(not_found("Event Notifications instance", crn));
                }
                if found.is_some() {
                    return Err(conflict("The instance is already registered")
                        .with_code("notifications_registration_exists"));
                }
                let v = json!({"event_notifications_instance_crn": crn});
                self.records
                    .create(r.ctx, &REGISTRATION, &r.guid, v.clone())?;
                Ok(OpOutput::json_status(201, v))
            }
            _ => {
                let v = found.ok_or_else(|| not_found("Notifications registration", &r.guid))?;
                if op.starts_with("delete") {
                    self.records.delete(r.ctx, &REGISTRATION, &r.guid)?;
                    return Ok(OpOutput::empty(204));
                }
                Ok(OpOutput::json(v))
            }
        }
    }

    pub(crate) fn drop_secret(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let s = self.secret(r, id)?;
        if !locks_of(&s).is_empty() {
            return Err(locked(format!(
                "Secret {id} is locked and cannot be deleted"
            )));
        }
        self.records.delete(r.ctx, &SECRET, &r.key(id))?;
        self.versions.purge(&r.ctx.sandbox, &r.key(id));
        Ok(OpOutput::empty(204))
    }
}
