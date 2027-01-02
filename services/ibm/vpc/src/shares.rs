//! File storage shares, their mount targets and snapshots. The control plane only: nothing is
//! served over NFS, so no mount path or snapshot size is reported.

use crate::{invalid, Req, Vpc, SG, SHARE, SHARE_SNAPSHOT, SHARE_TARGET, SUBNET, VNI, VPC};
use mcle_cloud_ibm::records::{conflict, merge};
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};

const PROFILE: &str = "dp2";
/// Interface settings MCLE has only the default of.
const VNI_DEFAULTS: [(&str, &str); 4] = [
    ("allow_ip_spoofing", "false"),
    ("auto_delete", "true"),
    ("enable_infrastructure_nat", "true"),
    ("protocol_state_filtering_mode", "auto"),
];
const SIZES: std::ops::RangeInclusive<u64> = 10..=32_000;
const IOPS: std::ops::RangeInclusive<u64> = 100..=96_000;

/// A mount target's fields, and the interface to make for it.
type CheckedTarget = (Map<String, Value>, Option<Map<String, Value>>);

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
        let mode = match body.get("access_control_mode").map(|m| m.as_str()) {
            None | Some(Some("security_group")) => "security_group",
            Some(Some("vpc")) => "vpc",
            _ => return Err(invalid("access_control_mode must be security_group or vpc")),
        };
        let zone = body["zone"]["name"].clone();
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
            let t = t.as_object().cloned().unwrap_or_default();
            let (t, _) = self.checked_target(r, t, mode, &zone)?;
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
            ("access_control_mode", json!(mode)),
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

    /// A mount target's request with what it names resolved: its VPC, and in `security_group`
    /// mode the network interface to make.
    fn checked_target(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
        mode: &str,
        zone: &Value,
    ) -> Result<CheckedTarget, CloudError> {
        let interface = match mode {
            "vpc" => "vpc",
            _ => "virtual_network_interface",
        };
        only(
            &body,
            &["name", interface, "access_protocol", "transit_encryption"],
        )?;
        if body.get("access_protocol").is_some_and(|p| p != "nfs4") {
            return Err(invalid("access_protocol must be nfs4"));
        }
        if body.get("transit_encryption").is_some_and(|p| p != "none") {
            return Err(invalid("MCLE implements transit_encryption none only"));
        }
        let asked = body
            .remove(interface)
            .ok_or_else(|| invalid(format!("{interface} is required")))?;
        let (vpc, interface) = match mode {
            "vpc" => (self.reference(&self.resolve(r, &VPC, &asked)?), None),
            _ => {
                let interface = self.checked_interface(r, &asked, zone)?;
                let subnet = self.resolve(r, &SUBNET, &interface["subnet"])?;
                (subnet["vpc"].clone(), Some(interface))
            }
        };
        body.insert("vpc".into(), vpc);
        body.insert("access_protocol".into(), json!("nfs4"));
        body.insert("transit_encryption".into(), json!("none"));
        Ok((body, interface))
    }

    fn checked_interface(
        &self,
        r: &Req,
        asked: &Value,
        zone: &Value,
    ) -> Result<Map<String, Value>, CloudError> {
        let mut asked = asked.as_object().cloned().unwrap_or_default();
        for (field, default) in VNI_DEFAULTS {
            match asked.remove(field) {
                Some(v) if v.as_str().map_or_else(|| v.to_string(), str::to_string) != default => {
                    return Err(invalid(format!("MCLE implements {field} {default} only")))
                }
                _ => {}
            }
        }
        only(&asked, &["name", "subnet", "security_groups", "primary_ip"])?;
        if let Some(ip) = asked.get("primary_ip").and_then(Value::as_object) {
            only(ip, &["name"])?;
        }
        let subnet = asked
            .get("subnet")
            .ok_or_else(|| invalid("virtual_network_interface.subnet is required"))?;
        let subnet = self.resolve(r, &SUBNET, subnet)?;
        if subnet["zone"]["name"] != *zone {
            return Err(invalid("the subnet must be in the share's zone"));
        }
        let vpc = self.get(r, &VPC, subnet["vpc"]["id"].as_str().unwrap_or_default())?;
        let groups = match asked.get("security_groups").and_then(Value::as_array) {
            Some(list) if !list.is_empty() => list
                .iter()
                .map(|g| {
                    let group = self.resolve(r, &SG, g)?;
                    if group["vpc"]["id"] != vpc["id"] {
                        return Err(invalid("a security group must be in the subnet's VPC"));
                    }
                    Ok(self.reference(&group))
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => vec![vpc["default_security_group"].clone()],
        };
        asked.insert("security_groups".into(), json!(groups));
        asked.insert("subnet".into(), self.reference(&subnet));
        asked.insert("zone".into(), json!({ "name": zone }));
        asked.insert("vpc".into(), self.reference(&vpc));
        Ok(asked)
    }

    /// Makes a mount target's interface, with an address of its subnet.
    fn create_interface(&self, r: &Req, mut body: Map<String, Value>) -> Result<Value, CloudError> {
        let asked_ip = body.remove("primary_ip").unwrap_or_default();
        let subnet = body["subnet"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let mut v = self.skeleton(r, &VNI, body, None)?;
        let (_, address) = self.allocate(r, &subnet)?;
        let ip = format!("0717-{}", self.records.uuid());
        let name = asked_ip["name"]
            .as_str()
            .map_or_else(|| format!("mcle-ip-{}", &ip[5..13]), str::to_string);
        for (k, x) in [
            (
                "primary_ip",
                json!({"address": address, "id": ip, "name": name,
                    "resource_type": "subnet_reserved_ip",
                    "href": format!("{}/subnets/{subnet}/reserved_ips/{ip}", r.base())}),
            ),
            ("allow_ip_spoofing", json!(false)),
            ("auto_delete", json!(true)),
            ("enable_infrastructure_nat", json!(true)),
            ("protocol_state_filtering_mode", json!("auto")),
        ] {
            v.insert(k.into(), x);
        }
        let v = Value::Object(v);
        self.put(r, &VNI, &v)?;
        Ok(v)
    }

    pub(crate) fn create_share_target(
        &self,
        r: &Req,
        body: Map<String, Value>,
        share: &str,
    ) -> Result<Value, CloudError> {
        let held = self.get(r, &SHARE, share)?;
        let mode = held["access_control_mode"].as_str().unwrap_or_default();
        let (body, interface) = self.checked_target(r, body, mode, &held["zone"]["name"])?;
        let mut v = self.skeleton(r, &SHARE_TARGET, body, Some(share))?;
        // Created inline, the request path is the share's collection.
        let href = format!(
            "{}/shares/{share}/mount_targets/{}",
            r.base(),
            v["id"].as_str().unwrap_or_default()
        );
        v.insert("href".into(), json!(href));
        v.insert("access_control_mode".into(), json!(mode));
        if let Some(interface) = interface {
            let made = self.create_interface(r, interface)?;
            v.insert("virtual_network_interface".into(), self.reference(&made));
            v.insert("primary_ip".into(), made["primary_ip"].clone());
            v.insert("subnet".into(), made["subnet"].clone());
        }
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
        if let Some(interface) = held["virtual_network_interface"]["id"].as_str() {
            self.remove(r, &VNI, interface)?;
        }
        self.cascade(r, kind, id)?;
        Ok(OpOutput::json_status(202, out))
    }
}
