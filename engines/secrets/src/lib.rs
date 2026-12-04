#![forbid(unsafe_code)]
//! Secret versions shared by every secrets facade: ordered versions with opaque payloads,
//! labels that name at most one version each, version states, scheduled destruction, and
//! soft delete with restore and purge. Facades keep the secret's own metadata (CRUD records)
//! and map these results to their wire shapes and error codes.

use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Mutex;
use time::{Duration, OffsetDateTime};

const NS: &str = "secrets";

static WRITE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionState {
    Enabled,
    Disabled,
    Destroyed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    /// 1-based creation order.
    pub seq: u64,
    pub labels: Vec<String>,
    pub state: VersionState,
    /// `None` once destroyed.
    pub payload: Option<Value>,
    #[serde(with = "time::serde::rfc3339")]
    pub created: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub destroy_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub destroyed: Option<OffsetDateTime>,
    /// Facade-specific fields (etags, checksums) stored with the version.
    #[serde(default)]
    pub meta: Value,
}

impl Version {
    pub fn has(&self, label: &str) -> bool {
        self.labels.iter().any(|l| l == label)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deletion {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub purge_at: OffsetDateTime,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Secret {
    pub versions: Vec<Version>,
    pub next_seq: u64,
    pub deleted: Option<Deletion>,
}

impl Secret {
    pub fn find(&self, sel: Selector) -> Option<&Version> {
        match sel {
            Selector::Id(id) => self.versions.iter().find(|v| v.id == id),
            Selector::Seq(n) => self.versions.iter().find(|v| v.seq == n),
            Selector::Label(l) => self.versions.iter().find(|v| v.has(l)),
            Selector::Latest => self.versions.iter().max_by_key(|v| v.seq),
            Selector::LatestEnabled => self
                .versions
                .iter()
                .filter(|v| v.state == VersionState::Enabled)
                .max_by_key(|v| v.seq),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Selector<'a> {
    Id(&'a str),
    Seq(u64),
    Label(&'a str),
    Latest,
    LatestEnabled,
}

/// Labels that move together: when `current` moves to a version, the version that held it
/// takes `previous` (AWSCURRENT/AWSPREVIOUS, OCI CURRENT/PREVIOUS).
#[derive(Clone, Copy, Debug)]
pub struct Rotation<'a> {
    pub current: &'a str,
    pub previous: &'a str,
}

pub struct NewVersion {
    /// Caller-chosen id (an idempotency token); `None` uses the sequence number.
    pub id: Option<String>,
    pub payload: Value,
    pub labels: Vec<String>,
    pub meta: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretsError {
    /// The id names an existing version with a different payload.
    VersionExists(String),
    NoSuchVersion,
    /// `move_label` was told the label is on `from`, but it is not.
    LabelNotOnVersion {
        label: String,
        version: String,
    },
    /// `move_label` would take the label from `holder` without being told to.
    LabelOnOtherVersion {
        label: String,
        holder: String,
    },
    Destroyed,
    Deleted,
    NotDeleted,
    Store(String),
}

impl From<CloudError> for SecretsError {
    fn from(e: CloudError) -> Self {
        SecretsError::Store(e.message)
    }
}

pub struct SecretsEngine {
    store: Store<Secret>,
    host: Host,
}

impl SecretsEngine {
    pub fn new(host: &Host) -> Self {
        SecretsEngine {
            store: Store::new(host.state.clone(), NS),
            host: host.clone(),
        }
    }

    /// The secret's versions with due scheduled destructions applied.
    pub fn get(&self, sb: &SandboxId, key: &str) -> Secret {
        let mut s = self.store.get(sb, key).unwrap_or_default();
        if self.settle(&mut s) {
            let _g = WRITE.lock();
            let _ = self.store.put(sb, key, &s);
        }
        s
    }

    fn settle(&self, s: &mut Secret) -> bool {
        let now = self.host.clock.now();
        let mut changed = false;
        for v in &mut s.versions {
            if v.destroy_at.is_some_and(|t| t <= now) {
                destroy(v, now);
                changed = true;
            }
        }
        changed
    }

    fn update<R>(
        &self,
        sb: &SandboxId,
        key: &str,
        f: impl FnOnce(&mut Secret, OffsetDateTime) -> Result<R, SecretsError>,
    ) -> Result<R, SecretsError> {
        let _g = WRITE.lock();
        let mut s = self.store.get(sb, key).unwrap_or_default();
        self.settle(&mut s);
        let r = f(&mut s, self.host.clock.now())?;
        self.store.put(sb, key, &s)?;
        Ok(r)
    }

    /// Stores `secret` for a key with no state yet (moving versions a facade kept elsewhere
    /// before this engine existed). Returns false and keeps the stored state otherwise.
    pub fn adopt(
        &self,
        sb: &SandboxId,
        key: &str,
        mut secret: Secret,
    ) -> Result<bool, SecretsError> {
        let _g = WRITE.lock();
        if self.store.get(sb, key).is_some() {
            return Ok(false);
        }
        secret.next_seq = secret.versions.iter().map(|v| v.seq).max().unwrap_or(0);
        Ok(self.store.insert_new(sb, key, &secret)?)
    }

    /// Adds a version, or returns the existing one when `id` repeats with the same payload
    /// (`false` in the tuple). Each label in `new.labels` leaves the version that had it.
    pub fn add_version(
        &self,
        sb: &SandboxId,
        key: &str,
        new: NewVersion,
        rotation: Option<Rotation>,
    ) -> Result<(Version, bool), SecretsError> {
        self.update(sb, key, |s, now| {
            if let Some(id) = &new.id {
                if let Some(v) = s.versions.iter().find(|v| &v.id == id) {
                    return if v.payload.as_ref() == Some(&new.payload) {
                        Ok((v.clone(), false))
                    } else {
                        Err(SecretsError::VersionExists(id.clone()))
                    };
                }
            }
            s.next_seq = s.next_seq.max(s.versions.len() as u64) + 1;
            let seq = s.next_seq;
            let id = new.id.unwrap_or_else(|| seq.to_string());
            s.versions.push(Version {
                id: id.clone(),
                seq,
                labels: Vec::new(),
                state: VersionState::Enabled,
                payload: Some(new.payload),
                created: now,
                destroy_at: None,
                destroyed: None,
                meta: new.meta,
            });
            for l in &new.labels {
                attach(s, l, &id, rotation);
            }
            let v = s.find(Selector::Id(&id)).cloned();
            v.map(|v| (v, true)).ok_or(SecretsError::NoSuchVersion)
        })
    }

    /// Moves `label` to `to` (or only removes it when `to` is `None`). When the label is on
    /// another version, `from` must name that version, unless `force` is set.
    pub fn move_label(
        &self,
        sb: &SandboxId,
        key: &str,
        label: &str,
        from: Option<&str>,
        to: Option<&str>,
        rotation: Option<Rotation>,
    ) -> Result<(), SecretsError> {
        self.update(sb, key, |s, _| {
            if let Some(f) = from {
                let v = s.find(Selector::Id(f)).ok_or(SecretsError::NoSuchVersion)?;
                if !v.has(label) {
                    return Err(SecretsError::LabelNotOnVersion {
                        label: label.into(),
                        version: f.into(),
                    });
                }
            }
            if let Some(t) = to {
                if s.find(Selector::Id(t)).is_none() {
                    return Err(SecretsError::NoSuchVersion);
                }
                if let Some(holder) = s.find(Selector::Label(label)) {
                    if holder.id != t && Some(holder.id.as_str()) != from {
                        return Err(SecretsError::LabelOnOtherVersion {
                            label: label.into(),
                            holder: holder.id.clone(),
                        });
                    }
                }
                attach(s, label, t, rotation);
            } else {
                for v in &mut s.versions {
                    if Some(v.id.as_str()) == from {
                        v.labels.retain(|l| l != label);
                    }
                }
            }
            Ok(())
        })
    }

    /// Replaces a version's labels; each label leaves any other version.
    pub fn set_labels(
        &self,
        sb: &SandboxId,
        key: &str,
        id: &str,
        labels: &[String],
    ) -> Result<Version, SecretsError> {
        self.update(sb, key, |s, _| {
            if s.find(Selector::Id(id)).is_none() {
                return Err(SecretsError::NoSuchVersion);
            }
            for v in &mut s.versions {
                if v.id == id {
                    v.labels.clear();
                }
            }
            for l in labels {
                attach(s, l, id, None);
            }
            s.find(Selector::Id(id))
                .cloned()
                .ok_or(SecretsError::NoSuchVersion)
        })
    }

    /// Enables or disables a version. A destroyed version stays destroyed; enabling cancels a
    /// scheduled destruction.
    pub fn set_state(
        &self,
        sb: &SandboxId,
        key: &str,
        id: &str,
        state: VersionState,
    ) -> Result<Version, SecretsError> {
        self.update(sb, key, |s, now| {
            let v = s
                .versions
                .iter_mut()
                .find(|v| v.id == id)
                .ok_or(SecretsError::NoSuchVersion)?;
            match state {
                VersionState::Destroyed => destroy(v, now),
                _ if v.state == VersionState::Destroyed => return Err(SecretsError::Destroyed),
                st => {
                    v.state = st;
                    if st == VersionState::Enabled {
                        v.destroy_at = None;
                    }
                }
            }
            Ok(v.clone())
        })
    }

    /// Destroys a version now, or disables it and destroys it at `at`.
    pub fn destroy_version(
        &self,
        sb: &SandboxId,
        key: &str,
        id: &str,
        at: Option<OffsetDateTime>,
    ) -> Result<Version, SecretsError> {
        self.update(sb, key, |s, now| {
            let v = s
                .versions
                .iter_mut()
                .find(|v| v.id == id)
                .ok_or(SecretsError::NoSuchVersion)?;
            if v.state == VersionState::Destroyed {
                return Err(SecretsError::Destroyed);
            }
            match at.filter(|t| *t > now) {
                Some(t) => {
                    v.state = VersionState::Disabled;
                    v.destroy_at = Some(t);
                }
                None => destroy(v, now),
            }
            Ok(v.clone())
        })
    }

    /// Merges facade fields into a version's `meta`.
    pub fn set_meta(
        &self,
        sb: &SandboxId,
        key: &str,
        id: &str,
        meta: Value,
    ) -> Result<Version, SecretsError> {
        self.update(sb, key, |s, _| {
            let v = s
                .versions
                .iter_mut()
                .find(|v| v.id == id)
                .ok_or(SecretsError::NoSuchVersion)?;
            match (&mut v.meta, meta) {
                (Value::Object(m), Value::Object(n)) => m.extend(n),
                (m, n) => *m = n,
            }
            Ok(v.clone())
        })
    }

    /// Marks the secret deleted for `window`; versions stay but facades refuse access.
    pub fn schedule_deletion(
        &self,
        sb: &SandboxId,
        key: &str,
        window: Duration,
    ) -> Result<Deletion, SecretsError> {
        self.update(sb, key, |s, now| {
            let d = Deletion {
                at: now,
                purge_at: now + window,
            };
            s.deleted = Some(d);
            Ok(d)
        })
    }

    pub fn restore(&self, sb: &SandboxId, key: &str) -> Result<(), SecretsError> {
        self.update(sb, key, |s, _| {
            s.deleted.take().map(|_| ()).ok_or(SecretsError::NotDeleted)
        })
    }

    /// Whether the secret's deletion window has passed; the facade then purges it.
    pub fn purge_due(&self, sb: &SandboxId, key: &str) -> bool {
        let now = self.host.clock.now();
        self.store
            .get(sb, key)
            .and_then(|s| s.deleted)
            .is_some_and(|d| d.purge_at <= now)
    }

    /// Removes the secret and all its versions.
    pub fn purge(&self, sb: &SandboxId, key: &str) {
        let _g = WRITE.lock();
        self.store.delete(sb, key);
    }

    /// Every stored secret key under `prefix`.
    pub fn keys(&self, sb: &SandboxId, prefix: &str) -> Vec<String> {
        self.store
            .list(sb, prefix)
            .into_iter()
            .map(|(k, _)| k)
            .collect()
    }
}

fn destroy(v: &mut Version, now: OffsetDateTime) {
    v.state = VersionState::Destroyed;
    v.payload = None;
    v.destroy_at = None;
    v.destroyed = Some(now);
    v.labels.clear();
}

fn attach(s: &mut Secret, label: &str, to: &str, rotation: Option<Rotation>) {
    let old = s
        .find(Selector::Label(label))
        .map(|v| v.id.clone())
        .filter(|id| id != to);
    for v in &mut s.versions {
        if v.id == to {
            if !v.has(label) {
                v.labels.push(label.to_string());
            }
        } else {
            v.labels.retain(|l| l != label);
        }
    }
    if let (Some(r), Some(old)) = (rotation, old) {
        if r.current == label {
            attach(s, r.previous, &old, None);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const ROT: Rotation = Rotation {
        current: "CUR",
        previous: "PREV",
    };

    fn engine() -> (SecretsEngine, Host) {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        (SecretsEngine::new(&host), host)
    }

    fn add(
        e: &SecretsEngine,
        id: Option<&str>,
        data: &str,
        labels: &[&str],
    ) -> Result<(Version, bool), SecretsError> {
        e.add_version(
            &SandboxId::default(),
            "s",
            NewVersion {
                id: id.map(str::to_string),
                payload: json!(data),
                labels: labels.iter().map(|l| l.to_string()).collect(),
                meta: Value::Null,
            },
            Some(ROT),
        )
    }

    fn labels(e: &SecretsEngine) -> Vec<(String, Vec<String>)> {
        e.get(&SandboxId::default(), "s")
            .versions
            .into_iter()
            .map(|v| (v.id, v.labels))
            .collect()
    }

    #[test]
    fn versions_rotate_current_and_previous() {
        let (e, _) = engine();
        assert_eq!(add(&e, None, "a", &["CUR"]).unwrap().0.id, "1");
        add(&e, None, "b", &["CUR"]).unwrap();
        add(&e, None, "c", &["CUR"]).unwrap();
        assert_eq!(
            labels(&e),
            vec![
                ("1".into(), vec![]),
                ("2".into(), vec!["PREV".into()]),
                ("3".into(), vec!["CUR".into()])
            ]
        );
        let s = e.get(&SandboxId::default(), "s");
        assert_eq!(
            s.find(Selector::Label("CUR")).unwrap().payload,
            Some(json!("c"))
        );
        assert_eq!(s.find(Selector::Seq(1)).unwrap().payload, Some(json!("a")));
    }

    #[test]
    fn ids_are_idempotency_tokens() {
        let (e, _) = engine();
        assert!(add(&e, Some("t1"), "a", &["CUR"]).unwrap().1);
        assert!(!add(&e, Some("t1"), "a", &["CUR"]).unwrap().1);
        assert_eq!(
            add(&e, Some("t1"), "other", &["CUR"]),
            Err(SecretsError::VersionExists("t1".into()))
        );
        assert_eq!(e.get(&SandboxId::default(), "s").versions.len(), 1);
    }

    #[test]
    fn moving_a_label_needs_its_holder() {
        let (e, _) = engine();
        let sb = SandboxId::default();
        add(&e, None, "a", &["CUR"]).unwrap();
        add(&e, None, "b", &[]).unwrap();
        assert!(matches!(
            e.move_label(&sb, "s", "CUR", None, Some("2"), Some(ROT)),
            Err(SecretsError::LabelOnOtherVersion { .. })
        ));
        assert!(matches!(
            e.move_label(&sb, "s", "CUR", Some("2"), Some("1"), Some(ROT)),
            Err(SecretsError::LabelNotOnVersion { .. })
        ));
        e.move_label(&sb, "s", "CUR", Some("1"), Some("2"), Some(ROT))
            .unwrap();
        assert_eq!(
            labels(&e),
            vec![
                ("1".into(), vec!["PREV".into()]),
                ("2".into(), vec!["CUR".into()])
            ]
        );
        e.move_label(&sb, "s", "PREV", Some("1"), None, None)
            .unwrap();
        assert_eq!(labels(&e)[0].1, Vec::<String>::new());
    }

    #[test]
    fn states_and_scheduled_destruction() {
        let (e, host) = engine();
        let sb = SandboxId::default();
        add(&e, None, "a", &[]).unwrap();
        add(&e, None, "b", &[]).unwrap();
        e.set_state(&sb, "s", "2", VersionState::Disabled).unwrap();
        let s = e.get(&sb, "s");
        assert_eq!(s.find(Selector::Latest).unwrap().id, "2");
        assert_eq!(s.find(Selector::LatestEnabled).unwrap().id, "1");

        let later = host.clock.now() + Duration::hours(1);
        let v = e.destroy_version(&sb, "s", "1", Some(later)).unwrap();
        assert_eq!(
            (v.state, v.destroy_at),
            (VersionState::Disabled, Some(later))
        );
        e.set_state(&sb, "s", "1", VersionState::Enabled).unwrap();
        assert_eq!(e.get(&sb, "s").versions[0].destroy_at, None);

        let v = e.destroy_version(&sb, "s", "1", None).unwrap();
        assert_eq!((v.state, v.payload), (VersionState::Destroyed, None));
        assert_eq!(
            e.set_state(&sb, "s", "1", VersionState::Enabled),
            Err(SecretsError::Destroyed)
        );
    }

    #[test]
    fn scheduled_destruction_happens_when_due() {
        let (e, host) = engine();
        let sb = SandboxId::default();
        add(&e, None, "a", &[]).unwrap();
        let past = host.clock.now() - Duration::seconds(1);
        e.update(&sb, "s", |s, _| {
            s.versions[0].state = VersionState::Disabled;
            s.versions[0].destroy_at = Some(past);
            Ok(())
        })
        .unwrap();
        assert_eq!(e.get(&sb, "s").versions[0].state, VersionState::Destroyed);
    }

    #[test]
    fn soft_delete_restore_and_purge() {
        let (e, _) = engine();
        let sb = SandboxId::default();
        add(&e, None, "a", &["CUR"]).unwrap();
        assert_eq!(e.restore(&sb, "s"), Err(SecretsError::NotDeleted));
        e.schedule_deletion(&sb, "s", Duration::days(7)).unwrap();
        assert!(e.get(&sb, "s").deleted.is_some() && !e.purge_due(&sb, "s"));
        e.restore(&sb, "s").unwrap();
        assert!(e.get(&sb, "s").deleted.is_none());

        e.schedule_deletion(&sb, "s", Duration::ZERO).unwrap();
        assert!(e.purge_due(&sb, "s"));
        e.purge(&sb, "s");
        assert_eq!(e.get(&sb, "s"), Secret::default());
    }
}
