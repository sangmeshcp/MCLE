//! Vault secrets as both the management (`vault`) and retrieval (`secrets`) services see them.
//! A secret is an OCID record; its versions are the secrets engine's, keyed by the secret's
//! OCID, with stages as labels: CURRENT and PREVIOUS rotate, LATEST is on the newest version,
//! PENDING on content staged for later. A version with none of these is DEPRECATED.

use crate::ocid::{self, Kind, Ocids};
use crate::ts;
use mcle_engine_secrets::{
    NewVersion, Rotation, Secret, SecretsEngine, SecretsError, Selector, Version, VersionState,
};
use mcle_sdk::{CloudError, CrudRecord, Host, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

pub const SECRET: Kind = Kind::new("Secret", "Secrets", "secretId", "vaultsecret", "ACTIVE");
/// Where versions were kept before the secrets engine; read once and moved.
const OLD_VERSION: Kind = Kind::new(
    "SecretVersion",
    "SecretVersions",
    "secretVersionNumber",
    "secretversion",
    "CURRENT",
);

pub const CURRENT: &str = "CURRENT";
pub const PENDING: &str = "PENDING";
pub const PREVIOUS: &str = "PREVIOUS";
pub const LATEST: &str = "LATEST";
const ROTATION: Rotation<'static> = Rotation {
    current: CURRENT,
    previous: PREVIOUS,
};
/// Deletion window when the request names no time.
pub const DEFAULT_DELETION_DAYS: i64 = 30;

pub fn engine_error(e: SecretsError) -> CloudError {
    match e {
        SecretsError::NoSuchVersion => ocid::not_found("SecretVersion", ""),
        SecretsError::Destroyed => ocid::conflict("The secret version is deleted."),
        e => CloudError::internal(format!("{e:?}")),
    }
}

pub fn parse_time(v: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(v.as_str()?, &Rfc3339).ok()
}

pub struct VaultSecrets {
    pub ocids: Ocids,
    pub versions: SecretsEngine,
    host: Host,
}

impl VaultSecrets {
    pub fn new(host: &Host) -> Self {
        Self {
            ocids: Ocids::new(host),
            versions: SecretsEngine::new(host),
            host: host.clone(),
        }
    }

    pub fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    /// The secret, which becomes DELETED (and loses its versions) once its deletion time passes.
    pub fn secret(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let rec = self
            .ocids
            .record(ctx, &SECRET, id)
            .ok_or_else(|| ocid::not_found("Secret", id))?;
        self.expire(ctx, rec)
    }

    fn expire(&self, ctx: &RequestContext, rec: CrudRecord) -> Result<Value, CloudError> {
        let due = rec.body["lifecycleState"] == "PENDING_DELETION"
            && parse_time(&rec.body["timeOfDeletion"]).is_some_and(|t| t <= self.now());
        if !due {
            return Ok(rec.body);
        }
        let id = rec.id.clone();
        let mut body = rec.body.clone();
        body["lifecycleState"] = json!("DELETED");
        let body = self.ocids.put(ctx, rec, body)?;
        self.versions.purge(&ctx.sandbox, &id);
        Ok(body)
    }

    /// Every secret, with due deletions applied.
    pub fn all(&self, ctx: &RequestContext) -> Vec<Value> {
        self.ocids
            .all(ctx, &SECRET, None)
            .into_iter()
            .filter_map(|v| self.secret(ctx, v["id"].as_str()?).ok())
            .collect()
    }

    /// The secret, refusing changes once it is scheduled for deletion.
    pub fn active(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let s = self.secret(ctx, id)?;
        match s["lifecycleState"].as_str() {
            Some("ACTIVE") => Ok(s),
            Some(st) => Err(ocid::conflict(format!(
                "The secret {id} is in lifecycle state {st} and cannot be changed."
            ))),
            None => Ok(s),
        }
    }

    pub fn versions(&self, ctx: &RequestContext, id: &str) -> Secret {
        self.migrate(ctx, id);
        self.versions.get(&ctx.sandbox, id)
    }

    fn migrate(&self, ctx: &RequestContext, id: &str) {
        let mut old: Vec<Value> = self
            .ocids
            .all(ctx, &OLD_VERSION, None)
            .into_iter()
            .filter(|v| v["secretId"] == id)
            .collect();
        if old.is_empty() {
            return;
        }
        old.sort_by_key(|v| v["versionNumber"].as_u64().unwrap_or_default());
        let previous = old
            .iter()
            .rev()
            .find(|v| v["stages"] == json!([PREVIOUS]))
            .and_then(|v| v["versionNumber"].as_u64());
        let versions = old
            .iter()
            .map(|v| {
                let seq = v["versionNumber"].as_u64().unwrap_or_default();
                let mut labels: Vec<String> = Vec::new();
                if v["stages"]
                    .as_array()
                    .is_some_and(|s| s.contains(&json!(CURRENT)))
                {
                    labels = vec![CURRENT.into(), LATEST.into()];
                } else if Some(seq) == previous {
                    labels = vec![PREVIOUS.into()];
                }
                Version {
                    id: seq.to_string(),
                    seq,
                    labels,
                    state: VersionState::Enabled,
                    payload: Some(json!({"content": v["x-mcle-content"]})),
                    created: parse_time(&v["timeCreated"]).unwrap_or_else(|| self.now()),
                    destroy_at: None,
                    destroyed: None,
                    meta: json!({"name": v["name"]}),
                }
            })
            .collect::<Vec<_>>();
        let next_seq = versions.iter().map(|v| v.seq).max().unwrap_or_default();
        let secret = Secret {
            versions,
            next_seq,
            deleted: None,
        };
        if self.versions.adopt(&ctx.sandbox, id, secret).is_ok() {
            for v in &old {
                if let Some(vid) = v["id"].as_str() {
                    let _ = self.ocids.delete(ctx, &OLD_VERSION, vid);
                }
            }
        }
    }

    /// Stores `content` (`SecretContentDetails`) as a new version at its stage.
    pub fn add(
        &self,
        ctx: &RequestContext,
        id: &str,
        content: &Value,
    ) -> Result<Version, CloudError> {
        if content["contentType"].as_str().unwrap_or("BASE64") != "BASE64" {
            return Err(ocid::invalid("secretContent.contentType must be BASE64."));
        }
        let Some(data) = content["content"].as_str() else {
            return Err(ocid::invalid("secretContent.content is required."));
        };
        let stage = content["stage"].as_str().unwrap_or(CURRENT);
        if stage != CURRENT && stage != PENDING {
            return Err(ocid::invalid(format!(
                "secretContent.stage must be CURRENT or PENDING, not {stage}."
            )));
        }
        let existing = self.versions(ctx, id);
        if let Some(name) = content["name"].as_str() {
            if existing.versions.iter().any(|v| v.meta["name"] == name) {
                return Err(ocid::conflict(format!(
                    "The secret already has a version named {name}."
                )));
            }
        }
        let new = NewVersion {
            id: None,
            payload: json!({"content": data}),
            labels: vec![LATEST.into(), stage.into()],
            meta: json!({"name": content["name"]}),
        };
        self.versions
            .add_version(&ctx.sandbox, id, new, Some(ROTATION))
            .map(|(v, _)| v)
            .map_err(engine_error)
    }

    /// Makes version `number` CURRENT; the old CURRENT becomes PREVIOUS.
    pub fn promote(&self, ctx: &RequestContext, id: &str, number: u64) -> Result<(), CloudError> {
        let s = self.versions(ctx, id);
        let n = number.to_string();
        let v = s
            .find(Selector::Id(&n))
            .filter(|v| v.state == VersionState::Enabled)
            .ok_or_else(|| ocid::not_found("SecretVersion", &n))?;
        let holder = s.find(Selector::Label(CURRENT)).map(|h| h.id.clone());
        let sb = &ctx.sandbox;
        self.versions
            .move_label(sb, id, CURRENT, holder.as_deref(), Some(&n), Some(ROTATION))
            .map_err(engine_error)?;
        if v.has(PENDING) {
            self.versions
                .move_label(sb, id, PENDING, Some(&n), None, None)
                .map_err(engine_error)?;
        }
        Ok(())
    }

    /// Schedules (`at` set) or cancels the deletion of one version.
    pub fn schedule_version_deletion(
        &self,
        ctx: &RequestContext,
        id: &str,
        number: &str,
        at: Option<OffsetDateTime>,
    ) -> Result<(), CloudError> {
        let s = self.versions(ctx, id);
        let v = s
            .find(Selector::Id(number))
            .filter(|v| v.state != VersionState::Destroyed)
            .ok_or_else(|| ocid::not_found("SecretVersion", number))?;
        let sb = &ctx.sandbox;
        match at {
            Some(_) if v.has(CURRENT) || v.has(PENDING) => Err(ocid::invalid(
                "A secret version in the CURRENT or PENDING stage cannot be deleted.",
            )),
            Some(t) => self
                .versions
                .destroy_version(sb, id, number, Some(t))
                .map(|_| ())
                .map_err(engine_error),
            None => self
                .versions
                .set_state(sb, id, number, VersionState::Enabled)
                .map(|_| ())
                .map_err(engine_error),
        }
    }

    /// The number of the version holding CURRENT.
    pub fn current_number(&self, ctx: &RequestContext, id: &str) -> Option<u64> {
        self.versions(ctx, id)
            .find(Selector::Label(CURRENT))
            .map(|v| v.seq)
    }
}

/// Versions that still exist, oldest first.
pub fn live(s: &Secret) -> impl DoubleEndedIterator<Item = &Version> {
    s.versions
        .iter()
        .filter(|v| v.state != VersionState::Destroyed)
}

pub fn stages(v: &Version) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = [CURRENT, PENDING, LATEST, PREVIOUS]
        .into_iter()
        .filter(|s| v.has(s))
        .collect();
    if ![CURRENT, PENDING, PREVIOUS].iter().any(|s| v.has(s)) {
        out.push("DEPRECATED");
    }
    out
}

/// A version picked by number, name or stage (CURRENT when none is given).
pub fn select<'a>(
    s: &'a Secret,
    number: Option<&str>,
    name: Option<&str>,
    stage: Option<&str>,
) -> Option<&'a Version> {
    let mut vs = live(s);
    match (number, name, stage) {
        (Some(n), _, _) => vs.find(|v| v.id == n),
        (_, Some(n), _) => vs.find(|v| v.meta["name"] == n),
        (_, _, Some("DEPRECATED")) => vs.rfind(|v| stages(v).contains(&"DEPRECATED")),
        (_, _, st) => {
            let st = st.unwrap_or(CURRENT);
            vs.find(|v| v.has(st))
        }
    }
}

fn time_of_deletion(v: &Version) -> Value {
    v.destroy_at.map_or(Value::Null, |t| json!(ts(t)))
}

/// `SecretVersion` / `SecretVersionSummary` of the management API.
pub fn version_summary(secret: &str, v: &Version) -> Value {
    json!({
        "secretId": secret,
        "versionNumber": v.seq,
        "name": v.meta["name"],
        "stages": stages(v),
        "contentType": "BASE64",
        "isContentAutoGenerated": false,
        "timeCreated": ts(v.created),
        "timeOfDeletion": time_of_deletion(v),
        "timeOfCurrentVersionExpiry": null,
    })
}

/// `SecretBundleVersionSummary` of the retrieval API.
pub fn bundle_summary(secret: &str, v: &Version) -> Value {
    json!({
        "secretId": secret,
        "versionNumber": v.seq,
        "versionName": v.meta["name"],
        "stages": stages(v),
        "timeCreated": ts(v.created),
        "timeOfDeletion": time_of_deletion(v),
        "timeOfExpiry": null,
    })
}

/// `SecretBundle`: the version's summary with its content.
pub fn bundle(secret: &Value, v: &Version) -> Value {
    let mut out = bundle_summary(secret["id"].as_str().unwrap_or_default(), v);
    out["metadata"] = secret["metadata"].clone();
    out["secretBundleContent"] = json!({
        "contentType": "BASE64",
        "content": v.payload.as_ref().map_or(Value::Null, |p| p["content"].clone()),
    });
    out
}

/// The deletion time a `ScheduleSecretDeletion` request asks for, or the default window.
pub fn deletion_time(body: &Value, now: OffsetDateTime) -> Result<OffsetDateTime, CloudError> {
    match &body["timeOfDeletion"] {
        Value::Null => Ok(now + Duration::days(DEFAULT_DELETION_DAYS)),
        v => parse_time(v).ok_or_else(|| ocid::invalid("timeOfDeletion must be an RFC 3339 time.")),
    }
}
