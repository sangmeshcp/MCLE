//! File storage shares, their mount targets and snapshots. The control plane only: nothing is
//! served over NFS, so no mount path, address or snapshot size is reported.

use crate::{invalid, Req, Vpc, SHARE, SHARE_SNAPSHOT, SHARE_TARGET, VPC};
use mcle_cloud_ibm::records::{conflict, merge};
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};

const PROFILE: &str = "dp2";
const SIZES: std::ops::RangeInclusive<u64> = 10..=32_000;
const IOPS: std::ops::RangeInclusive<u64> = 100..=96_000;

fn only(body: &Map<String, Value>, known: &[&str]) -> Result<(), CloudError> {
    match body.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(invalid(format!("MCLE does not implement {k} here"))),
        None => Ok(()),
    }
}

fn within(
    body: &Map<String, Value>,
    field: &str,
    range: std::ops::RangeInclusive<u64>,
) -> Result<Option<u64>, CloudError> {
    let Some(v) = body.get(field) else {
        return Ok(None);
    };
    match v.as_u64().filter(|n| range.contains(n)) {
        Some(n) => Ok(Some(n)),
        None => Err(invalid(format!(
            "{field} must be from {} to {}",
            range.start(),
            range.end()
        ))),
    }
}

impl Vpc {
    pub(crate) fn create_share(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        only(
            &body,
            &[
                "name",
                "profile",
                "size",
                "iops",
                "zone",
                "resource_group",
                "user_tags",
                "mount_targets",
                "access_control_mode",
            ],
        )?;
        if body.get("profile").and_then(|p| p["name"].as_str()) != Some(PROFILE) {
            return Err(invalid(format!("profile.name must be {PROFILE}")));
        }
        if body.get("zone").and_then(|z| z["name"].as_str()).is_none() {
            return Err(invalid("zone is required"));
        }
        if body.get("access_control_mode").is_some_and(|m| m != "vpc") {
            return Err(invalid("MCLE implements access_control_mode vpc only"));
        }
        let size = within(&body, "size", SIZES)?.ok_or_else(|| invalid("size is required"))?;
        let iops = within(&body, "iops", IOPS)?.unwrap_or(*IOPS.start());
        let targets = match body.remove("mount_targets") {
            Some(v) => v
                .as_array()
                .cloned()
                .ok_or_else(|| invalid("mount_targets must be a list"))?,
            None => Vec::new(),
        };
        let mut names = Vec::new();
        for t in &targets {
            let t = self.checked_target(r, t.as_object().cloned().unwrap_or_default())?;
            if let Some(n) = t.get("name") {
                if names.contains(n) {
                    return Err(invalid("mount target names must differ"));
                }
                names.push(n.clone());
            }
        }
        let mut v = self.skeleton(r, &SHARE, body, None)?;
        for (k, x) in [
            ("size", json!(size)),
            ("iops", json!(iops)),
            (
                "profile",
                json!({"name": PROFILE, "resource_type": "share_profile",
                "href": format!("{}/share/profiles/{PROFILE}", r.base())}),
            ),
            ("access_control_mode", json!("vpc")),
            ("encryption", json!("provider_managed")),
            ("lifecycle_reasons", json!([])),
        ] {
            v.insert(k.into(), x);
        }
        v.entry("user_tags").or_insert_with(|| json!([]));
        let v = Value::Object(v);
        self.put(r, &SHARE, &v)?;
        for t in targets {
            let t = t.as_object().cloned().unwrap_or_default();
            self.create_share_target(r, t, v["id"].as_str().unwrap_or_default())?;
        }
        Ok(v)
    }

    /// A mount target's request with its VPC resolved.
    fn checked_target(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Map<String, Value>, CloudError> {
        only(
            &body,
            &["name", "vpc", "access_protocol", "transit_encryption"],
        )?;
        if body.get("access_protocol").is_some_and(|p| p != "nfs4") {
            return Err(invalid("access_protocol must be nfs4"));
        }
        if body.get("transit_encryption").is_some_and(|p| p != "none") {
            return Err(invalid("MCLE implements transit_encryption none only"));
        }
        let vpc = body.get("vpc").ok_or_else(|| invalid("vpc is required"))?;
        let vpc = self.reference(&self.resolve(r, &VPC, vpc)?);
        body.insert("vpc".into(), vpc);
        body.insert("access_protocol".into(), json!("nfs4"));
        body.insert("transit_encryption".into(), json!("none"));
        Ok(body)
    }

    pub(crate) fn create_share_target(
        &self,
        r: &Req,
        body: Map<String, Value>,
        share: &str,
    ) -> Result<Value, CloudError> {
        let body = self.checked_target(r, body)?;
        let mut v = self.skeleton(r, &SHARE_TARGET, body, Some(share))?;
        // Created inline, the request path is the share's collection.
        let href = format!(
            "{}/shares/{share}/mount_targets/{}",
            r.base(),
            v["id"].as_str().unwrap_or_default()
        );
        v.insert("href".into(), json!(href));
        v.insert("access_control_mode".into(), json!("vpc"));
        let v = Value::Object(v);
        self.put(r, &SHARE_TARGET, &v)?;
        Ok(v)
    }

    pub(crate) fn create_share_snapshot(
        &self,
        r: &Req,
        body: Map<String, Value>,
        share: &str,
    ) -> Result<Value, CloudError> {
        only(&body, &["name", "user_tags"])?;
        let source = self.get(r, &SHARE, share)?;
        let mut v = self.skeleton(r, &SHARE_SNAPSHOT, body, Some(share))?;
        for (k, x) in [
            ("minimum_size", source["size"].clone()),
            ("zone", source["zone"].clone()),
            ("captured_at", json!(self.records.now())),
            ("status", json!("available")),
            ("status_reasons", json!([])),
            ("lifecycle_reasons", json!([])),
        ] {
            v.insert(k.into(), x);
        }
        v.entry("user_tags").or_insert_with(|| json!([]));
        let v = Value::Object(v);
        self.put(r, &SHARE_SNAPSHOT, &v)?;
        Ok(v)
    }

    pub(crate) fn update_share_resource(
        &self,
        r: &Req,
        op: &str,
        id: &str,
    ) -> Result<OpOutput, CloudError> {
        let patch = r.input.body.as_object().cloned().unwrap_or_default();
        let (kind, known): (_, &[&str]) = match op {
            "vpc.share" => (&SHARE, &["name", "size", "iops", "user_tags"]),
            "vpc.share_mount_target" => (&SHARE_TARGET, &["name"]),
            _ => (&SHARE_SNAPSHOT, &["name", "user_tags"]),
        };
        only(&patch, known)?;
        let held = self.owned(r, kind, id)?;
        within(&patch, "iops", IOPS)?;
        if let Some(size) = within(&patch, "size", SIZES)? {
            if size < held["size"].as_u64().unwrap_or_default() {
                return Err(invalid("a share's size cannot be decreased"));
            }
        }
        if let Some(n) = patch.get("name") {
            let taken = self
                .all(r, kind)
                .iter()
                .any(|o| o["name"] == *n && o["id"] != id && o["_parent"] == held["_parent"]);
            if taken {
                return Err(conflict(format!("name {n} is already in use"))
                    .with_code("validation_unique_failed"));
            }
        }
        let (v, ()) = self.records.modify(r.ctx, &kind.store, id, |b| {
            merge(b, &Value::Object(patch));
            Ok(())
        })?;
        Ok(OpOutput::json(self.render(r, kind, &v)))
    }

    /// Deletes answer `202` with the resource on its way out. A share's snapshots go with it.
    pub(crate) fn delete_share_resource(
        &self,
        r: &Req,
        op: &str,
        id: &str,
    ) -> Result<OpOutput, CloudError> {
        let kind = match op {
            "delete_share" => &SHARE,
            "delete_share_mount_target" => &SHARE_TARGET,
            _ => &SHARE_SNAPSHOT,
        };
        let held = self.owned(r, kind, id)?;
        if op == "delete_share" && !self.children(r, &SHARE_TARGET, id).is_empty() {
            return Err(conflict(format!("Share {id} still has mount targets"))
                .with_code("share_mount_targets_exist"));
        }
        let mut out = self.render(r, kind, &held);
        out["lifecycle_state"] = json!("deleting");
        self.cascade(r, kind, id)?;
        Ok(OpOutput::json_status(202, out))
    }
}
