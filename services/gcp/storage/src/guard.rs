//! What keeps an object version from being removed (holds, retention) and what keeps it for a
//! while after it is (soft delete).

use crate::objects::{error, Bucket, Objects};
use mcle_engine_object::{Version, Versioning};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

fn time_of(v: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(v.as_str()?, &Rfc3339).ok()
}

/// When the retention of `v` ends, from the bucket's policy and the object's own.
pub(crate) fn retained_until(b: &Bucket, v: &Version) -> Option<OffsetDateTime> {
    let policy = b.retention_seconds.map(|s| {
        // Releasing an event-based hold starts the period again.
        let from = time_of(&v.meta["retentionStartTime"]).unwrap_or(v.modified);
        from.saturating_add(Duration::seconds(s))
    });
    policy.max(time_of(&v.meta["retention"]["retainUntilTime"]))
}

/// Refuses to remove or replace a held or retained version.
pub(crate) fn removable(
    b: &Bucket,
    name: &str,
    v: &Version,
    now: OffsetDateTime,
) -> Result<(), CloudError> {
    let refused = |msg: String| Err(error(ErrorKind::AccessDenied, 403, msg));
    for (field, kind) in [
        ("temporaryHold", "Temporary"),
        ("eventBasedHold", "Event-Based"),
    ] {
        if v.meta[field] == json!(true) {
            return refused(format!(
                "Object '{}/{name}' is under active {kind} hold and cannot be deleted, overwritten or archived until hold is removed.",
                b.name
            ));
        }
    }
    if let Some(until) = retained_until(b, v).filter(|t| *t > now) {
        return refused(format!(
            "Object '{}/{name}' is subject to bucket's retention policy or object retention and cannot be deleted or overwritten until {}",
            b.name,
            until.format(&Rfc3339).unwrap_or_default()
        ));
    }
    Ok(())
}

/// Key of a soft-deleted generation: object names cannot hold a newline.
fn soft_key(name: &str, generation: &str) -> String {
    format!("{name}\n{generation}")
}

impl Objects {
    fn soft_bucket(b: &Bucket) -> String {
        format!("gcs-soft/{}", b.name)
    }

    pub(crate) fn purge_soft(&self, ctx: &RequestContext, b: &Bucket) {
        self.purge_key(ctx, &Self::soft_bucket(b));
    }

    /// Keeps a version about to be removed for the bucket's soft delete period.
    pub(crate) fn soft_delete(&self, ctx: &RequestContext, b: &Bucket, name: &str, v: &Version) {
        if b.soft_delete_seconds == 0 || v.delete_marker {
            return;
        }
        let now = self.clock_now();
        let until = now.saturating_add(Duration::seconds(b.soft_delete_seconds));
        let mut meta = v.meta.clone();
        meta["softDeleteTime"] = json!(mcle_cloud_gcp::ts(now));
        meta["hardDeleteTime"] = json!(mcle_cloud_gcp::ts(until));
        self.put_raw(
            ctx,
            &Self::soft_bucket(b),
            &soft_key(name, &v.id),
            v.data.clone(),
            meta,
            v.id.clone(),
            Versioning::Unversioned,
        );
    }

    /// Soft-deleted versions not yet past their hard delete time, oldest first by name.
    pub(crate) fn soft_deleted(&self, ctx: &RequestContext, b: &Bucket) -> Vec<(String, Version)> {
        let now = self.clock_now();
        let mut out: Vec<(String, Version)> = self
            .raw_entries(ctx, &Self::soft_bucket(b))
            .into_iter()
            .filter_map(|(key, v)| {
                let (name, _) = key.rsplit_once('\n')?;
                time_of(&v.meta["hardDeleteTime"])
                    .filter(|t| *t > now)
                    .map(|_| (name.to_string(), v))
            })
            .collect();
        out.sort_by(|a, b| (&a.0, &a.1.id).cmp(&(&b.0, &b.1.id)));
        out
    }
}
