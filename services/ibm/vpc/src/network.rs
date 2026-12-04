//! VPCs and the networking around them: prefixes, routing tables, subnets, security groups,
//! network ACLs, public gateways and floating IPs.

use crate::{
    invalid, view, Req, Vpc, ACL, ACL_RULE, FIP, PGW, PREFIX, SG, SG_RULE, SUBNET, TABLE, VPC,
};
use mcle_cloud_ibm::records::conflict;
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};
use std::net::Ipv4Addr;

const ZONE_PREFIXES: [&str; 3] = ["10.240.0.0/18", "10.240.64.0/18", "10.240.128.0/18"];

fn cidr(s: &str) -> Option<(u32, u32)> {
    let (ip, len) = s.split_once('/')?;
    let ip: Ipv4Addr = ip.parse().ok()?;
    let len: u32 = len.parse().ok().filter(|l| *l <= 32)?;
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    Some((u32::from(ip) & mask, len))
}

fn size(len: u32) -> u64 {
    1u64 << (32 - len)
}

fn overlaps(a: (u32, u32), b: (u32, u32)) -> bool {
    let (a0, b0) = (u64::from(a.0), u64::from(b.0));
    a0 < b0 + size(b.1) && b0 < a0 + size(a.1)
}

fn show(c: (u32, u32)) -> String {
    format!("{}/{}", Ipv4Addr::from(c.0), c.1)
}

/// True when `ip` is a usable host address of `cidr_block`.
pub(crate) fn in_block(cidr_block: &str, ip: &str) -> bool {
    match (cidr(cidr_block), ip.parse::<Ipv4Addr>()) {
        (Some((base, len)), Ok(a)) => {
            let off = u64::from(u32::from(a)).wrapping_sub(u64::from(base));
            (4..size(len) - 1).contains(&off)
        }
        _ => false,
    }
}

/// The `n`th usable address of `cidr` (IBM reserves the first four).
pub(crate) fn host(cidr_block: &str, n: u32) -> String {
    let base = cidr(cidr_block).map_or(0, |c| c.0);
    Ipv4Addr::from(base.wrapping_add(4 + n)).to_string()
}

fn rule_fields(rule: &mut Map<String, Value>) {
    rule.entry("ip_version").or_insert(json!("ipv4"));
    let proto = rule.entry("protocol").or_insert(json!("all")).clone();
    match proto.as_str() {
        Some("tcp" | "udp")
            if rule.contains_key("source_port_min")
                || rule.contains_key("destination_port_min")
                || !rule.contains_key("port_min") =>
        {
            for (k, d) in [
                ("source_port_min", 1),
                ("source_port_max", 65535),
                ("destination_port_min", 1),
                ("destination_port_max", 65535),
            ] {
                rule.entry(k).or_insert(json!(d));
            }
        }
        _ => {}
    }
}

impl Vpc {
    pub(crate) fn create_vpc(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let auto = body
            .get("address_prefix_management")
            .and_then(Value::as_str)
            != Some("manual");
        let mut v = self.skeleton(r, &VPC, body, None)?;
        v.remove("address_prefix_management");
        let id = v["id"].as_str().unwrap_or_default().to_string();
        for (k, d) in [
            ("classic_access", json!(false)),
            ("health_state", json!("ok")),
            ("health_reasons", json!([])),
            ("cse_source_ips", json!([])),
            (
                "dns",
                json!({"enable_hub": false, "resolution_binding_count": 0,
                "resolver": {"type": "system", "configuration": "default", "servers": []}}),
            ),
        ] {
            v.entry(k).or_insert(d);
        }
        self.put(r, &VPC, &Value::Object(v.clone()))?;
        let vpc_body = |name: &str| {
            let mut m = Map::new();
            m.insert("name".into(), json!(name));
            m.insert("vpc".into(), json!({"id": id}));
            m
        };
        let suffix = &id[5..13];
        let acl = self.create_acl(r, vpc_body(&format!("mcle-default-acl-{suffix}")))?;
        let sg = self.create_sg(r, vpc_body(&format!("mcle-default-sg-{suffix}")))?;
        let sg_id = sg["id"].as_str().unwrap_or_default().to_string();
        for dir in ["inbound", "outbound"] {
            let mut rule = Map::new();
            rule.insert("direction".into(), json!(dir));
            if dir == "inbound" {
                rule.insert("remote".into(), json!({"id": sg_id}));
            }
            self.create_sg_rule(r, rule, &sg_id)?;
        }
        let table =
            self.create_table(r, vpc_body(&format!("mcle-default-rt-{suffix}")), &id, true)?;
        if auto {
            for (i, c) in ZONE_PREFIXES.iter().enumerate() {
                let mut p = Map::new();
                p.insert("cidr".into(), json!(c));
                p.insert(
                    "zone".into(),
                    json!({"name": format!("{}-{}", r.region, i + 1)}),
                );
                self.create_prefix(r, p, &id, true)?;
            }
        }
        v.insert("default_network_acl".into(), self.reference(&acl));
        v.insert("default_security_group".into(), self.reference(&sg));
        v.insert("default_routing_table".into(), self.reference(&table));
        let v = Value::Object(v);
        self.put(r, &VPC, &v)?;
        Ok(v)
    }

    pub(crate) fn delete_vpc(&self, r: &Req, v: &Value) -> Result<(), CloudError> {
        let id = v["id"].as_str().unwrap_or_default();
        for (kind, rules) in [(&SG, &SG_RULE), (&ACL, &ACL_RULE)] {
            for g in self.all(r, kind).iter().filter(|g| g["vpc"]["id"] == id) {
                let gid = g["id"].as_str().unwrap_or_default();
                let field = if std::ptr::eq(kind, &SG) {
                    "default_security_group"
                } else {
                    "default_network_acl"
                };
                if v[field]["id"] != gid {
                    return Err(conflict(format!("VPC {id} still has {}s", kind.store.noun))
                        .with_code("vpc_in_use"));
                }
                for c in self.children(r, rules, gid) {
                    self.remove(r, rules, c["id"].as_str().unwrap_or_default())?;
                }
                self.remove(r, kind, gid)?;
            }
        }
        for kind in [&PREFIX, &TABLE] {
            for c in self.children(r, kind, id) {
                self.remove(r, kind, c["id"].as_str().unwrap_or_default())?;
            }
        }
        self.remove(r, &VPC, id)?;
        Ok(())
    }

    pub(crate) fn create_prefix(
        &self,
        r: &Req,
        body: Map<String, Value>,
        vpc: &str,
        is_default: bool,
    ) -> Result<Value, CloudError> {
        let c = body
            .get("cidr")
            .and_then(Value::as_str)
            .and_then(cidr)
            .ok_or_else(|| invalid("cidr must be an IPv4 CIDR block"))?;
        if body.get("zone").is_none() {
            return Err(invalid("zone is required"));
        }
        if self.children(r, &PREFIX, vpc).iter().any(|p| {
            p["cidr"]
                .as_str()
                .and_then(cidr)
                .is_some_and(|o| overlaps(o, c))
        }) {
            return Err(conflict(format!(
                "Address prefix {} overlaps an existing prefix",
                show(c)
            ))
            .with_code("vpc_address_prefix_overlap"));
        }
        let is_default = body
            .get("is_default")
            .and_then(Value::as_bool)
            .unwrap_or(is_default);
        let mut v = self.skeleton(r, &PREFIX, body, Some(vpc))?;
        v.insert("cidr".into(), json!(show(c)));
        v.insert("is_default".into(), json!(is_default));
        v.insert("has_subnets".into(), json!(false));
        v.insert("lifecycle_state".into(), json!("stable"));
        let v = Value::Object(v);
        self.put(r, &PREFIX, &v)?;
        Ok(v)
    }

    pub(crate) fn create_table(
        &self,
        r: &Req,
        body: Map<String, Value>,
        vpc: &str,
        is_default: bool,
    ) -> Result<Value, CloudError> {
        let parent = self.get(r, &VPC, vpc)?;
        let mut body = body;
        body.remove("vpc");
        let mut v = self.skeleton(r, &TABLE, body, Some(vpc))?;
        for (k, d) in [
            ("is_default", json!(is_default)),
            ("routes", json!([])),
            ("route_direct_link_ingress", json!(false)),
            ("route_internet_ingress", json!(false)),
            ("route_transit_gateway_ingress", json!(false)),
            ("route_vpc_zone_ingress", json!(false)),
            ("accept_routes_from", json!([])),
            ("advertise_routes_to", json!([])),
            ("lifecycle_reasons", json!([])),
        ] {
            v.entry(k).or_insert(d);
        }
        v.insert("vpc".into(), self.reference(&parent));
        let v = Value::Object(v);
        self.put(r, &TABLE, &v)?;
        Ok(v)
    }

    pub(crate) fn create_subnet(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let vpc = self.resolve(
            r,
            &VPC,
            body.get("vpc").ok_or_else(|| invalid("vpc is required"))?,
        )?;
        let vpc_id = vpc["id"].as_str().unwrap_or_default().to_string();
        let zone = body
            .get("zone")
            .and_then(|z| z["name"].as_str())
            .map(str::to_string);
        let prefixes = self.children(r, &PREFIX, &vpc_id);
        let used: Vec<(u32, u32)> = self
            .all(r, &SUBNET)
            .iter()
            .filter(|s| s["vpc"]["id"] == vpc_id.as_str())
            .filter_map(|s| s["ipv4_cidr_block"].as_str().and_then(cidr))
            .collect();
        let (block, prefix, zone) = if let Some(b) =
            body.get("ipv4_cidr_block").and_then(Value::as_str)
        {
            let c = cidr(b).ok_or_else(|| invalid("ipv4_cidr_block must be an IPv4 CIDR block"))?;
            let p = prefixes
                .iter()
                .find(|p| {
                    p["cidr"]
                        .as_str()
                        .and_then(cidr)
                        .is_some_and(|pc| pc.1 <= c.1 && overlaps(pc, c))
                })
                .ok_or_else(|| {
                    invalid(format!(
                        "{} is not within an address prefix of the VPC",
                        show(c)
                    ))
                    .with_code("subnet_cidr_not_in_prefix")
                })?;
            (
                c,
                p.clone(),
                p["zone"]["name"].as_str().map(str::to_string).or(zone),
            )
        } else {
            let zone =
                zone.ok_or_else(|| invalid("zone is required with total_ipv4_address_count"))?;
            let count = body
                .get("total_ipv4_address_count")
                .and_then(Value::as_u64)
                .unwrap_or(256);
            if !count.is_power_of_two() || !(8..=65536).contains(&count) {
                return Err(invalid(
                    "total_ipv4_address_count must be a power of two from 8 to 65536",
                ));
            }
            let len = 32 - count.trailing_zeros();
            let found = prefixes
                .iter()
                .filter(|p| p["zone"]["name"] == zone.as_str())
                .find_map(|p| {
                    let pc = p["cidr"].as_str().and_then(cidr)?;
                    if pc.1 > len {
                        return None;
                    }
                    let mut start = u64::from(pc.0);
                    while start + count <= u64::from(pc.0) + size(pc.1) {
                        let cand = (u32::try_from(start).ok()?, len);
                        if !used.iter().any(|u| overlaps(*u, cand)) {
                            return Some((cand, p.clone()));
                        }
                        start += count;
                    }
                    None
                })
                .ok_or_else(|| {
                    conflict(format!(
                        "No free address range of {count} addresses in zone {zone}"
                    ))
                    .with_code("subnet_no_space")
                })?;
            (found.0, found.1, Some(zone))
        };
        if used.iter().any(|u| overlaps(*u, block)) {
            return Err(conflict(format!("{} overlaps another subnet", show(block)))
                .with_code("subnet_cidr_overlap"));
        }
        let zone = zone.ok_or_else(|| invalid("zone is required"))?;
        let mut body = body;
        body.insert("zone".into(), json!({"name": zone}));
        body.remove("total_ipv4_address_count");
        let mut v = self.skeleton(r, &SUBNET, body, None)?;
        for (k, field) in [
            ("network_acl", "default_network_acl"),
            ("routing_table", "default_routing_table"),
        ] {
            if !v.contains_key(k) {
                v.insert(k.into(), vpc[field].clone());
            }
        }
        v.insert("vpc".into(), self.reference(&vpc));
        v.insert("ipv4_cidr_block".into(), json!(show(block)));
        v.insert("ip_version".into(), json!("ipv4"));
        v.insert("total_ipv4_address_count".into(), json!(size(block.1)));
        v.insert(
            "available_ipv4_address_count".into(),
            json!(size(block.1) - 5),
        );
        v.insert("_prefix".into(), prefix["id"].clone());
        v.insert("_next".into(), json!(0));
        let v = Value::Object(v);
        self.put(r, &SUBNET, &v)?;
        Ok(v)
    }

    /// The next free address of subnet `id`.
    pub(crate) fn allocate(&self, r: &Req, id: &str) -> Result<(Value, String), CloudError> {
        let (v, ip) = self.records.modify(r.ctx, &SUBNET.store, id, |s| {
            let n = s["_next"].as_u64().unwrap_or(0);
            s["_next"] = json!(n + 1);
            if let Some(a) = s["available_ipv4_address_count"].as_u64() {
                s["available_ipv4_address_count"] = json!(a.saturating_sub(1));
            }
            Ok(host(
                s["ipv4_cidr_block"].as_str().unwrap_or_default(),
                u32::try_from(n).unwrap_or(0),
            ))
        })?;
        Ok((v, ip))
    }

    pub(crate) fn subnet_gateway(
        &self,
        r: &Req,
        id: &str,
        set: bool,
    ) -> Result<OpOutput, CloudError> {
        let pgw = if set {
            let g = self.resolve(r, &PGW, &r.input.body)?;
            let s = self.get(r, &SUBNET, id)?;
            if g["vpc"]["id"] != s["vpc"]["id"] || g["zone"]["name"] != s["zone"]["name"] {
                return Err(
                    invalid("The public gateway must be in the subnet's VPC and zone")
                        .with_code("public_gateway_zone_mismatch"),
                );
            }
            Some(g)
        } else {
            None
        };
        let (_, ()) = self.records.modify(r.ctx, &SUBNET.store, id, |s| {
            match &pgw {
                Some(g) => s["public_gateway"] = self.reference(g),
                None => {
                    if let Some(m) = s.as_object_mut() {
                        m.remove("public_gateway");
                    }
                }
            }
            Ok(())
        })?;
        Ok(match pgw {
            Some(g) => OpOutput::json_status(201, view(&g)),
            None => OpOutput::empty(204),
        })
    }

    pub(crate) fn create_sg(&self, r: &Req, body: Map<String, Value>) -> Result<Value, CloudError> {
        let vpc = self.resolve(
            r,
            &VPC,
            body.get("vpc").ok_or_else(|| invalid("vpc is required"))?,
        )?;
        let rules = body
            .get("rules")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut body = body;
        body.remove("rules");
        let mut v = self.skeleton(r, &SG, body, None)?;
        v.insert("vpc".into(), self.reference(&vpc));
        v.insert("targets".into(), json!([]));
        let v = Value::Object(v);
        self.put(r, &SG, &v)?;
        let id = v["id"].as_str().unwrap_or_default();
        for rule in rules {
            self.create_sg_rule(r, rule.as_object().cloned().unwrap_or_default(), id)?;
        }
        Ok(v)
    }

    pub(crate) fn create_sg_rule(
        &self,
        r: &Req,
        body: Map<String, Value>,
        sg: &str,
    ) -> Result<Value, CloudError> {
        let dir = body
            .get("direction")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(dir, "inbound" | "outbound") {
            return Err(invalid("direction must be inbound or outbound"));
        }
        let mut body = body;
        let remote = match body.remove("remote") {
            Some(rm)
                if rm.get("id").is_some()
                    || rm.get("crn").is_some()
                    || rm.get("href").is_some() =>
            {
                self.reference(&self.resolve(r, &SG, &rm)?)
            }
            Some(rm) if rm.is_object() => rm,
            _ => json!({"cidr_block": "0.0.0.0/0"}),
        };
        rule_fields(&mut body);
        let proto = body["protocol"].as_str().unwrap_or("all").to_string();
        if matches!(proto.as_str(), "tcp" | "udp") {
            let min = body.get("port_min").and_then(Value::as_u64).unwrap_or(1);
            let max = body
                .get("port_max")
                .and_then(Value::as_u64)
                .unwrap_or(65535);
            if min > max || max > 65535 || min == 0 {
                return Err(invalid("port_min must be at most port_max, within 1-65535"));
            }
            body.insert("port_min".into(), json!(min));
            body.insert("port_max".into(), json!(max));
            for k in [
                "source_port_min",
                "source_port_max",
                "destination_port_min",
                "destination_port_max",
            ] {
                body.remove(k);
            }
        }
        let mut v = self.skeleton(r, &SG_RULE, body, Some(sg))?;
        v.insert("remote".into(), remote);
        v.insert("local".into(), json!({"cidr_block": "0.0.0.0/0"}));
        v.remove("name");
        let v = Value::Object(v);
        self.put(r, &SG_RULE, &v)?;
        Ok(v)
    }

    pub(crate) fn create_acl(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let vpc = self.resolve(
            r,
            &VPC,
            body.get("vpc").ok_or_else(|| invalid("vpc is required"))?,
        )?;
        let rules = match body.get("rules").and_then(Value::as_array) {
            Some(rs) => rs.clone(),
            None => ["inbound", "outbound"]
                .iter()
                .map(|d| {
                    json!({"name": format!("allow-{d}"), "action": "allow", "direction": d,
                    "source": "0.0.0.0/0", "destination": "0.0.0.0/0", "protocol": "all"})
                })
                .collect(),
        };
        let mut body = body;
        body.remove("rules");
        body.remove("source_network_acl");
        let mut v = self.skeleton(r, &ACL, body, None)?;
        v.insert("vpc".into(), self.reference(&vpc));
        let v = Value::Object(v);
        self.put(r, &ACL, &v)?;
        let id = v["id"].as_str().unwrap_or_default();
        for rule in rules {
            self.create_acl_rule(r, rule.as_object().cloned().unwrap_or_default(), id)?;
        }
        Ok(v)
    }

    pub(crate) fn create_acl_rule(
        &self,
        r: &Req,
        body: Map<String, Value>,
        acl: &str,
    ) -> Result<Value, CloudError> {
        for k in ["action", "direction", "source", "destination"] {
            if body.get(k).and_then(Value::as_str).is_none() {
                return Err(invalid(format!("{k} is required")));
            }
        }
        let mut body = body;
        let before = body.remove("before");
        rule_fields(&mut body);
        let mut v = self.skeleton(r, &ACL_RULE, body, Some(acl))?;
        let siblings = self.children(r, &ACL_RULE, acl);
        let pos = before
            .as_ref()
            .and_then(crate::id_of)
            .and_then(|b| siblings.iter().position(|s| s["id"] == b))
            .unwrap_or(siblings.len());
        v.insert("_order".into(), json!(pos));
        let v = Value::Object(v);
        for s in siblings.iter().skip(pos) {
            let sid = s["id"].as_str().unwrap_or_default();
            self.records.modify(r.ctx, &ACL_RULE.store, sid, |x| {
                x["_order"] = json!(x["_order"].as_u64().unwrap_or(0) + 1);
                Ok(())
            })?;
        }
        self.put(r, &ACL_RULE, &v)?;
        Ok(v)
    }

    /// The rules of ACL `id` in evaluation order, each linked to the rule after it.
    pub(crate) fn acl_rules(&self, r: &Req, id: &str) -> Vec<Value> {
        let mut rules = self.children(r, &ACL_RULE, id);
        rules.sort_by_key(|x| x["_order"].as_u64().unwrap_or(0));
        let refs: Vec<Value> = rules.iter().map(|x| self.reference(x)).collect();
        rules
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let mut o = view(x);
                if let Some(b) = refs.get(i + 1) {
                    o["before"] = b.clone();
                }
                o
            })
            .collect()
    }

    pub(crate) fn create_pgw(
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
        if self
            .all(r, &PGW)
            .iter()
            .any(|g| g["vpc"]["id"] == vpc["id"] && g["zone"]["name"] == zone.as_str())
        {
            return Err(conflict(format!(
                "The VPC already has a public gateway in zone {zone}"
            ))
            .with_code("public_gateway_zone_conflict"));
        }
        let mut body = body;
        let fip_req = body.remove("floating_ip");
        let mut v = self.skeleton(r, &PGW, body, None)?;
        v.insert("vpc".into(), self.reference(&vpc));
        let fip = match fip_req.as_ref().and_then(crate::id_of) {
            Some(id) => self.get(r, &FIP, id)?,
            None => {
                let mut f = Map::new();
                f.insert("zone".into(), json!({"name": zone}));
                let f = self.create_fip(r, f)?;
                let fid = f["id"].as_str().unwrap_or_default().to_string();
                self.records
                    .modify(r.ctx, &FIP.store, &fid, |x| {
                        x["_owned"] = json!(true);
                        Ok(())
                    })?
                    .0
            }
        };
        let mut fref = self.reference(&fip);
        fref["address"] = fip["address"].clone();
        if let Some(m) = fref.as_object_mut() {
            m.remove("resource_type");
        }
        v.insert("floating_ip".into(), fref);
        let v = Value::Object(v);
        let gref = self.reference(&v);
        let fid = fip["id"].as_str().unwrap_or_default().to_string();
        self.records.modify(r.ctx, &FIP.store, &fid, |x| {
            x["target"] = gref.clone();
            Ok(())
        })?;
        self.put(r, &PGW, &v)?;
        Ok(v)
    }

    pub(crate) fn delete_pgw(&self, r: &Req, v: &Value) -> Result<(), CloudError> {
        let fid = v["floating_ip"]["id"].as_str().unwrap_or_default();
        if let Some(f) = self.find(r, &FIP, fid) {
            if f["_owned"] == true {
                self.remove(r, &FIP, fid)?;
            } else {
                self.records.modify(r.ctx, &FIP.store, fid, |x| {
                    if let Some(m) = x.as_object_mut() {
                        m.remove("target");
                    }
                    Ok(())
                })?;
            }
        }
        self.remove(r, &PGW, v["id"].as_str().unwrap_or_default())?;
        Ok(())
    }

    pub(crate) fn create_fip(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let mut body = body;
        let target = body.remove("target");
        if target.is_none() && body.get("zone").is_none() {
            return Err(invalid("zone or target is required"));
        }
        let n = self.all(r, &FIP).len() as u32;
        let mut v = self.skeleton(r, &FIP, body, None)?;
        let addr = Ipv4Addr::from(u32::from(Ipv4Addr::new(52, 116, 0, 10)) + n * 7 % 65000);
        v.insert("address".into(), json!(addr.to_string()));
        if let Some(t) = target {
            let nic = crate::id_of(&t).unwrap_or_default().to_string();
            let (inst, n) = self
                .nic_owner(r, &nic)
                .ok_or_else(|| mcle_cloud_ibm::access::not_found("Network interface", &nic))?;
            v.insert("target".into(), n.clone());
            v.insert("zone".into(), inst["zone"].clone());
        }
        let v = Value::Object(v);
        self.put(r, &FIP, &v)?;
        Ok(v)
    }

    pub(crate) fn check_fip_delete(&self, v: &Value) -> Result<(), CloudError> {
        if v["target"]["resource_type"] == "public_gateway" && v["_owned"] != true {
            return Err(conflict("The floating IP is in use by a public gateway")
                .with_code("floating_ip_in_use"));
        }
        Ok(())
    }
}
