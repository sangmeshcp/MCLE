#![forbid(unsafe_code)]
//! Configuration values shared by every parameter and app-configuration facade: each item
//! keeps its revisions (value, content type, tags, facade fields), an ETag per revision,
//! version labels that name at most one revision each, a read-only lock, and soft delete.
//! Named snapshots freeze a set of revisions. Facades choose the item keys, filter lists
//! and map these results to their wire shapes and error codes.

use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Mutex;
use time::OffsetDateTime;

const NS: &str = "config";
const SNAPSHOTS: &str = "config-snapshots";

static WRITE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Revision {
    /// 1-based, per item.
    pub version: u64,
    pub value: String,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    #[serde(default)]
    pub labels: Vec<String>,
    pub etag: String,
    #[serde(with = "time::serde::rfc3339")]
    pub modified: OffsetDateTime,
    /// Facade-specific fields (type, key id, description, tier) stored with the revision.
    #[serde(default)]
    pub meta: Value,
}

impl Revision {
    pub fn has(&self, label: &str) -> bool {
        self.labels.iter().any(|l| l == label)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Retained revisions, oldest first.
    pub revisions: Vec<Revision>,
    pub next: u64,
    #[serde(default)]
    pub locked: bool,
    /// When the item was deleted; its revisions stay readable as history.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub deleted: Option<OffsetDateTime>,
}

#[derive(Clone, Copy, Debug)]
pub enum Selector<'a> {
    Latest,
    Version(u64),
    Label(&'a str),
    /// The revision current at that time.
    At(OffsetDateTime),
}

impl Item {
    pub fn live(&self) -> bool {
        self.deleted.is_none() && !self.revisions.is_empty()
    }

    /// The current revision of a live item.
    pub fn current(&self) -> Option<&Revision> {
        self.deleted
            .is_none()
            .then(|| self.revisions.last())
            .flatten()
    }

    pub fn find(&self, sel: Selector) -> Option<&Revision> {
        match sel {
            Selector::Latest => self.current(),
            Selector::Version(n) => self.revisions.iter().find(|r| r.version == n),
            Selector::Label(l) => self.revisions.iter().find(|r| r.has(l)),
            Selector::At(t) => {
                if self.deleted.is_some_and(|d| d <= t) {
                    return None;
                }
                self.revisions.iter().rev().find(|r| r.modified <= t)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precondition<'a> {
    Any,
    /// The current revision must have this ETag (`*`: the item must exist).
    IfMatch(&'a str),
    /// The current revision must not have this ETag (`*`: the item must not exist).
    IfNoneMatch(&'a str),
}

#[derive(Clone, Debug, Default)]
pub struct Put {
    pub value: String,
    pub content_type: Option<String>,
    pub tags: BTreeMap<String, String>,
    pub meta: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    NotFound,
    PreconditionFailed,
    Locked,
    NoSuchVersion,
    /// Dropping the oldest revision to stay within the history limit would drop a labelled one.
    HistoryFull,
    Exists,
    Store(String),
}

impl From<CloudError> for ConfigError {
    fn from(e: CloudError) -> Self {
        ConfigError::Store(e.message)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub items: Vec<(String, Revision)>,
    #[serde(with = "time::serde::rfc3339")]
    pub created: OffsetDateTime,
    pub etag: String,
    /// Facade-specific fields (status, filters, retention).
    #[serde(default)]
    pub meta: Value,
}

pub struct ConfigEngine {
    store: Store<Item>,
    snapshots: Store<Snapshot>,
    host: Host,
}

fn check(item: &Item, pre: Precondition) -> Result<(), ConfigError> {
    let etag = item.current().map(|r| r.etag.as_str());
    let ok = match pre {
        Precondition::Any => true,
        Precondition::IfMatch("*") => etag.is_some(),
        Precondition::IfMatch(e) => etag == Some(e),
        Precondition::IfNoneMatch("*") => etag.is_none(),
        Precondition::IfNoneMatch(e) => etag != Some(e),
    };
    ok.then_some(()).ok_or(ConfigError::PreconditionFailed)
}

impl ConfigEngine {
    pub fn new(host: &Host) -> Self {
        ConfigEngine {
            store: Store::new(host.state.clone(), NS),
            snapshots: Store::new(host.state.clone(), SNAPSHOTS),
            host: host.clone(),
        }
    }

    pub fn get(&self, sb: &SandboxId, key: &str) -> Option<Item> {
        self.store.get(sb, key)
    }

    fn update<R>(
        &self,
        sb: &SandboxId,
        key: &str,
        f: impl FnOnce(&mut Item, OffsetDateTime, &Host) -> Result<R, ConfigError>,
    ) -> Result<R, ConfigError> {
        let _g = WRITE.lock();
        let mut item = self.store.get(sb, key).unwrap_or_default();
        let r = f(&mut item, self.host.clock.now(), &self.host)?;
        self.store.put(sb, key, &item)?;
        Ok(r)
    }

    /// Writes a new revision. A deleted item starts again from its next version number.
    /// With `limit`, the oldest revisions are dropped to keep at most that many.
    pub fn put(
        &self,
        sb: &SandboxId,
        key: &str,
        new: Put,
        pre: Precondition,
        limit: Option<usize>,
    ) -> Result<Revision, ConfigError> {
        self.update(sb, key, |item, now, host| {
            check(item, pre)?;
            if item.locked && item.live() {
                return Err(ConfigError::Locked);
            }
            if let Some(n) = limit {
                let excess = (item.revisions.len() + 1).saturating_sub(n);
                if item
                    .revisions
                    .iter()
                    .take(excess)
                    .any(|r| !r.labels.is_empty())
                {
                    return Err(ConfigError::HistoryFull);
                }
                item.revisions.drain(..excess.min(item.revisions.len()));
            }
            item.next += 1;
            item.deleted = None;
            item.locked = false;
            let rev = Revision {
                version: item.next,
                value: new.value,
                content_type: new.content_type,
                tags: new.tags,
                labels: Vec::new(),
                etag: host.ids.hex(32),
                modified: now,
                meta: new.meta,
            };
            item.revisions.push(rev.clone());
            Ok(rev)
        })
    }

    /// Marks the item deleted and returns its last revision. History stays readable.
    pub fn delete(
        &self,
        sb: &SandboxId,
        key: &str,
        pre: Precondition,
    ) -> Result<Revision, ConfigError> {
        self.update(sb, key, |item, now, _| {
            let cur = item.current().cloned().ok_or(ConfigError::NotFound)?;
            check(item, pre)?;
            if item.locked {
                return Err(ConfigError::Locked);
            }
            item.deleted = Some(now);
            Ok(cur)
        })
    }

    /// Removes the item and all its history.
    pub fn purge(&self, sb: &SandboxId, key: &str) -> Option<Item> {
        let _g = WRITE.lock();
        self.store.delete(sb, key)
    }

    /// Sets the read-only lock. The current revision gets a new ETag and modification time.
    pub fn set_locked(
        &self,
        sb: &SandboxId,
        key: &str,
        locked: bool,
        pre: Precondition,
    ) -> Result<Revision, ConfigError> {
        self.update(sb, key, |item, now, host| {
            if !item.live() {
                return Err(ConfigError::NotFound);
            }
            check(item, pre)?;
            item.locked = locked;
            let cur = item.revisions.last_mut().ok_or(ConfigError::NotFound)?;
            cur.etag = host.ids.hex(32);
            cur.modified = now;
            Ok(cur.clone())
        })
    }

    /// Attaches `labels` to `version`, moving each from any other revision of the item.
    pub fn label(
        &self,
        sb: &SandboxId,
        key: &str,
        version: u64,
        labels: &[String],
    ) -> Result<Revision, ConfigError> {
        self.update(sb, key, |item, _, _| {
            if !item.revisions.iter().any(|r| r.version == version) {
                return Err(ConfigError::NoSuchVersion);
            }
            for r in &mut item.revisions {
                if r.version == version {
                    for l in labels {
                        if !r.has(l) {
                            r.labels.push(l.clone());
                        }
                    }
                } else {
                    r.labels.retain(|l| !labels.contains(l));
                }
            }
            item.find(Selector::Version(version))
                .cloned()
                .ok_or(ConfigError::NoSuchVersion)
        })
    }

    /// Removes `labels` from `version`; returns the labels that were removed.
    pub fn unlabel(
        &self,
        sb: &SandboxId,
        key: &str,
        version: u64,
        labels: &[String],
    ) -> Result<Vec<String>, ConfigError> {
        self.update(sb, key, |item, _, _| {
            let r = item
                .revisions
                .iter_mut()
                .find(|r| r.version == version)
                .ok_or(ConfigError::NoSuchVersion)?;
            let removed: Vec<String> = r
                .labels
                .iter()
                .filter(|l| labels.contains(l))
                .cloned()
                .collect();
            r.labels.retain(|l| !labels.contains(l));
            Ok(removed)
        })
    }

    /// Removes one revision; the others keep their version numbers.
    pub fn drop_version(
        &self,
        sb: &SandboxId,
        key: &str,
        version: u64,
    ) -> Result<Revision, ConfigError> {
        self.update(sb, key, |item, _, _| {
            let i = item
                .revisions
                .iter()
                .position(|r| r.version == version)
                .ok_or(ConfigError::NoSuchVersion)?;
            Ok(item.revisions.remove(i))
        })
    }

    /// Changes one revision in place; it keeps its version number and ETag.
    pub fn edit_version(
        &self,
        sb: &SandboxId,
        key: &str,
        version: u64,
        f: impl FnOnce(&mut Revision),
    ) -> Result<Revision, ConfigError> {
        self.update(sb, key, |item, _, _| {
            let r = item
                .revisions
                .iter_mut()
                .find(|r| r.version == version)
                .ok_or(ConfigError::NoSuchVersion)?;
            f(r);
            Ok(r.clone())
        })
    }

    /// Replaces the facade fields of the current revision without a new version.
    pub fn set_meta(
        &self,
        sb: &SandboxId,
        key: &str,
        f: impl FnOnce(&mut Revision),
    ) -> Result<Revision, ConfigError> {
        self.update(sb, key, |item, _, _| {
            if !item.live() {
                return Err(ConfigError::NotFound);
            }
            let cur = item.revisions.last_mut().ok_or(ConfigError::NotFound)?;
            f(cur);
            Ok(cur.clone())
        })
    }

    /// Live items whose key starts with `prefix`, in key order.
    pub fn list(&self, sb: &SandboxId, prefix: &str) -> Vec<(String, Item)> {
        self.list_all(sb, prefix)
            .into_iter()
            .filter(|(_, i)| i.live())
            .collect()
    }

    /// Every item under `prefix`, deleted ones included.
    pub fn list_all(&self, sb: &SandboxId, prefix: &str) -> Vec<(String, Item)> {
        let mut v = self.store.list(sb, prefix);
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    pub fn create_snapshot(
        &self,
        sb: &SandboxId,
        name: &str,
        items: Vec<(String, Revision)>,
        meta: Value,
    ) -> Result<Snapshot, ConfigError> {
        let _g = WRITE.lock();
        let snap = Snapshot {
            items,
            created: self.host.clock.now(),
            etag: self.host.ids.hex(32),
            meta,
        };
        if !self.snapshots.insert_new(sb, name, &snap)? {
            return Err(ConfigError::Exists);
        }
        Ok(snap)
    }

    pub fn snapshot(&self, sb: &SandboxId, name: &str) -> Option<Snapshot> {
        self.snapshots.get(sb, name)
    }

    pub fn snapshots(&self, sb: &SandboxId, prefix: &str) -> Vec<(String, Snapshot)> {
        let mut v = self.snapshots.list(sb, prefix);
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Changes a snapshot's facade fields; the snapshot gets a new ETag.
    pub fn update_snapshot(
        &self,
        sb: &SandboxId,
        name: &str,
        f: impl FnOnce(&mut Value),
    ) -> Result<Snapshot, ConfigError> {
        let _g = WRITE.lock();
        let mut s = self.snapshots.get(sb, name).ok_or(ConfigError::NotFound)?;
        f(&mut s.meta);
        s.etag = self.host.ids.hex(32);
        self.snapshots.put(sb, name, &s)?;
        Ok(s)
    }

    pub fn delete_snapshot(&self, sb: &SandboxId, name: &str) -> Option<Snapshot> {
        let _g = WRITE.lock();
        self.snapshots.delete(sb, name)
    }
}

/// Matches `name` against a filter where `*` stands for any run of characters and `\`
/// escapes the next character, as in Azure App Configuration key and label filters.
pub fn glob(filter: &str, name: &str) -> bool {
    // `None` is `*`; a lone trailing `\` stands for itself.
    let mut pattern = Vec::new();
    let mut chars = filter.chars();
    while let Some(c) = chars.next() {
        pattern.push(match c {
            '*' => None,
            '\\' => Some(chars.next().unwrap_or('\\')),
            c => Some(c),
        });
    }
    let name: Vec<char> = name.chars().collect();
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < name.len() {
        match pattern.get(pi) {
            Some(None) => {
                star = Some(pi);
                mark = ni;
                pi += 1;
            }
            Some(Some(c)) if *c == name[ni] => {
                pi += 1;
                ni += 1;
            }
            _ => match star {
                Some(at) => {
                    pi = at + 1;
                    mark += 1;
                    ni = mark;
                }
                None => return false,
            },
        }
    }
    pattern[pi..].iter().all(Option::is_none)
}

/// Splits a filter on unescaped commas.
pub fn split_filter(filter: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in filter.chars() {
        match c {
            ',' if !esc => out.push(String::new()),
            _ => {
                if let Some(last) = out.last_mut() {
                    last.push(c);
                }
            }
        }
        esc = c == '\\' && !esc;
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn engine() -> (ConfigEngine, Host) {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        (ConfigEngine::new(&host), host)
    }

    fn put(v: &str) -> Put {
        Put {
            value: v.into(),
            ..Default::default()
        }
    }

    #[test]
    fn revisions_and_preconditions() {
        let (e, host) = engine();
        let sb = SandboxId::default();
        let r1 = e
            .put(&sb, "k", put("a"), Precondition::IfNoneMatch("*"), None)
            .unwrap();
        assert_eq!(r1.version, 1);
        assert_eq!(
            e.put(&sb, "k", put("b"), Precondition::IfNoneMatch("*"), None),
            Err(ConfigError::PreconditionFailed)
        );
        assert_eq!(
            e.put(&sb, "k", put("b"), Precondition::IfMatch("nope"), None),
            Err(ConfigError::PreconditionFailed)
        );
        host.clock.advance(time::Duration::seconds(10));
        let r2 = e
            .put(&sb, "k", put("b"), Precondition::IfMatch(&r1.etag), None)
            .unwrap();
        assert_eq!(r2.version, 2);
        let item = e.get(&sb, "k").unwrap();
        assert_eq!(item.find(Selector::Version(1)).unwrap().value, "a");
        assert_eq!(item.find(Selector::At(r1.modified)).unwrap().value, "a");
        assert_eq!(item.current().unwrap().value, "b");
    }

    #[test]
    fn history_limit_and_labels() {
        let (e, _) = engine();
        let sb = SandboxId::default();
        for v in ["a", "b", "c"] {
            e.put(&sb, "k", put(v), Precondition::Any, Some(3)).unwrap();
        }
        e.label(&sb, "k", 1, &["prod".into()]).unwrap();
        assert_eq!(
            e.put(&sb, "k", put("d"), Precondition::Any, Some(3)),
            Err(ConfigError::HistoryFull)
        );
        e.label(&sb, "k", 2, &["prod".into()]).unwrap();
        e.put(&sb, "k", put("d"), Precondition::Any, Some(3))
            .unwrap();
        let item = e.get(&sb, "k").unwrap();
        assert_eq!(item.revisions.len(), 3);
        assert_eq!(item.find(Selector::Label("prod")).unwrap().version, 2);
        assert_eq!(
            e.unlabel(&sb, "k", 2, &["prod".into(), "x".into()])
                .unwrap(),
            vec!["prod"]
        );
        assert_eq!(e.label(&sb, "k", 9, &[]), Err(ConfigError::NoSuchVersion));
    }

    #[test]
    fn lock_delete_and_snapshots() {
        let (e, _) = engine();
        let sb = SandboxId::default();
        e.put(&sb, "k", put("a"), Precondition::Any, None).unwrap();
        e.set_locked(&sb, "k", true, Precondition::Any).unwrap();
        assert_eq!(
            e.put(&sb, "k", put("b"), Precondition::Any, None),
            Err(ConfigError::Locked)
        );
        assert_eq!(
            e.delete(&sb, "k", Precondition::Any),
            Err(ConfigError::Locked)
        );
        e.set_locked(&sb, "k", false, Precondition::Any).unwrap();
        e.delete(&sb, "k", Precondition::Any).unwrap();
        assert!(e.list(&sb, "").is_empty());
        assert_eq!(e.list_all(&sb, "").len(), 1);
        let r = e
            .put(&sb, "k", put("c"), Precondition::IfNoneMatch("*"), None)
            .unwrap();
        assert_eq!(r.version, 2);

        let items = vec![("k".to_string(), r)];
        e.create_snapshot(&sb, "s", items.clone(), json!({"status": "ready"}))
            .unwrap();
        assert_eq!(
            e.create_snapshot(&sb, "s", items, Value::Null),
            Err(ConfigError::Exists)
        );
        let s = e
            .update_snapshot(&sb, "s", |m| m["status"] = json!("archived"))
            .unwrap();
        assert_eq!(s.meta["status"], "archived");
        assert_eq!(e.snapshots(&sb, "").len(), 1);
    }

    #[test]
    fn filters() {
        assert!(glob("app*", "app:color"));
        assert!(glob("*", ""));
        assert!(!glob("app", "app2"));
        assert!(glob(r"a\*b", "a*b"));
        assert!(!glob(r"a\*b", "axb"));
        assert_eq!(split_filter(r"a,b\,c"), vec!["a", r"b\,c"]);
    }
}

#[cfg(test)]
mod glob_tests {
    use super::glob;

    #[test]
    fn many_stars_do_not_recurse() {
        assert!(!glob(&"*a".repeat(30_000), &"a".repeat(100)));
        assert!(glob("a*b\\*c", "axxb*c") && !glob("a*b\\*c", "axxbxc"));
        assert!(glob("*", "") && glob("a\\", "a\\") && !glob("a", "ab"));
    }
}
