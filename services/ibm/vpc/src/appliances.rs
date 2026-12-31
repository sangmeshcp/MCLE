//! VPN, load balancer listener policies, endpoint gateways, public address ranges, dedicated
//! hosts, placement groups and custom images. No traffic flows through any of them.

use crate::network::in_block;
use crate::{
    invalid, page, view, Kind, Req, Vpc, ADDRESS_RANGE, DEDICATED_GROUP, DEDICATED_HOST,
    ENDPOINT_GATEWAY, IKE, IMAGE, IPSEC, LB, LB_POLICY, LB_RULE, LISTENER, MEMBER, PLACEMENT, POOL,
    RESERVED_IP, SUBNET, VOLUME, VPC, VPN_CONNECTION, VPN_GATEWAY,
};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict};
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};

/// `(name, vcpus, memory GB, family)` of the dedicated host profiles.
const HOST_PROFILES: [(&str, u64, u64, &str); 3] = [
    ("bx2-host-152x608", 152, 608, "balanced"),
    ("cx2-host-152x304", 152, 304, "compute"),
    ("mx2-host-152x1216", 152, 1216, "memory"),
];

const PLACEMENT_STRATEGIES: [&str; 2] = ["host_spread", "power_spread"];

/// The deprecated single field of each proposal of a VPN policy, and the list that replaced it.
fn proposals(kind: &Kind) -> &'static [(&'static str, &'static str)] {
    if std::ptr::eq(kind, &IKE) {
        &[
            ("authentication_algorithm", "authentication_algorithms"),
            ("encryption_algorithm", "encryption_algorithms"),
            ("dh_group", "dh_groups"),
        ]
    } else {
        &[
            ("authentication_algorithm", "authentication_algorithms"),
            ("encryption_algorithm", "encryption_algorithms"),
            ("pfs", "pfs_groups"),
        ]
    }
}

/// Fills in whichever of the single field and the list a request leaves out.
fn policy_proposals(kind: &Kind, body: &mut Map<String, Value>) -> Result<(), CloudError> {
    for (one, many) in proposals(kind) {
        // Null means "unchanged" in a patch, and "absent" when creating.
        for key in [*one, *many] {
            if body.get(key).is_some_and(Value::is_null) {
                body.remove(key);
            }
        }
        match (body.get(*one).cloned(), body.get(*many).cloned()) {
            (Some(_), Some(_)) => {
                return Err(invalid(format!("Specify only one of {one} and {many}")));
            }
            (Some(v), None) => {
                body.insert((*many).into(), json!([v]));
            }
            (None, Some(list)) => {
                let single = match list.as_array().map(Vec::as_slice) {
                    Some(items) if items.iter().any(Value::is_null) => {
                        return Err(invalid(format!("{many} must not contain null")));
                    }
                    Some([v]) => v.clone(),
                    Some([_, ..]) if *one == "dh_group" => json!(65535),
                    Some([_, ..]) => json!("multiple"),
                    _ => return Err(invalid(format!("{many} must not be empty"))),
                };
                body.insert((*one).into(), single);
            }
            (None, None) => {}
        }
    }
    Ok(())
}

/// Version 1 of IKE negotiates one of each.
fn check_ike_version(policy: &Map<String, Value>) -> Result<(), CloudError> {
    if policy.get("ike_version") != Some(&json!(1)) {
        return Ok(());
    }
    for (_, many) in proposals(&IKE) {
        let list = policy.get(*many).and_then(Value::as_array);
        if list.is_some_and(|l| l.len() > 1) {
            return Err(invalid(format!(
                "{many} must have exactly one item when ike_version is 1"
            )));
        }
    }
    Ok(())
}

impl Vpc {
    pub(crate) fn create_vpn_gateway(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let subnet = body
            .get("subnet")
            .ok_or_else(|| invalid("subnet is required"))?;
        let subnet = self.resolve(r, &SUBNET, subnet)?;
        let mode = body
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("route")
            .to_string();
        if !matches!(mode.as_str(), "route" | "policy") {
            return Err(invalid("mode must be route or policy"));
        }
        body.insert("mode".into(), json!(mode));
        let sid = subnet["id"].as_str().unwrap_or_default().to_string();
        let mut v = self.skeleton(r, &VPN_GATEWAY, body, None)?;
        let mut members = Vec::new();
        for (i, role) in ["active", "standby"].iter().enumerate() {
            let (_, private) = self.allocate(r, &sid)?;
            let role = if mode == "route" { "active" } else { role };
            members.push(json!({
                "role": role, "lifecycle_state": "stable", "lifecycle_reasons": [],
                "health_state": "ok", "health_reasons": [],
                "public_ip": {"address": format!("192.0.2.{}", 10 + i)},
                "private_ip": {"address": private},
            }));
        }
        v.insert("members".into(), json!(members));
        v.insert("vpc".into(), subnet["vpc"].clone());
        v.insert("subnet".into(), self.reference(&subnet));
        for (k, x) in [("health_state", "ok"), ("lifecycle_state", "stable")] {
            v.insert(k.into(), json!(x));
        }
        v.insert("health_reasons".into(), json!([]));
        v.insert("lifecycle_reasons".into(), json!([]));
        if mode == "route" {
            v.insert("local_asn".into(), json!(64520));
            v.insert("advertised_cidrs".into(), json!([]));
        }
        let v = Value::Object(v);
        self.put(r, &VPN_GATEWAY, &v)?;
        Ok(v)
    }

    /// A connection reports `down`: there is no peer to establish it with.
    pub(crate) fn create_vpn_connection(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
        gateway: &str,
    ) -> Result<Value, CloudError> {
        let gw = self.get(r, &VPN_GATEWAY, gateway)?;
        let psk = body.get("psk").and_then(Value::as_str);
        if !psk.is_some_and(|p| (6..=128).contains(&p.len())) {
            return Err(invalid("psk must be 6-128 characters"));
        }
        let mut peer = body.get("peer").cloned().unwrap_or(json!({}));
        if let Some(a) = body.remove("peer_address") {
            peer["address"] = a;
        }
        if peer["address"].is_null() && peer["fqdn"].is_null() {
            return Err(invalid("peer.address or peer.fqdn is required"));
        }
        let mut local = body.get("local").cloned().unwrap_or(json!({}));
        for (from, side) in [("local_cidrs", &mut local), ("peer_cidrs", &mut peer)] {
            if let Some(c) = body.remove(from) {
                side["cidrs"] = c;
            }
        }
        if peer["type"].is_null() {
            peer["type"] = json!(if peer["address"].is_null() {
                "fqdn"
            } else {
                "address"
            });
        }
        if gw["mode"] == "policy" {
            for (name, side) in [("local", &local), ("peer", &peer)] {
                if side["cidrs"].as_array().is_none_or(Vec::is_empty) {
                    return Err(invalid(format!("{name}.cidrs is required in policy mode")));
                }
            }
        }
        for (field, kind) in [("ike_policy", &IKE), ("ipsec_policy", &IPSEC)] {
            if let Some(x) = body.get(field).filter(|x| x.is_object()) {
                let p = self.resolve(r, kind, x)?;
                body.insert(field.into(), self.reference(&p));
            }
        }
        body.entry("admin_state_up").or_insert(json!(true));
        body.entry("establish_mode")
            .or_insert(json!("bidirectional"));
        body.entry("dead_peer_detection")
            .or_insert(json!({"action": "restart", "interval": 2, "timeout": 10}));
        if peer["ike_identity"].is_null() {
            peer["ike_identity"] = match peer["address"].as_str() {
                Some(a) => json!({"type": "ipv4_address", "value": a}),
                None => json!({"type": "fqdn", "value": peer["fqdn"]}),
            };
        }
        if local["ike_identities"].is_null() {
            local["ike_identities"] = json!(gw["members"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| json!({"type": "ipv4_address", "value": m["public_ip"]["address"]}))
                .collect::<Vec<_>>());
        }
        if local["cidrs"].is_null() {
            local["cidrs"] = json!([]);
        }
        if peer["cidrs"].is_null() {
            peer["cidrs"] = json!([]);
        }
        body.insert("local".into(), local);
        body.insert("peer".into(), peer);
        body.insert("mode".into(), gw["mode"].clone());
        body.insert("authentication_mode".into(), json!("psk"));
        let mut v = self.skeleton(r, &VPN_CONNECTION, body, Some(gateway))?;
        v.insert(
            "status_reasons".into(),
            json!([{"code": "cannot_authenticate_connection",
            "message": "MCLE has no VPN peer to establish the connection with"}]),
        );
        v.insert("routing_protocol".into(), json!("none"));
        if gw["mode"] == "route" {
            v.insert(
                "tunnels".into(),
                json!([{"public_ip": gw["members"][0]["public_ip"], "status": "down", "status_reasons": []},
                    {"public_ip": gw["members"][1]["public_ip"], "status": "down", "status_reasons": []}]),
            );
        }
        let v = Value::Object(v);
        self.put(r, &VPN_CONNECTION, &v)?;
        Ok(v)
    }

    pub(crate) fn vpn_cidrs(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let side = if op.contains("_local_") {
            "local"
        } else {
            "peer"
        };
        let id = r.param("id").to_string();
        let conn = self.owned(r, &VPN_CONNECTION, &id)?;
        let mut cidrs = conn[side]["cidrs"].as_array().cloned().unwrap_or_default();
        if op.starts_with("list") {
            return Ok(OpOutput::json(json!({ format!("{side}_cidrs"): cidrs })));
        }
        let cidr = r.param("cidr").replace("%2F", "/").replace("%2f", "/");
        let at = cidrs.iter().position(|c| c == cidr.as_str());
        match op.split('_').next() {
            Some("check") if at.is_none() => return Err(not_found("CIDR", &cidr)),
            Some("check") => return Ok(OpOutput::empty(204)),
            Some("add") if at.is_none() => cidrs.push(json!(cidr)),
            Some("add") => return Ok(OpOutput::empty(204)),
            _ => {
                let i = at.ok_or_else(|| not_found("CIDR", &cidr))?;
                if cidrs.len() == 1 {
                    return Err(conflict("The last CIDR of a connection cannot be removed")
                        .with_code("vpn_connection_cidr_last"));
                }
                cidrs.remove(i);
            }
        }
        self.records
            .modify(r.ctx, &VPN_CONNECTION.store, &id, |v| {
                v[side]["cidrs"] = json!(cidrs);
                Ok(())
            })?;
        Ok(OpOutput::empty(204))
    }

    pub(crate) fn update_security_policy(
        &self,
        r: &Req,
        kind: &'static Kind,
        id: &str,
    ) -> Result<OpOutput, CloudError> {
        let mut patch = r.input.body.as_object().cloned().unwrap_or_default();
        policy_proposals(kind, &mut patch)?;
        let mut after = self.owned(r, kind, id)?;
        records::merge(&mut after, &Value::Object(patch.clone()));
        check_ike_version(after.as_object().unwrap_or(&Map::new()))?;
        self.update_with(r, kind, id, patch)
    }

    pub(crate) fn create_security_policy(
        &self,
        r: &Req,
        kind: &'static Kind,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let ike = std::ptr::eq(kind, &IKE);
        if ike && !body.contains_key("ike_version") {
            return Err(invalid("ike_version is required"));
        }
        policy_proposals(kind, &mut body)?;
        for (one, many) in proposals(kind) {
            if !body.contains_key(*one) {
                return Err(invalid(format!("{many} is required")));
            }
        }
        check_ike_version(&body)?;
        body.entry("key_lifetime")
            .or_insert(json!(if ike { 28800 } else { 3600 }));
        if ike {
            body.insert("negotiation_mode".into(), json!("main"));
        } else {
            body.insert("encapsulation_mode".into(), json!("tunnel"));
            body.insert("transform_protocol".into(), json!("esp"));
        }
        let mut v = self.skeleton(r, kind, body, None)?;
        v.insert("updated_at".into(), v["created_at"].clone());
        let v = Value::Object(v);
        self.put(r, kind, &v)?;
        Ok(v)
    }

    pub(crate) fn connections_using(&self, r: &Req, field: &str, id: &str) -> Vec<Value> {
        self.all(r, &VPN_CONNECTION)
            .iter()
            .filter(|c| c[field]["id"] == id)
            .map(view)
            .collect()
    }

    pub(crate) fn policy_connections(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let (kind, field) = if op.contains("ike") {
            (&IKE, "ike_policy")
        } else {
            (&IPSEC, "ipsec_policy")
        };
        let id = r.param("id");
        self.get(r, kind, id)?;
        Ok(page(r, "connections", self.connections_using(r, field, id)))
    }

    fn policy_target(
        &self,
        r: &Req,
        lb: &str,
        action: &str,
        t: &Value,
    ) -> Result<Value, CloudError> {
        match action {
            "forward_to_pool" | "forward" => {
                let p = self.resolve(r, &POOL, t)?;
                if p["_parent"] != lb {
                    return Err(invalid("target pool must belong to the load balancer"));
                }
                Ok(self.reference(&p))
            }
            "forward_to_listener" => {
                let l = self.resolve(r, &LISTENER, t)?;
                if l["_parent"] != lb {
                    return Err(invalid("target listener must belong to the load balancer"));
                }
                Ok(json!({"id": l["id"], "href": l["href"]}))
            }
            "redirect" | "https_redirect" => {
                if t.is_null() {
                    return Err(invalid("target is required for a redirect"));
                }
                Ok(t.clone())
            }
            "reject" => Ok(Value::Null),
            other => Err(invalid(format!("Unknown policy action {other}"))),
        }
    }

    pub(crate) fn create_lb_policy(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
        listener: &str,
    ) -> Result<Value, CloudError> {
        let lb = r.param("load_balancer_id").to_string();
        let action = body
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("action is required"))?
            .to_string();
        let priority = body
            .get("priority")
            .and_then(Value::as_u64)
            .filter(|p| (1..=10).contains(p))
            .ok_or_else(|| invalid("priority must be from 1 to 10"))?;
        if self
            .children(r, &LB_POLICY, listener)
            .iter()
            .any(|p| p["priority"] == priority && p["action"] == action.as_str())
        {
            return Err(conflict(format!(
                "A {action} policy of priority {priority} already exists"
            ))
            .with_code("load_balancer_listener_policy_priority"));
        }
        let target = body.get("target").cloned().unwrap_or(Value::Null);
        let target = self.policy_target(r, &lb, &action, &target)?;
        let rules = body.remove("rules");
        let mut v = self.skeleton(r, &LB_POLICY, body, Some(listener))?;
        v.insert("rules".into(), json!([]));
        if target.is_null() {
            v.remove("target");
        } else {
            v.insert("target".into(), target);
        }
        let id = v["id"].as_str().unwrap_or_default().to_string();
        let href = format!(
            "{}/load_balancers/{lb}/listeners/{listener}/policies/{id}",
            r.base()
        );
        v.insert("href".into(), json!(href));
        let v = Value::Object(v);
        self.put(r, &LB_POLICY, &v)?;
        for rule in rules
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let rule = rule.as_object().cloned().unwrap_or_default();
            if let Err(e) = self.create_lb_rule(r, rule, &id) {
                self.cascade(r, &LB_POLICY, &id)?;
                return Err(e);
            }
        }
        Ok(v)
    }

    pub(crate) fn update_lb_policy(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let cur = self.owned(r, &LB_POLICY, id)?;
        if let Some(t) = r.input.body.get("target").filter(|t| !t.is_null()) {
            let lb = r.param("load_balancer_id");
            let target =
                self.policy_target(r, lb, cur["action"].as_str().unwrap_or_default(), t)?;
            self.records.modify(r.ctx, &LB_POLICY.store, id, |v| {
                v["target"] = target;
                Ok(())
            })?;
        }
        let body = &r.input.body;
        let (v, ()) = self.records.modify(r.ctx, &LB_POLICY.store, id, |v| {
            for k in ["name", "priority"] {
                if let Some(x) = body.get(k).filter(|x| !x.is_null()) {
                    v[k] = x.clone();
                }
            }
            Ok(())
        })?;
        Ok(OpOutput::json(self.render(r, &LB_POLICY, &v)))
    }

    pub(crate) fn create_lb_rule(
        &self,
        r: &Req,
        body: Map<String, Value>,
        policy: &str,
    ) -> Result<Value, CloudError> {
        let text = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or_default();
        if !matches!(text("condition"), "contains" | "equals" | "matches_regex") {
            return Err(invalid(
                "condition must be contains, equals or matches_regex",
            ));
        }
        if !matches!(
            text("type"),
            "header" | "hostname" | "path" | "query" | "body" | "sni_hostname"
        ) {
            return Err(invalid("Unknown rule type"));
        }
        if body.get("value").and_then(Value::as_str).is_none() {
            return Err(invalid("value is required"));
        }
        let mut v = self.skeleton(r, &LB_RULE, body, Some(policy))?;
        v.remove("name");
        let id = v["id"].as_str().unwrap_or_default().to_string();
        if let Some(p) = self.find(r, &LB_POLICY, policy) {
            let href = format!("{}/rules/{id}", p["href"].as_str().unwrap_or_default());
            v.insert("href".into(), json!(href));
        }
        let v = Value::Object(v);
        self.put(r, &LB_RULE, &v)?;
        Ok(v)
    }

    pub(crate) fn replace_members(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let lb = r.param("load_balancer_id");
        self.get(r, &LB, lb)?;
        let pool = r.param("pool_id");
        self.find(r, &POOL, pool)
            .filter(|p| p["_parent"] == lb)
            .ok_or_else(|| not_found("Load balancer pool", pool))?;
        let wanted = r.input.body["members"]
            .as_array()
            .ok_or_else(|| invalid("members is required"))?;
        let mut out = Vec::new();
        for m in wanted {
            let port = m["port"]
                .as_u64()
                .filter(|p| (1..=65535).contains(p))
                .ok_or_else(|| invalid("port must be between 1 and 65535"))?;
            let target = self.member_target(r, &m["target"])?;
            let id = format!("r006-{}", self.records.uuid());
            out.push(
                json!({"id": id, "port": port, "weight": m["weight"].as_u64().unwrap_or(50),
                "target": target, "health": "ok", "provisioning_status": "active",
                "created_at": self.records.now(), "_parent": pool,
                "href": format!("{}/load_balancers/{lb}/pools/{pool}/members/{id}", r.base())}),
            );
        }
        self.remove_children(r, &MEMBER, pool)?;
        for m in &out {
            self.put(r, &MEMBER, m)?;
        }
        Ok(OpOutput::json_status(
            202,
            json!({"members": out.iter().map(view).collect::<Vec<_>>()}),
        ))
    }

    pub(crate) fn create_endpoint_gateway(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let vpc = body.get("vpc").ok_or_else(|| invalid("vpc is required"))?;
        let vpc = self.resolve(r, &VPC, vpc)?;
        let target = body
            .get("target")
            .cloned()
            .ok_or_else(|| invalid("target is required"))?;
        if target["crn"].is_null() && target["name"].is_null() {
            return Err(invalid("target.crn or target.name is required"));
        }
        let ips = body.remove("ips").unwrap_or(json!([]));
        let mut v = self.skeleton(r, &ENDPOINT_GATEWAY, body, None)?;
        let name = v["name"].as_str().unwrap_or_default().to_string();
        let host = target["name"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| {
                let crn = target["crn"].as_str().unwrap_or_default();
                crn.split(':').nth(4).unwrap_or("service").to_string()
            });
        v.insert("vpc".into(), self.reference(&vpc));
        v.insert("lifecycle_state".into(), json!("stable"));
        v.insert("lifecycle_reasons".into(), json!([]));
        v.insert("health_state".into(), json!("ok"));
        v.insert(
            "service_endpoint".into(),
            json!(format!("{name}.{host}.{}.cloud.ibm.com", r.region)),
        );
        v.insert(
            "service_endpoints".into(),
            json!([v["service_endpoint"].clone()]),
        );
        v.entry("allow_dns_resolution_binding")
            .or_insert(json!(true));
        v.entry("dns_resolution_binding_mode")
            .or_insert(json!("disabled"));
        v.entry("security_groups")
            .or_insert(json!([vpc["default_security_group"]]));
        v.insert("ips".into(), json!([]));
        let v = Value::Object(v);
        self.put(r, &ENDPOINT_GATEWAY, &v)?;
        let id = v["id"].as_str().unwrap_or_default();
        for ip in ips.as_array().into_iter().flatten() {
            let done = self
                .endpoint_ip(r, id, ip)
                .and_then(|ip| self.bind_ip(r, id, &ip, true));
            if let Err(e) = done {
                self.remove(r, &ENDPOINT_GATEWAY, id)?;
                return Err(e);
            }
        }
        self.get(r, &ENDPOINT_GATEWAY, id)
    }

    /// The reserved IP a request names, or a new one in the subnet it names.
    fn endpoint_ip(&self, r: &Req, gateway: &str, ip: &Value) -> Result<Value, CloudError> {
        if let Some(id) = crate::id_of(ip) {
            return self.get(r, &RESERVED_IP, id);
        }
        let subnet = self.resolve(r, &SUBNET, &ip["subnet"])?;
        let sid = subnet["id"].as_str().unwrap_or_default();
        let block = subnet["ipv4_cidr_block"].as_str().unwrap_or_default();
        let address = match ip["address"].as_str() {
            Some(a) if !in_block(block, a) => {
                return Err(invalid(format!("Address {a} is not in subnet {block}")))
            }
            Some(a) => a.to_string(),
            None => self.allocate(r, sid)?.1,
        };
        let mut rest = Map::new();
        if let Some(n) = ip.get("name") {
            rest.insert("name".into(), n.clone());
        }
        let mut v = self.skeleton(r, &RESERVED_IP, rest, Some(sid))?;
        v.insert("address".into(), json!(address));
        v.insert(
            "auto_delete".into(),
            json!(ip["auto_delete"].as_bool().unwrap_or(true)),
        );
        v.insert("owner".into(), json!("user"));
        v.insert("target".into(), json!({"id": gateway}));
        let v = Value::Object(v);
        self.put(r, &RESERVED_IP, &v)?;
        Ok(v)
    }

    fn bind_ip(&self, r: &Req, gateway: &str, ip: &Value, add: bool) -> Result<(), CloudError> {
        let id = ip["id"].as_str().unwrap_or_default();
        let entry = json!({"id": ip["id"], "address": ip["address"], "href": ip["href"],
            "name": ip["name"], "resource_type": ip["resource_type"]});
        self.records
            .modify(r.ctx, &ENDPOINT_GATEWAY.store, gateway, |v| {
                let mut list = v["ips"].as_array().cloned().unwrap_or_default();
                list.retain(|x| x["id"] != id);
                if add {
                    list.push(entry.clone());
                }
                v["ips"] = json!(list);
                Ok(())
            })?;
        Ok(())
    }

    pub(crate) fn endpoint_ips(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let gid = r.param("endpoint_gateway_id").to_string();
        let gw = self.get(r, &ENDPOINT_GATEWAY, &gid)?;
        let bound = gw["ips"].as_array().cloned().unwrap_or_default();
        if op.starts_with("list") {
            return Ok(page(r, "ips", bound));
        }
        let id = r.param("id");
        let found = bound.iter().find(|x| x["id"] == id);
        if op.starts_with("add") {
            let ip = self.get(r, &RESERVED_IP, id)?;
            self.bind_ip(r, &gid, &ip, true)?;
            return Ok(OpOutput::json_status(201, view(&ip)));
        }
        let found = found.ok_or_else(|| not_found("Endpoint gateway IP", id))?;
        if op.starts_with("remove") {
            self.bind_ip(r, &gid, found, false)?;
            return Ok(OpOutput::empty(204));
        }
        Ok(OpOutput::json(found.clone()))
    }

    pub(crate) fn create_address_range(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let count = body
            .remove("ipv4_address_count")
            .and_then(|v| v.as_u64())
            .filter(|n| n.is_power_of_two() && (8..=256).contains(n))
            .ok_or_else(|| invalid("ipv4_address_count must be a power of two from 8 to 256"))?;
        let target = body.remove("target");
        let used = self.all(r, &ADDRESS_RANGE).len();
        if used >= 200 {
            return Err(invalid("No public address ranges are left"));
        }
        let mut v = self.skeleton(r, &ADDRESS_RANGE, body, None)?;
        v.insert(
            "cidr".into(),
            json!(format!("198.51.{used}.0/{}", 32 - count.trailing_zeros())),
        );
        v.insert("ipv4_address_count".into(), json!(count));
        v.insert("lifecycle_state".into(), json!("stable"));
        if let Some(t) = target.filter(|t| !t.is_null()) {
            v.insert("target".into(), self.range_target(r, &t)?);
        }
        let v = Value::Object(v);
        self.put(r, &ADDRESS_RANGE, &v)?;
        Ok(v)
    }

    fn range_target(&self, r: &Req, t: &Value) -> Result<Value, CloudError> {
        let vpc = self.resolve(r, &VPC, &t["vpc"])?;
        let zone = t["zone"]["name"]
            .as_str()
            .ok_or_else(|| invalid("target.zone is required"))?;
        Ok(json!({"vpc": self.reference(&vpc), "zone": r.zone(zone)}))
    }

    pub(crate) fn update_address_range(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        self.get(r, &ADDRESS_RANGE, id)?;
        let body = r.input.body.as_object().cloned().unwrap_or_default();
        let target = match body.get("target") {
            Some(Value::Null) => Some(Value::Null),
            Some(t) => Some(self.range_target(r, t)?),
            None => None,
        };
        let (v, ()) = self.records.modify(r.ctx, &ADDRESS_RANGE.store, id, |v| {
            if let Some(n) = body.get("name") {
                v["name"] = n.clone();
            }
            if let (Some(t), Some(o)) = (target, v.as_object_mut()) {
                if t.is_null() {
                    o.remove("target");
                } else {
                    o.insert("target".into(), t);
                }
            }
            Ok(())
        })?;
        Ok(OpOutput::json(view(&v)))
    }

    pub(crate) fn create_placement_group(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        if !body
            .get("strategy")
            .and_then(Value::as_str)
            .is_some_and(|s| PLACEMENT_STRATEGIES.contains(&s))
        {
            return Err(invalid("strategy must be host_spread or power_spread"));
        }
        let mut v = self.skeleton(r, &PLACEMENT, body, None)?;
        v.insert("lifecycle_state".into(), json!("stable"));
        let v = Value::Object(v);
        self.put(r, &PLACEMENT, &v)?;
        Ok(v)
    }

    pub(crate) fn create_host_group(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        for k in ["class", "family", "zone"] {
            if !body.contains_key(k) {
                return Err(invalid(format!("{k} is required")));
            }
        }
        let mut v = self.skeleton(r, &DEDICATED_GROUP, body, None)?;
        v.insert("supported_instance_profiles".into(), json!([]));
        let v = Value::Object(v);
        self.put(r, &DEDICATED_GROUP, &v)?;
        Ok(v)
    }

    pub(crate) fn create_host(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let name = body
            .get("profile")
            .and_then(|p| p["name"].as_str())
            .ok_or_else(|| invalid("profile.name is required"))?;
        let (profile, vcpus, memory, family) = *HOST_PROFILES
            .iter()
            .find(|p| p.0 == name)
            .ok_or_else(|| not_found("Dedicated host profile", name))?;
        let class = &profile[..3];
        let group = body
            .remove("group")
            .ok_or_else(|| invalid("group or zone is required"))?;
        let group = match crate::id_of(&group) {
            Some(id) => self.get(r, &DEDICATED_GROUP, id)?,
            None => {
                let mut g = Map::new();
                g.insert("class".into(), json!(class));
                g.insert("family".into(), json!(family));
                let zone = body
                    .get("zone")
                    .cloned()
                    .ok_or_else(|| invalid("zone is required without a group"))?;
                g.insert("zone".into(), zone);
                if let Some(n) = group.get("name") {
                    g.insert("name".into(), n.clone());
                }
                self.create_host_group(r, g)?
            }
        };
        if group["class"] != class {
            return Err(invalid("The profile does not match the group's class"));
        }
        body.insert("zone".into(), json!({"name": group["zone"]["name"]}));
        body.entry("instance_placement_enabled")
            .or_insert(json!(true));
        let mut v = self.skeleton(r, &DEDICATED_HOST, body, None)?;
        v.insert("group".into(), self.reference(&group));
        for (k, x) in [
            ("vcpu", json!({"architecture": "amd64", "count": vcpus})),
            (
                "available_vcpu",
                json!({"architecture": "amd64", "count": vcpus}),
            ),
            ("memory", json!(memory)),
            ("available_memory", json!(memory)),
            ("socket_count", json!(4)),
            ("numa", json!({"count": 4, "nodes": []})),
            ("state", json!("available")),
            ("lifecycle_state", json!("stable")),
            ("provisionable", json!(true)),
            ("disks", json!([])),
            ("instances", json!([])),
            ("supported_instance_profiles", json!([])),
        ] {
            v.insert(k.into(), x);
        }
        let v = Value::Object(v);
        self.put(r, &DEDICATED_HOST, &v)?;
        Ok(v)
    }

    pub(crate) fn host_profiles(&self, r: &Req, id: Option<&str>) -> Result<OpOutput, CloudError> {
        let one = |p: &(&str, u64, u64, &str)| {
            json!({"name": p.0, "class": &p.0[..3], "family": p.3,
                "href": format!("{}/dedicated_host/profiles/{}", r.base(), p.0),
                "vcpu_count": {"type": "fixed", "value": p.1},
                "memory": {"type": "fixed", "value": p.2},
                "socket_count": {"type": "fixed", "value": 4},
                "vcpu_architecture": {"type": "fixed", "value": "amd64"},
                "disks": [], "supported_instance_profiles": [], "status": "current"})
        };
        Ok(match id {
            Some(id) => OpOutput::json(
                HOST_PROFILES
                    .iter()
                    .find(|p| p.0 == id)
                    .map(one)
                    .ok_or_else(|| not_found("Dedicated host profile", id))?,
            ),
            None => page(r, "profiles", HOST_PROFILES.iter().map(one).collect()),
        })
    }

    /// An image from a volume or an imported file; the file is not read.
    pub(crate) fn create_image(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let volume = match body.remove("source_volume") {
            Some(s) => Some(self.resolve(r, &VOLUME, &s)?),
            None => None,
        };
        let os = match &volume {
            Some(v) => v["operating_system"].clone(),
            None => {
                if body.get("file").and_then(|f| f["href"].as_str()).is_none() {
                    return Err(invalid("file.href or source_volume is required"));
                }
                let name = body
                    .get("operating_system")
                    .and_then(|o| o["name"].as_str())
                    .ok_or_else(|| invalid("operating_system.name is required"))?;
                json!({"name": name, "href": format!("{}/operating_systems/{name}", r.base())})
            }
        };
        let file = body.remove("file");
        let mut v = self.skeleton(r, &IMAGE, body, None)?;
        v.insert("operating_system".into(), os);
        if let Some(mut f) = file {
            f["size"] = json!(1);
            v.insert("file".into(), f);
        } else {
            v.insert("file".into(), json!({"size": 1}));
        }
        if let Some(vol) = volume {
            v.insert("source_volume".into(), self.reference(&vol));
        }
        for (k, x) in [
            ("visibility", json!("private")),
            ("owner_type", json!("user")),
            ("minimum_provisioned_size", json!(100)),
            ("encryption", json!("none")),
            ("status_reasons", json!([])),
        ] {
            v.insert(k.into(), x);
        }
        let v = Value::Object(v);
        self.put(r, &IMAGE, &v)?;
        Ok(v)
    }
}
