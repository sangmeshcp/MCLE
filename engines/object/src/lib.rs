#![forbid(unsafe_code)]
//! Objects shared by every object storage facade: versions and delete markers under each
//! bucket's versioning mode, ordered listings with prefixes and delimiters, multipart uploads,
//! and the conditional-request and byte-range rules. Facades keep bucket metadata (CRUD
//! records), compute their own ETags and map these results to their wire shapes.

use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Mutex;
use time::OffsetDateTime;

const OBJECTS: &str = "objects";
const UPLOADS: &str = "object-uploads";
/// Separates the facade's bucket key from the object key in store keys; never part of either.
const SEP: char = '\u{0}';
/// The version id of objects written while versioning is off or suspended.
pub const NULL_VERSION: &str = "null";

static WRITE: Mutex<()> = Mutex::new(());

mod lifecycle;
pub use lifecycle::{Candidate, Expired};

mod b64 {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD
            .decode(s)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Versioning {
    /// Never enabled: one version per key, id `null`, deletes remove it.
    #[default]
    Unversioned,
    Enabled,
    /// Writes replace the `null` version and keep the others.
    Suspended,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    pub delete_marker: bool,
    pub etag: String,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
    #[serde(with = "time::serde::rfc3339")]
    pub modified: OffsetDateTime,
    /// Sizes of the parts of an object written by a multipart upload, in order.
    #[serde(default)]
    pub parts: Vec<u64>,
    /// Facade fields kept with the version: content type, user metadata, tags, storage class.
    #[serde(default)]
    pub meta: Value,
}

impl Version {
    pub fn size(&self) -> u64 {
        self.data.len() as u64
    }

    /// Byte range `[start, end]` of part `n` (1-based).
    pub fn part_range(&self, n: usize) -> Option<(u64, u64)> {
        let size = *self.parts.get(n.checked_sub(1)?)?;
        let start: u64 = self.parts[..n - 1].iter().sum();
        Some((start, (start + size).saturating_sub(1)))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Oldest first.
    pub versions: Vec<Version>,
}

impl Entry {
    pub fn latest(&self) -> Option<&Version> {
        self.versions.last()
    }
}

#[derive(Default)]
pub struct NewObject {
    pub data: Vec<u8>,
    pub etag: String,
    pub meta: Value,
    pub parts: Vec<u64>,
    /// The version id to use instead of the engine's (Cloud Storage generations).
    pub id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ObjectError {
    NoSuchKey,
    NoSuchVersion,
    /// The current version, or the version asked for, is a delete marker.
    DeleteMarker(String),
    Precondition(Precondition),
    NoSuchUpload,
    /// A part named in the completion is missing or its ETag differs.
    InvalidPart(u32),
    InvalidPartOrder,
    /// A part other than the last is smaller than the facade's minimum.
    EntityTooSmall(u32),
    Store(String),
}

impl From<CloudError> for ObjectError {
    fn from(e: CloudError) -> Self {
        ObjectError::Store(e.message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precondition {
    /// 412 Precondition Failed.
    Failed,
    /// 304 Not Modified (reads only).
    NotModified,
}

/// HTTP conditional request headers (RFC 9110 §13), as S3, Blob, GCS and OCI apply them.
#[derive(Clone, Debug, Default)]
pub struct Conditions {
    pub if_match: Option<String>,
    pub if_none_match: Option<String>,
    pub if_modified_since: Option<OffsetDateTime>,
    pub if_unmodified_since: Option<OffsetDateTime>,
}

fn etag_matches(list: &str, etag: &str) -> bool {
    let bare = |s: &str| {
        s.trim()
            .trim_start_matches("W/")
            .trim_matches('"')
            .to_string()
    };
    let etag = bare(etag);
    list.split(',').any(|c| c.trim() == "*" || bare(c) == etag)
}

impl Conditions {
    pub fn is_empty(&self) -> bool {
        self.if_match.is_none()
            && self.if_none_match.is_none()
            && self.if_modified_since.is_none()
            && self.if_unmodified_since.is_none()
    }

    /// Evaluates against the current version (`None` when the object does not exist). `read`
    /// is true for GET and HEAD: a failed `If-None-Match` or `If-Modified-Since` is then
    /// `NotModified` rather than `Failed`.
    pub fn check(&self, current: Option<&Version>, read: bool) -> Result<(), Precondition> {
        let current = current.filter(|v| !v.delete_marker);
        // Last-Modified has second precision on the wire.
        let modified = current.map(|v| v.modified.replace_nanosecond(0).unwrap_or(v.modified));
        if let Some(m) = &self.if_match {
            match current {
                Some(v) if etag_matches(m, &v.etag) => {}
                _ => return Err(Precondition::Failed),
            }
        } else if let (Some(since), Some(m)) = (self.if_unmodified_since, modified) {
            if m > since {
                return Err(Precondition::Failed);
            }
        }
        let not_modified = if read {
            Precondition::NotModified
        } else {
            Precondition::Failed
        };
        if let Some(n) = &self.if_none_match {
            if current.is_some_and(|v| etag_matches(n, &v.etag)) {
                return Err(not_modified);
            }
        } else if let (Some(since), Some(m), true) = (self.if_modified_since, modified, read) {
            if m <= since {
                return Err(Precondition::NotModified);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsatisfiable;

/// Parses a single `bytes=` range into an inclusive `[start, end]` within `size`. `Ok(None)`
/// means the whole object: no header, or a form the facade should ignore (several ranges,
/// another unit).
pub fn parse_range(header: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, Unsatisfiable> {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((a, b)) = spec.split_once('-') else {
        return Ok(None);
    };
    let (a, b) = (a.trim(), b.trim());
    let range = if a.is_empty() {
        let n: u64 = b.parse().map_err(|_| Unsatisfiable)?;
        if n == 0 || size == 0 {
            return Err(Unsatisfiable);
        }
        (size.saturating_sub(n), size - 1)
    } else {
        let start: u64 = a.parse().map_err(|_| Unsatisfiable)?;
        if start >= size {
            return Err(Unsatisfiable);
        }
        let end = if b.is_empty() {
            size - 1
        } else {
            let e: u64 = b.parse().map_err(|_| Unsatisfiable)?;
            if e < start {
                return Ok(None);
            }
            e.min(size - 1)
        };
        (start, end)
    };
    Ok(Some(range))
}

#[derive(Clone, Debug, Default)]
pub struct ListQuery<'a> {
    pub prefix: &'a str,
    pub delimiter: Option<&'a str>,
    /// Return keys (and common prefixes) after this one.
    pub after: Option<&'a str>,
    /// For version listings: with `after`, continue after this version of that key.
    pub after_version: Option<&'a str>,
    pub max: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub key: String,
    pub version: Version,
    /// The key's current version (or delete marker).
    pub latest: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    /// Current versions (object listings) or every version, newest first per key (version
    /// listings).
    pub items: Vec<Listed>,
    pub prefixes: Vec<String>,
    pub truncated: bool,
    /// The last key or common prefix returned, to continue from.
    pub next: Option<String>,
    pub next_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub number: u32,
    pub etag: String,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
    #[serde(with = "time::serde::rfc3339")]
    pub modified: OffsetDateTime,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Upload {
    pub id: String,
    pub key: String,
    #[serde(with = "time::serde::rfc3339")]
    pub initiated: OffsetDateTime,
    pub meta: Value,
    pub parts: BTreeMap<u32, Part>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleted {
    /// The version removed, or of the delete marker created.
    pub version: Option<String>,
    /// A delete marker was created, or the version removed was one.
    pub delete_marker: bool,
}

pub struct ObjectEngine {
    objects: Store<Entry>,
    uploads: Store<Upload>,
    host: Host,
}

fn store_key(bucket: &str, key: &str) -> String {
    format!("{bucket}{SEP}{key}")
}

fn bucket_prefix(bucket: &str) -> String {
    format!("{bucket}{SEP}")
}

/// The common prefix `key` rolls up to under `prefix` and `delimiter`, if any.
fn rollup<'k>(key: &'k str, prefix: &str, delimiter: Option<&str>) -> Option<&'k str> {
    let d = delimiter.filter(|d| !d.is_empty())?;
    let rest = &key[prefix.len()..];
    rest.find(d).map(|i| &key[..prefix.len() + i + d.len()])
}

impl ObjectEngine {
    pub fn new(host: &Host) -> Self {
        ObjectEngine {
            objects: Store::new(host.state.clone(), OBJECTS),
            uploads: Store::new(host.state.clone(), UPLOADS),
            host: host.clone(),
        }
    }

    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    fn version_id(&self) -> String {
        self.host.ids.alnum(32)
    }

    pub fn entry(&self, sb: &SandboxId, bucket: &str, key: &str) -> Option<Entry> {
        self.objects.get(sb, &store_key(bucket, key))
    }

    /// The current version, or version `id`.
    pub fn get(
        &self,
        sb: &SandboxId,
        bucket: &str,
        key: &str,
        id: Option<&str>,
    ) -> Result<Version, ObjectError> {
        let entry = self.entry(sb, bucket, key);
        let v = match id {
            None => entry
                .as_ref()
                .and_then(Entry::latest)
                .ok_or(ObjectError::NoSuchKey)?,
            Some(id) => entry
                .as_ref()
                .and_then(|e| e.versions.iter().find(|v| v.id == id))
                .ok_or(ObjectError::NoSuchVersion)?,
        };
        if v.delete_marker {
            return Err(ObjectError::DeleteMarker(v.id.clone()));
        }
        Ok(v.clone())
    }

    /// Writes a new current version. `conditions` are checked against the current version
    /// under the same lock, so `If-None-Match: *` creates at most once.
    pub fn put(
        &self,
        sb: &SandboxId,
        bucket: &str,
        key: &str,
        obj: NewObject,
        versioning: Versioning,
        conditions: &Conditions,
    ) -> Result<Version, ObjectError> {
        let _g = WRITE.lock();
        let k = store_key(bucket, key);
        let mut entry = self.objects.get(sb, &k).unwrap_or_default();
        conditions
            .check(entry.latest(), false)
            .map_err(ObjectError::Precondition)?;
        let id = obj.id.unwrap_or_else(|| match versioning {
            Versioning::Enabled => self.version_id(),
            _ => NULL_VERSION.to_string(),
        });
        let v = Version {
            id,
            delete_marker: false,
            etag: obj.etag,
            data: obj.data,
            modified: self.now(),
            parts: obj.parts,
            meta: obj.meta,
        };
        self.push(&mut entry, v.clone(), versioning);
        self.objects.put(sb, &k, &entry)?;
        Ok(v)
    }

    fn push(&self, entry: &mut Entry, v: Version, versioning: Versioning) {
        match versioning {
            Versioning::Unversioned => entry.versions.clear(),
            Versioning::Suspended => entry.versions.retain(|x| x.id != NULL_VERSION),
            Versioning::Enabled => {}
        }
        entry.versions.push(v);
    }

    /// Deletes version `id`, or (without one) the object under the bucket's versioning: removed
    /// when unversioned, hidden behind a new delete marker otherwise.
    pub fn delete(
        &self,
        sb: &SandboxId,
        bucket: &str,
        key: &str,
        id: Option<&str>,
        versioning: Versioning,
    ) -> Result<Deleted, ObjectError> {
        let _g = WRITE.lock();
        let k = store_key(bucket, key);
        let mut entry = self.objects.get(sb, &k).unwrap_or_default();
        let out = match id {
            Some(id) => {
                let Some(i) = entry.versions.iter().position(|v| v.id == id) else {
                    // Deleting a missing version succeeds, as S3 does.
                    return Ok(Deleted {
                        version: Some(id.to_string()),
                        delete_marker: false,
                    });
                };
                let v = entry.versions.remove(i);
                Deleted {
                    version: Some(v.id),
                    delete_marker: v.delete_marker,
                }
            }
            None if versioning == Versioning::Unversioned => {
                entry.versions.clear();
                Deleted {
                    version: None,
                    delete_marker: false,
                }
            }
            None => {
                let marker = Version {
                    id: if versioning == Versioning::Enabled {
                        self.version_id()
                    } else {
                        NULL_VERSION.to_string()
                    },
                    delete_marker: true,
                    etag: String::new(),
                    data: Vec::new(),
                    modified: self.now(),
                    parts: Vec::new(),
                    meta: Value::Null,
                };
                let id = marker.id.clone();
                self.push(&mut entry, marker, versioning);
                Deleted {
                    version: Some(id),
                    delete_marker: true,
                }
            }
        };
        if entry.versions.is_empty() {
            self.objects.delete(sb, &k);
        } else {
            self.objects.put(sb, &k, &entry)?;
        }
        Ok(out)
    }

    /// Changes the facade fields of the current version, or of version `id`.
    pub fn update_meta(
        &self,
        sb: &SandboxId,
        bucket: &str,
        key: &str,
        id: Option<&str>,
        f: impl FnOnce(&mut Value),
    ) -> Result<Version, ObjectError> {
        let _g = WRITE.lock();
        let k = store_key(bucket, key);
        let mut entry = self.objects.get(sb, &k).ok_or(match id {
            Some(_) => ObjectError::NoSuchVersion,
            None => ObjectError::NoSuchKey,
        })?;
        let v = match id {
            Some(id) => entry
                .versions
                .iter_mut()
                .find(|v| v.id == id)
                .ok_or(ObjectError::NoSuchVersion)?,
            None => entry.versions.last_mut().ok_or(ObjectError::NoSuchKey)?,
        };
        if v.delete_marker {
            return Err(ObjectError::DeleteMarker(v.id.clone()));
        }
        f(&mut v.meta);
        let out = v.clone();
        self.objects.put(sb, &k, &entry)?;
        Ok(out)
    }

    fn entries(&self, sb: &SandboxId, bucket: &str) -> Vec<(String, Entry)> {
        let p = bucket_prefix(bucket);
        let mut all: Vec<(String, Entry)> = self
            .objects
            .list(sb, &p)
            .into_iter()
            .map(|(k, e)| (k[p.len()..].to_string(), e))
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    /// Whether the bucket holds no versions, delete markers included.
    pub fn is_empty(&self, sb: &SandboxId, bucket: &str) -> bool {
        self.objects.list(sb, &bucket_prefix(bucket)).is_empty()
    }

    /// Removes every object, version and upload in the bucket.
    pub fn purge(&self, sb: &SandboxId, bucket: &str) {
        let _g = WRITE.lock();
        for (k, _) in self.objects.list(sb, &bucket_prefix(bucket)) {
            self.objects.delete(sb, &k);
        }
        for (k, _) in self.uploads.list(sb, &bucket_prefix(bucket)) {
            self.uploads.delete(sb, &k);
        }
    }

    /// Current versions in key order, with keys under a delimiter rolled up into common
    /// prefixes. Each object and each common prefix counts toward `max`.
    pub fn list(&self, sb: &SandboxId, bucket: &str, q: &ListQuery) -> Listing {
        let rows = self
            .entries(sb, bucket)
            .into_iter()
            .filter_map(|(k, e)| {
                let v = e.latest().filter(|v| !v.delete_marker)?.clone();
                Some((k, vec![v]))
            })
            .collect();
        self.page(rows, q, false)
    }

    /// Every version and delete marker, keys in order and versions newest first.
    pub fn list_versions(&self, sb: &SandboxId, bucket: &str, q: &ListQuery) -> Listing {
        let rows = self
            .entries(sb, bucket)
            .into_iter()
            .map(|(k, e)| (k, e.versions.into_iter().rev().collect()))
            .collect();
        self.page(rows, q, true)
    }

    fn page(&self, rows: Vec<(String, Vec<Version>)>, q: &ListQuery, versions: bool) -> Listing {
        let mut out = Listing::default();
        let max = if q.max == 0 { 1000 } else { q.max };
        let mut count = 0;
        let after_prefix = q
            .after
            .filter(|a| rollup(a, q.prefix, q.delimiter) == Some(*a) && a.starts_with(q.prefix));
        for (key, vs) in rows {
            if !key.starts_with(q.prefix) {
                continue;
            }
            if let Some(a) = q.after {
                let same_key_resume = versions && key == a && q.after_version.is_some();
                if (key.as_str() < a || (key == a && !same_key_resume))
                    || after_prefix.is_some_and(|p| key.starts_with(p))
                {
                    continue;
                }
            }
            if let Some(p) = rollup(&key, q.prefix, q.delimiter) {
                if out.prefixes.last().map(String::as_str) == Some(p) {
                    continue;
                }
                if count == max {
                    out.truncated = true;
                    break;
                }
                out.prefixes.push(p.to_string());
                out.next = Some(p.to_string());
                out.next_version = None;
                count += 1;
                continue;
            }
            let mut skipping =
                versions && q.after == Some(key.as_str()) && q.after_version.is_some();
            for (i, v) in vs.into_iter().enumerate() {
                if skipping {
                    if Some(v.id.as_str()) == q.after_version {
                        skipping = false;
                    }
                    continue;
                }
                if count == max {
                    out.truncated = true;
                    return out;
                }
                out.next = Some(key.clone());
                out.next_version = Some(v.id.clone());
                out.items.push(Listed {
                    key: key.clone(),
                    version: v,
                    latest: i == 0,
                });
                count += 1;
            }
        }
        out
    }

    pub fn create_upload(
        &self,
        sb: &SandboxId,
        bucket: &str,
        key: &str,
        meta: Value,
    ) -> Result<Upload, ObjectError> {
        let up = Upload {
            id: self.host.ids.alnum(64),
            key: key.to_string(),
            initiated: self.now(),
            meta,
            parts: BTreeMap::new(),
        };
        self.uploads.put(sb, &store_key(bucket, &up.id), &up)?;
        Ok(up)
    }

    pub fn upload(&self, sb: &SandboxId, bucket: &str, id: &str) -> Result<Upload, ObjectError> {
        self.uploads
            .get(sb, &store_key(bucket, id))
            .ok_or(ObjectError::NoSuchUpload)
    }

    /// In-progress uploads, by key and then initiation time.
    pub fn uploads(&self, sb: &SandboxId, bucket: &str) -> Vec<Upload> {
        let mut all: Vec<Upload> = self
            .uploads
            .list(sb, &bucket_prefix(bucket))
            .into_iter()
            .map(|(_, u)| u)
            .collect();
        all.sort_by(|a, b| (&a.key, a.initiated).cmp(&(&b.key, b.initiated)));
        all
    }

    /// Stores part `number`, replacing an earlier upload of the same number.
    pub fn put_part(
        &self,
        sb: &SandboxId,
        bucket: &str,
        id: &str,
        number: u32,
        data: Vec<u8>,
        etag: String,
    ) -> Result<Part, ObjectError> {
        let _g = WRITE.lock();
        let k = store_key(bucket, id);
        let mut up = self.uploads.get(sb, &k).ok_or(ObjectError::NoSuchUpload)?;
        let part = Part {
            number,
            etag,
            data,
            modified: self.now(),
        };
        up.parts.insert(number, part.clone());
        self.uploads.put(sb, &k, &up)?;
        Ok(part)
    }

    pub fn abort_upload(&self, sb: &SandboxId, bucket: &str, id: &str) -> Result<(), ObjectError> {
        let _g = WRITE.lock();
        self.uploads
            .delete(sb, &store_key(bucket, id))
            .map(|_| ())
            .ok_or(ObjectError::NoSuchUpload)
    }

    /// Joins the named parts, in ascending order, into a new current version and ends the
    /// upload. Every part but the last must be at least `min_part` bytes. `etag` computes the
    /// object's ETag from the parts used.
    #[allow(clippy::too_many_arguments)]
    pub fn complete_upload(
        &self,
        sb: &SandboxId,
        bucket: &str,
        id: &str,
        chosen: &[(u32, String)],
        min_part: u64,
        etag: impl FnOnce(&[&Part]) -> String,
        versioning: Versioning,
    ) -> Result<Version, ObjectError> {
        let up = self.upload(sb, bucket, id)?;
        if chosen.windows(2).any(|w| w[0].0 >= w[1].0) {
            return Err(ObjectError::InvalidPartOrder);
        }
        let mut parts = Vec::with_capacity(chosen.len());
        for (n, tag) in chosen {
            match up.parts.get(n) {
                Some(p) if etag_matches(tag, &p.etag) => parts.push(p),
                _ => return Err(ObjectError::InvalidPart(*n)),
            }
        }
        if let Some(small) = parts
            .iter()
            .take(parts.len().saturating_sub(1))
            .find(|p| (p.data.len() as u64) < min_part)
        {
            return Err(ObjectError::EntityTooSmall(small.number));
        }
        let obj = NewObject {
            data: parts.iter().flat_map(|p| p.data.iter().copied()).collect(),
            etag: etag(&parts),
            meta: up.meta.clone(),
            parts: parts.iter().map(|p| p.data.len() as u64).collect(),
            id: None,
        };
        let v = self.put(sb, bucket, &up.key, obj, versioning, &Conditions::default())?;
        let _g = WRITE.lock();
        self.uploads.delete(sb, &store_key(bucket, id));
        Ok(v)
    }

    /// Stores an entry for a key with no state yet (objects a facade kept elsewhere before
    /// this engine existed). Returns false and keeps the stored entry otherwise.
    pub fn adopt(
        &self,
        sb: &SandboxId,
        bucket: &str,
        key: &str,
        entry: &Entry,
    ) -> Result<bool, ObjectError> {
        let _g = WRITE.lock();
        Ok(self
            .objects
            .insert_new(sb, &store_key(bucket, key), entry)?)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use time::Duration;

    const B: &str = "acct/bucket";

    fn engine() -> (ObjectEngine, Host) {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        (ObjectEngine::new(&host), host)
    }

    fn sb() -> SandboxId {
        SandboxId::default()
    }

    fn obj(data: &str) -> NewObject {
        NewObject {
            data: data.as_bytes().to_vec(),
            etag: format!("\"{data}\""),
            meta: json!({}),
            parts: Vec::new(),
            id: None,
        }
    }

    fn put(e: &ObjectEngine, key: &str, data: &str, v: Versioning) -> Version {
        e.put(&sb(), B, key, obj(data), v, &Conditions::default())
            .unwrap()
    }

    #[test]
    fn caller_chosen_version_ids() {
        let (e, _) = engine();
        let mut o = obj("a");
        o.id = Some("1700000000000001".into());
        let v = e
            .put(
                &sb(),
                B,
                "k",
                o,
                Versioning::Unversioned,
                &Conditions::default(),
            )
            .unwrap();
        assert_eq!(v.id, "1700000000000001");
        assert_eq!(
            e.get(&sb(), B, "k", Some("1700000000000001")).unwrap().data,
            b"a"
        );
    }

    #[test]
    fn unversioned_replaces_and_deletes() {
        let (e, _) = engine();
        put(&e, "k", "a", Versioning::Unversioned);
        let v = put(&e, "k", "b", Versioning::Unversioned);
        assert_eq!(v.id, NULL_VERSION);
        assert_eq!(e.entry(&sb(), B, "k").unwrap().versions.len(), 1);
        assert_eq!(e.get(&sb(), B, "k", None).unwrap().data, b"b");
        let d = e
            .delete(&sb(), B, "k", None, Versioning::Unversioned)
            .unwrap();
        assert!(!d.delete_marker);
        assert_eq!(e.get(&sb(), B, "k", None), Err(ObjectError::NoSuchKey));
        assert!(e.is_empty(&sb(), B));
    }

    #[test]
    fn versioning_keeps_versions_behind_delete_markers() {
        let (e, _) = engine();
        let v1 = put(&e, "k", "a", Versioning::Enabled);
        let v2 = put(&e, "k", "b", Versioning::Enabled);
        assert_ne!(v1.id, v2.id);
        let d = e.delete(&sb(), B, "k", None, Versioning::Enabled).unwrap();
        assert!(d.delete_marker);
        let marker = d.version.unwrap();
        assert_eq!(
            e.get(&sb(), B, "k", None),
            Err(ObjectError::DeleteMarker(marker.clone()))
        );
        assert_eq!(e.get(&sb(), B, "k", Some(&v1.id)).unwrap().data, b"a");
        assert!(e.list(&sb(), B, &ListQuery::default()).items.is_empty());
        let all = e.list_versions(&sb(), B, &ListQuery::default());
        let ids: Vec<&str> = all.items.iter().map(|i| i.version.id.as_str()).collect();
        let latest: Vec<bool> = all.items.iter().map(|i| i.latest).collect();
        assert_eq!(latest, [true, false, false]);
        assert_eq!(ids, [marker.as_str(), &v2.id, &v1.id]);
        // Removing the marker restores the previous version.
        let d = e
            .delete(&sb(), B, "k", Some(&marker), Versioning::Enabled)
            .unwrap();
        assert!(d.delete_marker);
        assert_eq!(e.get(&sb(), B, "k", None).unwrap().data, b"b");
        assert!(!e.is_empty(&sb(), B));
    }

    #[test]
    fn suspended_replaces_only_the_null_version() {
        let (e, _) = engine();
        let v1 = put(&e, "k", "a", Versioning::Enabled);
        put(&e, "k", "b", Versioning::Suspended);
        put(&e, "k", "c", Versioning::Suspended);
        let ids: Vec<String> = e
            .entry(&sb(), B, "k")
            .unwrap()
            .versions
            .into_iter()
            .map(|v| v.id)
            .collect();
        assert_eq!(ids, [v1.id.clone(), NULL_VERSION.to_string()]);
        let d = e
            .delete(&sb(), B, "k", None, Versioning::Suspended)
            .unwrap();
        assert_eq!(d.version.as_deref(), Some(NULL_VERSION));
        assert_eq!(e.entry(&sb(), B, "k").unwrap().versions.len(), 2);
    }

    #[test]
    fn listing_rolls_up_prefixes_and_pages() {
        let (e, _) = engine();
        for k in ["a.txt", "dir/1", "dir/2", "dir/sub/3", "z.txt"] {
            put(&e, k, k, Versioning::Unversioned);
        }
        let q = ListQuery {
            delimiter: Some("/"),
            ..Default::default()
        };
        let l = e.list(&sb(), B, &q);
        let keys: Vec<&str> = l.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["a.txt", "z.txt"]);
        assert_eq!(l.prefixes, ["dir/"]);

        let q = ListQuery {
            prefix: "dir/",
            delimiter: Some("/"),
            ..Default::default()
        };
        let l = e.list(&sb(), B, &q);
        assert_eq!(l.items.len(), 2);
        assert_eq!(l.prefixes, ["dir/sub/"]);

        let mut q = ListQuery {
            delimiter: Some("/"),
            max: 2,
            ..Default::default()
        };
        let p1 = e.list(&sb(), B, &q);
        assert!(p1.truncated);
        assert_eq!(p1.next.as_deref(), Some("dir/"));
        q.after = p1.next.as_deref();
        let p2 = e.list(&sb(), B, &q);
        assert!(!p2.truncated);
        let keys: Vec<&str> = p2.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["z.txt"]);
        assert!(p2.prefixes.is_empty());
    }

    #[test]
    fn version_listing_resumes_inside_a_key() {
        let (e, _) = engine();
        let a1 = put(&e, "a", "1", Versioning::Enabled);
        let a2 = put(&e, "a", "2", Versioning::Enabled);
        let b1 = put(&e, "b", "3", Versioning::Enabled);
        let mut q = ListQuery {
            max: 1,
            ..Default::default()
        };
        let p = e.list_versions(&sb(), B, &q);
        assert_eq!(p.items[0].version.id, a2.id);
        assert!(p.items[0].latest);
        q.after = Some("a");
        q.after_version = p.next_version.as_deref();
        let p = e.list_versions(&sb(), B, &q);
        assert_eq!(p.items[0].version.id, a1.id);
        assert!(!p.items[0].latest);
        assert!(p.truncated);
        q.after_version = p.next_version.as_deref();
        let p = e.list_versions(&sb(), B, &q);
        assert_eq!(p.items[0].version.id, b1.id);
        assert!(!p.truncated);
    }

    #[test]
    fn conditions() {
        let (e, host) = engine();
        let v = put(&e, "k", "a", Versioning::Unversioned);
        let c = |f: fn(&mut Conditions)| {
            let mut c = Conditions::default();
            f(&mut c);
            c
        };
        assert_eq!(
            c(|c| c.if_match = Some("\"a\"".into())).check(Some(&v), true),
            Ok(())
        );
        assert_eq!(
            c(|c| c.if_match = Some("\"x\"".into())).check(Some(&v), true),
            Err(Precondition::Failed)
        );
        assert_eq!(
            c(|c| c.if_none_match = Some("\"a\"".into())).check(Some(&v), true),
            Err(Precondition::NotModified)
        );
        assert_eq!(
            c(|c| c.if_none_match = Some("*".into())).check(Some(&v), false),
            Err(Precondition::Failed)
        );
        assert_eq!(
            c(|c| c.if_none_match = Some("*".into())).check(None, false),
            Ok(())
        );
        assert_eq!(
            c(|c| c.if_match = Some("*".into())).check(None, false),
            Err(Precondition::Failed)
        );
        let later = host.clock.now() + Duration::hours(1);
        let earlier = host.clock.now() - Duration::hours(1);
        let ims = |t| Conditions {
            if_modified_since: Some(t),
            ..Default::default()
        };
        assert_eq!(
            ims(later).check(Some(&v), true),
            Err(Precondition::NotModified)
        );
        assert_eq!(ims(earlier).check(Some(&v), true), Ok(()));
        let ius = |t| Conditions {
            if_unmodified_since: Some(t),
            ..Default::default()
        };
        assert_eq!(
            ius(earlier).check(Some(&v), true),
            Err(Precondition::Failed)
        );
        // If-Match wins over a failing If-Unmodified-Since.
        let mut both = ius(earlier);
        both.if_match = Some("\"a\"".into());
        assert_eq!(both.check(Some(&v), true), Ok(()));

        let create_once = c(|c| c.if_none_match = Some("*".into()));
        let r = e.put(
            &sb(),
            B,
            "k",
            obj("b"),
            Versioning::Unversioned,
            &create_once,
        );
        assert_eq!(r, Err(ObjectError::Precondition(Precondition::Failed)));
        assert!(e
            .put(
                &sb(),
                B,
                "new",
                obj("b"),
                Versioning::Unversioned,
                &create_once
            )
            .is_ok());
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range(None, 10), Ok(None));
        assert_eq!(parse_range(Some("bytes=0-3"), 10), Ok(Some((0, 3))));
        assert_eq!(parse_range(Some("bytes=5-"), 10), Ok(Some((5, 9))));
        assert_eq!(parse_range(Some("bytes=-3"), 10), Ok(Some((7, 9))));
        assert_eq!(parse_range(Some("bytes=-30"), 10), Ok(Some((0, 9))));
        assert_eq!(parse_range(Some("bytes=8-100"), 10), Ok(Some((8, 9))));
        assert_eq!(parse_range(Some("bytes=10-"), 10), Err(Unsatisfiable));
        assert_eq!(parse_range(Some("bytes=0-1,3-4"), 10), Ok(None));
        assert_eq!(parse_range(Some("items=0-1"), 10), Ok(None));
    }

    #[test]
    fn multipart() {
        let (e, _) = engine();
        let up = e
            .create_upload(&sb(), B, "big", json!({"ct": "x"}))
            .unwrap();
        for (n, d) in [(1, "aaaa"), (2, "bbbb"), (3, "cc")] {
            e.put_part(&sb(), B, &up.id, n, d.into(), format!("\"{n}\""))
                .unwrap();
        }
        let chosen = |ns: &[u32]| -> Vec<(u32, String)> {
            ns.iter().map(|n| (*n, format!("\"{n}\""))).collect()
        };
        let complete = |ns: &[u32], min| {
            e.complete_upload(
                &sb(),
                B,
                &up.id,
                &chosen(ns),
                min,
                |ps| format!("{}", ps.len()),
                Versioning::Unversioned,
            )
        };
        assert_eq!(complete(&[2, 1], 0), Err(ObjectError::InvalidPartOrder));
        assert_eq!(complete(&[1, 4], 0), Err(ObjectError::InvalidPart(4)));
        assert_eq!(complete(&[1, 3, 2], 0), Err(ObjectError::InvalidPartOrder));
        assert_eq!(complete(&[1, 2, 3], 5), Err(ObjectError::EntityTooSmall(1)));
        assert_eq!(e.uploads(&sb(), B).len(), 1);
        let v = complete(&[1, 3], 4).unwrap();
        assert_eq!(v.data, b"aaaacc");
        assert_eq!(v.etag, "2");
        assert_eq!(v.parts, [4, 2]);
        assert_eq!(v.part_range(2), Some((4, 5)));
        assert_eq!(v.meta["ct"], "x");
        assert_eq!(e.upload(&sb(), B, &up.id), Err(ObjectError::NoSuchUpload));
        assert!(e.uploads(&sb(), B).is_empty());
    }

    #[test]
    fn update_meta_and_purge() {
        let (e, _) = engine();
        put(&e, "k", "a", Versioning::Unversioned);
        e.update_meta(&sb(), B, "k", None, |m| m["tags"] = json!([1]))
            .unwrap();
        assert_eq!(e.get(&sb(), B, "k", None).unwrap().meta["tags"], json!([1]));
        e.create_upload(&sb(), B, "u", json!({})).unwrap();
        e.purge(&sb(), B);
        assert!(e.is_empty(&sb(), B));
        assert!(e.uploads(&sb(), B).is_empty());
    }

    #[test]
    fn lifecycle_expiry() {
        let (e, host) = engine();
        let day = Duration::days(1);
        put(&e, "logs/a", "1", Versioning::Enabled);
        host.clock.advance(day);
        put(&e, "logs/a", "2", Versioning::Enabled);
        put(&e, "keep/b", "1", Versioning::Enabled);
        host.clock.advance(day);
        put(&e, "logs/a", "3", Versioning::Enabled);
        e.create_upload(&sb(), B, "logs/u", json!({})).unwrap();
        host.clock.advance(day * 2);

        // Noncurrent for at least three days: only the first version (replaced on day 1).
        let gone = e
            .expire(&sb(), B, Versioning::Enabled, |c| {
                c.noncurrent_days().is_some_and(|d| d >= 3)
            })
            .unwrap();
        assert_eq!(gone.len(), 1);
        assert!(!gone[0].current && gone[0].key == "logs/a");

        // Current versions under logs/ at least two days old become delete markers.
        let gone = e
            .expire(&sb(), B, Versioning::Enabled, |c| {
                c.current && c.key.starts_with("logs/") && c.age_days() >= 2
            })
            .unwrap();
        assert!(gone[0].current && gone[0].delete_marker);
        assert_eq!(e.entry(&sb(), B, "logs/a").unwrap().versions.len(), 3);
        assert_eq!(e.entry(&sb(), B, "keep/b").unwrap().versions.len(), 1);

        // Keep only the newest noncurrent version.
        let gone = e
            .expire(&sb(), B, Versioning::Enabled, |c| !c.current && c.newer > 1)
            .unwrap();
        assert_eq!(gone.len(), 1);
        let left = e.entry(&sb(), B, "logs/a").unwrap().versions;
        assert_eq!(left.len(), 2);
        assert_eq!(left[0].data, b"3");

        e.delete(&sb(), B, "logs/a", Some(&left[0].id), Versioning::Enabled)
            .unwrap();
        let gone = e
            .expire(&sb(), B, Versioning::Enabled, |c| c.lone_marker)
            .unwrap();
        assert_eq!(gone.len(), 1);
        assert!(e.entry(&sb(), B, "logs/a").is_none());

        let aborted = e.expire_uploads(&sb(), B, |u, now| (now - u.initiated).whole_days() >= 2);
        assert_eq!(aborted.len(), 1);
        assert!(e.uploads(&sb(), B).is_empty());
    }
}
