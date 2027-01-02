//! SSH keys, block storage volumes and virtual server instances.

use crate::statics::{find_image, profile, volume_profile};
use crate::{id_of, invalid, page, Req, Vpc, INSTANCE, KEY, SG, SUBNET, VOLUME, VPC};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::conflict;
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};

fn fingerprint(key: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut out = String::from("SHA256:");
    for round in 0..4u64 {
        for b in key.bytes() {
            h = (h ^ u64::from(b) ^ round).wrapping_mul(0x0100_0000_01b3);
        }
        out.push_str(&format!("{h:016x}"));
    }
    out.truncate(7 + 43);
    out
}

fn iops(profile: &str, capacity: u64, requested: Option<u64>) -> u64 {
    match profile {
        "5iops-tier" => (capacity * 5).max(3000),
        "10iops-tier" => (capacity * 10).max(3000),
        "custom" | "sdp" => requested.unwrap_or(3000),
        _ => (capacity * 3).max(3000),
    }
}

impl Vpc {
    pub(crate) fn create_key(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let public = body
            .get("public_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| invalid("public_key is required"))?
            .to_string();
        let ty = match public.split_whitespace().next() {
            Some("ssh-ed25519") => "ed25519",
            Some("ssh-rsa") => "rsa",
            _ => {
                return Err(invalid("public_key must be an ssh-rsa or ssh-ed25519 key")
                    .with_code("key_invalid"))
            }
        };
        if self
            .all(r, &KEY)
            .iter()
            .any(|k| k["public_key"] == public.as_str())
        {
            return Err(conflict("The public key is already registered").with_code("key_duplicate"));
        }
        let mut v = self.skeleton(r, &KEY, body, None)?;
        v.insert("public_key".into(), json!(public));
        v.insert("type".into(), json!(ty));
        v.insert("length".into(), json!(if ty == "rsa" { 2048 } else { 256 }));
        v.insert("fingerprint".into(), json!(fingerprint(&public)));
        let v = Value::Object(v);
        self.put(r, &KEY, &v)?;
        Ok(v)
    }

    pub(crate) fn create_volume(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        if body.get("zone").is_none() {
            return Err(invalid("zone is required"));
        }
        let mut body = body;
        let Some(source) = body.remove("source_snapshot") else {
            return self.volume(r, body, None);
        };
        let snapshot = self.resolve(r, &crate::SNAPSHOT, &source)?;
        let least = snapshot["minimum_capacity"].as_u64().unwrap_or(10);
        let capacity = body
            .get("capacity")
            .and_then(Value::as_u64)
            .unwrap_or(least);
        if capacity < least {
            return Err(invalid(format!(
                "capacity must be at least the snapshot's {least} GB"
            )));
        }
        body.insert("capacity".into(), json!(capacity));
        body.insert("source_snapshot".into(), self.reference(&snapshot));
        self.volume(r, body, None)
    }

    /// A stored volume; `source_image` for a boot volume.
    fn volume(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
        source_image: Option<&Value>,
    ) -> Result<Value, CloudError> {
        let pname = body
            .get("profile")
            .and_then(|p| p["name"].as_str())
            .unwrap_or("general-purpose")
            .to_string();
        let prof = volume_profile(r, &pname).ok_or_else(|| not_found("Volume profile", &pname))?;
        let capacity = body.get("capacity").and_then(Value::as_u64).unwrap_or(100);
        if !(10..=16000).contains(&capacity) {
            return Err(invalid("capacity must be from 10 to 16000 GB"));
        }
        let iops = iops(&pname, capacity, body.get("iops").and_then(Value::as_u64));
        body.remove("profile");
        let mut v = self.skeleton(r, &VOLUME, body, None)?;
        for (k, d) in [
            ("capacity", json!(capacity)),
            ("iops", json!(iops)),
            ("bandwidth", json!(iops * 256 / 1000)),
            ("profile", prof),
            ("encryption", json!("provider_managed")),
            ("attachment_state", json!("unattached")),
            ("busy", json!(false)),
            ("active", json!(false)),
            ("health_state", json!("ok")),
            ("health_reasons", json!([])),
            ("status_reasons", json!([])),
            ("volume_attachments", json!([])),
            ("user_tags", json!([])),
            (
                "adjustable_capacity_states",
                json!(["attached", "unattached"]),
            ),
            (
                "adjustable_iops_states",
                json!(if pname == "custom" || pname == "sdp" {
                    json!(["attached", "unattached"])
                } else {
                    json!([])
                }),
            ),
            (
                "storage_generation",
                json!(if pname == "sdp" { 2 } else { 1 }),
            ),
        ] {
            v.entry(k).or_insert(d);
        }
        if let Some(img) = source_image {
            v.insert("source_image".into(), self.reference(img));
            v.insert("operating_system".into(), img["operating_system"].clone());
        }
        let v = Value::Object(v);
        self.put(r, &VOLUME, &v)?;
        Ok(v)
    }

    fn nic(&self, r: &Req, req: &Value, vpc: &Value, index: usize) -> Result<Value, CloudError> {
        let subnet = self.resolve(
            r,
            &SUBNET,
            req.get("subnet")
                .ok_or_else(|| invalid("primary_network_interface.subnet is required"))?,
        )?;
        if subnet["vpc"]["id"] != vpc["id"] {
            return Err(invalid("The subnet is not in the instance's VPC"));
        }
        let sid = subnet["id"].as_str().unwrap_or_default();
        let (_, address) = match req["primary_ip"]["address"].as_str() {
            Some(a) => (subnet.clone(), a.to_string()),
            None => self.allocate(r, sid)?,
        };
        let groups = match req.get("security_groups").and_then(Value::as_array) {
            Some(gs) if !gs.is_empty() => gs
                .iter()
                .map(|g| self.resolve(r, &SG, g).map(|g| self.reference(&g)))
                .collect::<Result<Vec<_>, _>>()?,
            _ => vec![self.reference(
                &self.get(
                    r,
                    &SG,
                    vpc["default_security_group"]["id"]
                        .as_str()
                        .unwrap_or_default(),
                )?,
            )],
        };
        let id = format!("0717-{}", self.records.uuid());
        let name = req["name"]
            .as_str()
            .map_or_else(|| format!("eth{index}"), str::to_string);
        let rip = format!("0717-{}", self.records.uuid());
        Ok(json!({
            "id": id, "name": name, "resource_type": "network_interface", "type": if index == 0 { "primary" } else { "secondary" },
            "href": format!("{}/instances/{{instance}}/network_interfaces/{id}", r.base()),
            "created_at": self.records.now(), "status": "available", "port_speed": 1000,
            "allow_ip_spoofing": req["allow_ip_spoofing"].as_bool().unwrap_or(false),
            "primary_ip": {"address": address, "id": rip, "name": format!("mcle-ip-{}", &rip[5..13]), "resource_type": "subnet_reserved_ip",
                "href": format!("{}/subnets/{sid}/reserved_ips/{rip}", r.base())},
            "primary_ipv4_address": address,
            "subnet": self.reference(&subnet), "security_groups": groups, "floating_ips": [],
        }))
    }

    pub(crate) fn create_instance(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let vpc = self.resolve(
            r,
            &VPC,
            body.get("vpc").ok_or_else(|| invalid("vpc is required"))?,
        )?;
        let zone = body
            .get("zone")
            .and_then(|z| z["name"].as_str())
            .ok_or_else(|| invalid("zone is required"))?
            .to_string();
        let pname = body
            .get("profile")
            .and_then(|p| p["name"].as_str())
            .unwrap_or_default()
            .to_string();
        let prof = profile(r, &pname).ok_or_else(|| not_found("Instance profile", &pname))?;
        let image_id = body
            .get("image")
            .and_then(id_of)
            .unwrap_or_default()
            .to_string();
        let image = find_image(r, &image_id)
            .or_else(|| self.find(r, &crate::IMAGE, &image_id))
            .ok_or_else(|| not_found("Image", &image_id))?;
        let keys = body
            .get("keys")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|k| self.resolve(r, &KEY, k).map(|k| self.reference(&k)))
            .collect::<Result<Vec<_>, _>>()?;
        let primary = body
            .get("primary_network_interface")
            .cloned()
            .ok_or_else(|| invalid("primary_network_interface is required"))?;
        let mut nics = vec![self.nic(r, &primary, &vpc, 0)?];
        for (i, n) in body
            .get("network_interfaces")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            nics.push(self.nic(r, n, &vpc, i + 1)?);
        }
        if nics.iter().any(|n| {
            n["subnet"]["id"]
                .as_str()
                .and_then(|s| self.find(r, &SUBNET, s))
                .is_some_and(|s| s["zone"]["name"] != zone.as_str())
        }) {
            return Err(invalid("The subnet is not in the instance's zone")
                .with_code("instance_zone_mismatch"));
        }
        let boot_req = body
            .get("boot_volume_attachment")
            .cloned()
            .unwrap_or(json!({}));
        let data_req: Vec<Value> = body
            .get("volume_attachments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut rest = body;
        for k in [
            "profile",
            "image",
            "keys",
            "primary_network_interface",
            "network_interfaces",
            "boot_volume_attachment",
            "volume_attachments",
            "user_data",
        ] {
            rest.remove(k);
        }
        let mut v = self.skeleton(r, &INSTANCE, rest, None)?;
        let id = v["id"].as_str().unwrap_or_default().to_string();
        let iref = self.reference(&Value::Object(v.clone()));

        let mut boot_body = boot_req["volume"].as_object().cloned().unwrap_or_default();
        boot_body.insert("zone".into(), json!({"name": zone}));
        boot_body.entry("name").or_insert(json!(format!(
            "{}-boot-{}",
            v["name"].as_str().unwrap_or("vsi"),
            &id[5..13]
        )));
        let boot = self.volume(r, boot_body, Some(&image))?;
        let mut attachments = vec![self.attach(
            r,
            &boot,
            &iref,
            "boot",
            boot_req["delete_volume_on_instance_delete"]
                .as_bool()
                .unwrap_or(true),
            boot_req["name"].as_str(),
        )?];
        for a in &data_req {
            let vol = match a["volume"].get("id").or(a["volume"].get("crn")) {
                Some(_) => self.resolve(r, &VOLUME, &a["volume"])?,
                None => {
                    let mut b = a["volume"].as_object().cloned().unwrap_or_default();
                    b.insert("zone".into(), json!({"name": zone}));
                    self.volume(r, b, None)?
                }
            };
            attachments.push(
                self.attach(
                    r,
                    &vol,
                    &iref,
                    "data",
                    a["delete_volume_on_instance_delete"]
                        .as_bool()
                        .unwrap_or(false),
                    a["name"].as_str(),
                )?,
            );
        }
        let nics: Vec<Value> = nics
            .into_iter()
            .map(|mut n| {
                let h = n["href"]
                    .as_str()
                    .unwrap_or_default()
                    .replace("{instance}", &id);
                n["href"] = json!(h);
                n
            })
            .collect();
        let nic_ref = |n: &Value| {
            json!({"id": n["id"], "name": n["name"], "href": n["href"], "resource_type": "network_interface",
            "primary_ip": n["primary_ip"], "primary_ipv4_address": n["primary_ipv4_address"], "subnet": n["subnet"]})
        };
        let cpus = prof["vcpu_count"]["value"].clone();
        for (k, d) in [
            (
                "profile",
                json!({"name": pname, "href": prof["href"], "resource_type": "instance_profile"}),
            ),
            ("image", self.reference(&image)),
            (
                "vcpu",
                json!({"architecture": "amd64", "count": cpus, "manufacturer": "intel"}),
            ),
            ("memory", prof["memory"]["value"].clone()),
            ("bandwidth", prof["bandwidth"]["value"].clone()),
            (
                "total_network_bandwidth",
                json!(prof["bandwidth"]["value"].as_u64().unwrap_or(4000) * 3 / 4),
            ),
            (
                "total_volume_bandwidth",
                json!(prof["bandwidth"]["value"].as_u64().unwrap_or(4000) / 4),
            ),
            ("vpc", self.reference(&vpc)),
            ("primary_network_interface", nic_ref(&nics[0])),
            (
                "network_interfaces",
                json!(nics.iter().map(nic_ref).collect::<Vec<_>>()),
            ),
            ("network_attachments", json!([])),
            ("boot_volume_attachment", attachments[0].clone()),
            ("volume_attachments", json!(attachments)),
            ("disks", json!([])),
            ("availability_policy", json!({"host_failure": "restart"})),
            (
                "metadata_service",
                json!({"enabled": false, "protocol": "http", "response_hop_limit": 1}),
            ),
            ("lifecycle_state", json!("stable")),
            ("lifecycle_reasons", json!([])),
            ("status_reasons", json!([])),
            ("health_state", json!("ok")),
            ("health_reasons", json!([])),
            ("startable", json!(true)),
            ("numa_count", json!(1)),
            ("confidential_compute_mode", json!("disabled")),
            ("enable_secure_boot", json!(false)),
            (
                "reservation_affinity",
                json!({"policy": "disabled", "pool": []}),
            ),
            ("cluster_network_attachments", json!([])),
            ("volume_bandwidth_qos_mode", json!("pooled")),
            ("_nics", json!(nics)),
            ("_keys", json!(keys)),
            (
                "_subnets",
                json!(nics
                    .iter()
                    .map(|n| n["subnet"]["id"].clone())
                    .collect::<Vec<_>>()),
            ),
            (
                "_volumes",
                json!(attachments
                    .iter()
                    .map(|a| a["volume"]["id"].clone())
                    .collect::<Vec<_>>()),
            ),
        ] {
            v.entry(k).or_insert(d);
        }
        let v = Value::Object(v);
        self.put(r, &INSTANCE, &v)?;
        Ok(v)
    }

    /// Marks `vol` attached to the instance and returns the attachment.
    pub(crate) fn attach(
        &self,
        r: &Req,
        vol: &Value,
        inst: &Value,
        ty: &str,
        delete: bool,
        name: Option<&str>,
    ) -> Result<Value, CloudError> {
        let vid = vol["id"].as_str().unwrap_or_default().to_string();
        if vol["attachment_state"] == "attached" {
            return Err(
                conflict(format!("Volume {vid} is already attached")).with_code("volume_in_use")
            );
        }
        let aid = format!("0717-{}", self.records.uuid());
        let iid = inst["id"].as_str().unwrap_or_default();
        let att = json!({
            "id": aid, "name": name.map_or_else(|| format!("mcle-att-{}", &aid[5..13]), str::to_string),
            "href": format!("{}/instances/{iid}/volume_attachments/{aid}", r.base()),
            "type": ty, "delete_volume_on_instance_delete": delete, "status": "attached",
            "device": {"id": format!("{aid}-{}", &vid[5..10])}, "bandwidth": vol["bandwidth"], "created_at": self.records.now(),
            "volume": self.reference(vol),
        });
        let inst_att = json!({"id": aid, "name": att["name"], "href": att["href"], "type": ty, "delete_volume_on_instance_delete": delete,
            "device": att["device"], "instance": inst});
        self.records.modify(r.ctx, &VOLUME.store, &vid, |x| {
            x["attachment_state"] = json!("attached");
            x["active"] = json!(true);
            x["volume_attachments"] = json!([inst_att]);
            Ok(())
        })?;
        Ok(att)
    }

    pub(crate) fn delete_instance(&self, r: &Req, v: &Value) -> Result<(), CloudError> {
        for a in v["volume_attachments"].as_array().into_iter().flatten() {
            let vid = a["volume"]["id"].as_str().unwrap_or_default();
            if a["delete_volume_on_instance_delete"] == true {
                self.records.delete(r.ctx, &VOLUME.store, vid).ok();
            } else if self.find(r, &VOLUME, vid).is_some() {
                self.records.modify(r.ctx, &VOLUME.store, vid, |x| {
                    x["attachment_state"] = json!("unattached");
                    x["active"] = json!(false);
                    x["volume_attachments"] = json!([]);
                    Ok(())
                })?;
            }
        }
        for n in v["_nics"].as_array().into_iter().flatten() {
            let nid = n["id"].as_str().unwrap_or_default();
            for f in self
                .all(r, &crate::FIP)
                .iter()
                .filter(|f| f["target"]["id"] == nid)
            {
                let fid = f["id"].as_str().unwrap_or_default();
                self.records.modify(r.ctx, &crate::FIP.store, fid, |x| {
                    if let Some(m) = x.as_object_mut() {
                        m.remove("target");
                    }
                    Ok(())
                })?;
            }
        }
        self.remove(r, &INSTANCE, v["id"].as_str().unwrap_or_default())?;
        self.forget_member(r, v["id"].as_str().unwrap_or_default())?;
        Ok(())
    }

    /// The instance with network interface `nic`, and that interface's reference.
    pub(crate) fn nic_owner(&self, r: &Req, nic: &str) -> Option<(Value, Value)> {
        self.all(r, &INSTANCE).into_iter().find_map(|i| {
            let n = i["_nics"].as_array()?.iter().find(|n| n["id"] == nic)?.clone();
            Some((i, json!({"id": n["id"], "name": n["name"], "href": n["href"], "resource_type": "network_interface",
                "primary_ip": n["primary_ip"], "primary_ipv4_address": n["primary_ipv4_address"]})))
        })
    }

    pub(crate) fn instance_initialization(
        &self,
        r: &Req,
        id: &str,
    ) -> Result<OpOutput, CloudError> {
        let v = self.get(r, &INSTANCE, id)?;
        Ok(OpOutput::json(json!({
            "keys": v["_keys"], "user_accounts": [], "default_trusted_profile": null,
            "boot_time": v["created_at"],
        })))
    }

    pub(crate) fn instance_action(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let id = r.param("instance_id").to_string();
        let ty = r.input.body["type"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let status = match ty.as_str() {
            "start" | "reboot" => "running",
            "stop" => "stopped",
            _ => return Err(invalid("type must be start, stop or reboot")),
        };
        self.records.modify(r.ctx, &INSTANCE.store, &id, |x| {
            x["status"] = json!(status);
            Ok(())
        })?;
        let aid = format!("0717-{}", self.records.uuid());
        Ok(OpOutput::json_status(
            201,
            json!({
                "id": aid, "type": ty, "status": "completed", "force": r.input.body["force"].as_bool().unwrap_or(false),
                "href": format!("{}/instances/{id}/actions/{aid}", r.base()), "created_at": self.records.now(),
                "started_at": self.records.now(), "completed_at": self.records.now(),
            }),
        ))
    }

    pub(crate) fn instance_nics(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let v = self.get(r, &INSTANCE, r.param("instance_id"))?;
        let nics = v["_nics"].as_array().cloned().unwrap_or_default();
        if op.starts_with("list") {
            return Ok(page(r, "network_interfaces", nics));
        }
        let id = r.param("id");
        nics.into_iter()
            .find(|n| n["id"] == id)
            .map(OpOutput::json)
            .ok_or_else(|| not_found("Network interface", id))
    }

    pub(crate) fn instance_volumes(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let v = self.get(r, &INSTANCE, r.param("instance_id"))?;
        let atts = v["volume_attachments"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if op.starts_with("list") {
            return Ok(page(r, "volume_attachments", atts));
        }
        let id = r.param("id");
        atts.into_iter()
            .find(|a| a["id"] == id)
            .map(OpOutput::json)
            .ok_or_else(|| not_found("Volume attachment", id))
    }

    /// Addresses taken in subnet `subnet`: instance interfaces and load balancer IPs.
    pub(crate) fn reserved_ips(&self, r: &Req, subnet: &str) -> Vec<Value> {
        let mut out = Vec::new();
        for i in self.all(r, &INSTANCE) {
            for n in i["_nics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|n| n["subnet"]["id"] == subnet)
            {
                let mut ip = n["primary_ip"].clone();
                ip["owner"] = json!("user");
                ip["target"] = json!({"id": n["id"], "name": n["name"], "href": n["href"], "resource_type": "network_interface"});
                out.push(ip);
            }
        }
        for lb in self.all(r, &crate::LB) {
            for ip in lb["private_ips"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|ip| ip["href"].as_str().is_some_and(|h| h.contains(subnet)))
            {
                let mut ip = ip.clone();
                ip["owner"] = json!("provider");
                ip["target"] = self.reference(&lb);
                out.push(ip);
            }
        }
        for interface in self.all(r, &crate::VNI) {
            if interface["subnet"]["id"] == subnet {
                let mut ip = interface["primary_ip"].clone();
                ip["owner"] = json!("user");
                ip["target"] = self.reference(&interface);
                out.push(ip);
            }
        }
        for ip in &mut out {
            ip["auto_delete"] = json!(true);
            ip["lifecycle_state"] = json!("stable");
            ip["created_at"] = json!(self.records.now());
        }
        out.extend(
            self.children(r, &crate::RESERVED_IP, subnet)
                .iter()
                .map(crate::view),
        );
        out
    }

    pub(crate) fn subnet_reserved_ips(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let sid = r.param("subnet_id");
        self.get(r, &SUBNET, sid)?;
        let ips = self.reserved_ips(r, sid);
        if op.starts_with("list") {
            return Ok(page(r, "reserved_ips", ips));
        }
        let id = r.param("id");
        ips.into_iter()
            .find(|ip| ip["id"] == id)
            .map(OpOutput::json)
            .ok_or_else(|| not_found("Reserved IP", id))
    }

    pub(crate) fn security_group_targets(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let gid = r.param("security_group_id");
        self.get(r, &SG, gid)?;
        let mut targets = Vec::new();
        for i in self.all(r, &INSTANCE) {
            for n in i["_nics"].as_array().into_iter().flatten() {
                if n["security_groups"]
                    .as_array()
                    .is_some_and(|gs| gs.iter().any(|g| g["id"] == gid))
                {
                    targets.push(json!({"id": n["id"], "name": n["name"], "href": n["href"], "resource_type": "network_interface"}));
                }
            }
        }
        for lb in self.all(r, &crate::LB) {
            if lb["security_groups"]
                .as_array()
                .is_some_and(|gs| gs.iter().any(|g| g["id"] == gid))
            {
                targets.push(self.reference(&lb));
            }
        }
        for g in self.all(r, &crate::ENDPOINT_GATEWAY) {
            if g["security_groups"]
                .as_array()
                .is_some_and(|gs| gs.iter().any(|g| g["id"] == gid))
            {
                targets.push(self.reference(&g));
            }
        }
        if op.starts_with("list") {
            return Ok(page(r, "targets", targets));
        }
        let id = r.param("id");
        targets
            .into_iter()
            .find(|t| t["id"] == id)
            .map(OpOutput::json)
            .ok_or_else(|| not_found("Security group target", id))
    }

    /// Adds or removes a security group on a load balancer, endpoint gateway or network
    /// interface.
    pub(crate) fn target_binding(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let gid = r.param("security_group_id").to_string();
        let group = self.get(r, &SG, &gid)?;
        let id = r.param("id").to_string();
        let add = op.starts_with("create");
        let entry = self.reference(&group);
        let change = |v: &mut Value| {
            let mut list = v["security_groups"].as_array().cloned().unwrap_or_default();
            list.retain(|g| g["id"] != gid.as_str());
            if add {
                list.push(entry.clone());
            }
            v["security_groups"] = json!(list);
        };
        for kind in [&crate::LB, &crate::ENDPOINT_GATEWAY] {
            if self.find(r, kind, &id).is_some() {
                let (v, ()) = self.records.modify(r.ctx, &kind.store, &id, |v| {
                    change(v);
                    Ok(())
                })?;
                return Ok(match add {
                    true => OpOutput::json_status(201, self.reference(&v)),
                    false => OpOutput::empty(204),
                });
            }
        }
        for i in self.all(r, &INSTANCE) {
            let mut nics = i["_nics"].as_array().cloned().unwrap_or_default();
            let Some(n) = nics.iter_mut().find(|n| n["id"] == id.as_str()) else {
                continue;
            };
            change(n);
            let out = json!({"id": n["id"], "name": n["name"], "href": n["href"],
                "resource_type": "network_interface"});
            let iid = i["id"].as_str().unwrap_or_default();
            self.records.modify(r.ctx, &INSTANCE.store, iid, |v| {
                v["_nics"] = json!(nics);
                Ok(())
            })?;
            return Ok(match add {
                true => OpOutput::json_status(201, out),
                false => OpOutput::empty(204),
            });
        }
        Err(not_found("Security group target", &id))
    }
}
