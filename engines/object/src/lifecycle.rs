//! Lifecycle expiration. Facades turn their rule formats into a per-version test; the engine
//! decides what each version is (current, noncurrent, a lone delete marker), how long it has
//! been noncurrent and how many versions are newer, and applies the deletes.

use crate::{store_key, ObjectEngine, ObjectError, Upload, Version, Versioning, WRITE};
use mcle_sdk::SandboxId;
use time::OffsetDateTime;

/// One version as a lifecycle rule sees it.
pub struct Candidate<'a> {
    pub key: &'a str,
    pub version: &'a Version,
    /// The newest version of its key (a delete marker can be current).
    pub current: bool,
    /// Versions of the same key newer than this one.
    pub newer: usize,
    /// Of those, the ones that are not delete markers.
    pub newer_objects: usize,
    /// When a newer version replaced this one; `None` for the current version.
    pub noncurrent_since: Option<OffsetDateTime>,
    /// The current version is a delete marker with no other versions behind it.
    pub lone_marker: bool,
    pub now: OffsetDateTime,
}

impl Candidate<'_> {
    pub fn age_days(&self) -> i64 {
        (self.now - self.version.modified).whole_days()
    }

    pub fn noncurrent_days(&self) -> Option<i64> {
        self.noncurrent_since.map(|t| (self.now - t).whole_days())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expired {
    pub key: String,
    /// The version removed, or of the delete marker created when a current version expired in
    /// a versioned bucket.
    pub version: Option<String>,
    pub delete_marker: bool,
    /// A current version expired (as opposed to a noncurrent version or a lone marker).
    pub current: bool,
}

impl ObjectEngine {
    /// Expires every version `expire` selects. A selected current version is deleted under the
    /// bucket's versioning (removed, or hidden behind a delete marker); a selected noncurrent
    /// version or lone delete marker is removed for good. Every version is judged against the
    /// bucket as it was before the sweep.
    pub fn expire(
        &self,
        sb: &SandboxId,
        bucket: &str,
        versioning: Versioning,
        expire: impl Fn(&Candidate) -> bool,
    ) -> Result<Vec<Expired>, ObjectError> {
        let now = self.now();
        let mut out = Vec::new();
        for (key, entry) in self.entries(sb, bucket) {
            let n = entry.versions.len();
            let mut noncurrent = Vec::new();
            let mut expire_current = false;
            for (i, v) in entry.versions.iter().enumerate() {
                let current = i + 1 == n;
                let c = Candidate {
                    key: &key,
                    version: v,
                    current,
                    newer: n - 1 - i,
                    newer_objects: entry.versions[i + 1..]
                        .iter()
                        .filter(|x| !x.delete_marker)
                        .count(),
                    noncurrent_since: entry.versions.get(i + 1).map(|next| next.modified),
                    lone_marker: current && v.delete_marker && n == 1,
                    now,
                };
                if !expire(&c) {
                    continue;
                }
                if current && !v.delete_marker {
                    expire_current = true;
                } else if !current || c.lone_marker {
                    noncurrent.push(v.id.clone());
                }
            }
            for id in noncurrent {
                let d = self.delete(sb, bucket, &key, Some(&id), versioning)?;
                out.push(Expired {
                    key: key.clone(),
                    version: d.version,
                    delete_marker: d.delete_marker,
                    current: false,
                });
            }
            if expire_current {
                let d = self.delete(sb, bucket, &key, None, versioning)?;
                out.push(Expired {
                    key: key.clone(),
                    version: d.version,
                    delete_marker: d.delete_marker,
                    current: true,
                });
            }
        }
        Ok(out)
    }

    /// Aborts the multipart uploads `expire` selects, returning them.
    pub fn expire_uploads(
        &self,
        sb: &SandboxId,
        bucket: &str,
        expire: impl Fn(&Upload, OffsetDateTime) -> bool,
    ) -> Vec<Upload> {
        let _g = WRITE.lock();
        let now = self.now();
        self.uploads(sb, bucket)
            .into_iter()
            .filter(|u| expire(u, now))
            .inspect(|u| {
                self.uploads.delete(sb, &store_key(bucket, &u.id));
            })
            .collect()
    }
}
