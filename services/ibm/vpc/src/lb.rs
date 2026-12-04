//! Load balancers with their pools and listeners.

use crate::statics::lb_profile;
use crate::{invalid, Req, Vpc, LB, LISTENER, POOL, SG, SUBNET, VPC};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::conflict;
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

const ALGORITHMS: [&str; 3] = ["round_robin", "weighted_round_robin", "least_connections"];
const PROTOCOLS: [&str; 4] = ["http", "https", "tcp", "udp"];

fn one_of(field: &str, v: Option<&str>, allowed: &[&str]) -> Result<String, CloudError> {
    match v {
        Some(x) if allowed.contains(&x) => Ok(x.to_string()),
        _ => Err(invalid(format!(
            "{field} must be one of {}",
            allowed.join(", ")
        ))),
    }
}

impl Vpc {
    pub(crate) fn create_lb(&self, r: &Req, body: Map<String, Value>) -> Result<Value, CloudError> {
        let subnets = body
            .get("subnets")
            .and_then(Value::as_array)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("subnets is required"))?
            .iter()
            .map(|s| self.resolve(r, &SUBNET, s))
            .collect::<Result<Vec<_>, _>>()?;
        let vpc = self.get(
            r,
            &VPC,
            subnets[0]["vpc"]["id"].as_str().unwrap_or_default(),
        )?;
        let is_public = body
            .get("is_public")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let pname = body
            .get("profile")
            .and_then(|p| p["name"].as_str())
            .unwrap_or("dynamic")
            .to_string();
        let prof =
            lb_profile(r, &pname).ok_or_else(|| not_found("Load balancer profile", &pname))?;
        let network = prof["family"] != "application";
        let groups = match body.get("security_groups").and_then(Value::as_array) {
            Some(gs) => gs
                .iter()
                .map(|g| self.resolve(r, &SG, g).map(|g| self.reference(&g)))
                .collect::<Result<Vec<_>, _>>()?,
            None if network => vec![],
            None => vec![self.reference(
                &self.get(
                    r,
                    &SG,
                    vpc["default_security_group"]["id"]
                        .as_str()
                        .unwrap_or_default(),
                )?,
            )],
        };
        let mut rest = body;
        for k in [
            "subnets",
            "profile",
            "security_groups",
            "listeners",
            "pools",
        ] {
            rest.remove(k);
        }
        let mut v = self.skeleton(r, &LB, rest, None)?;
        let id = v["id"].as_str().unwrap_or_default().to_string();
        let short = id[5..13].to_string();
        let private: Vec<Value> = subnets
            .iter()
            .map(|s| {
                let (_, a) = self.allocate(r, s["id"].as_str().unwrap_or_default())?;
                let rip = format!("0717-{}", self.records.uuid());
                Ok(json!({"address": a, "id": rip, "name": format!("mcle-lb-ip-{}", &rip[5..13]),
                    "href": format!("{}/subnets/{}/reserved_ips/{rip}", r.base(), s["id"].as_str().unwrap_or_default()),
                    "resource_type": "subnet_reserved_ip"}))
            })
            .collect::<Result<_, CloudError>>()?;
        let public: Vec<Value> = if is_public {
            (0..subnets.len())
                .map(|i| json!({"address": format!("169.63.{}.{}", 100 + i, 10 + private.len())}))
                .collect()
        } else {
            vec![]
        };
        for (k, d) in [
            ("is_public", json!(is_public)),
            ("is_private_path", json!(pname == "network-private-path")),
            (
                "access_mode",
                json!(if is_public { "public" } else { "private" }),
            ),
            ("availability", json!("subnet")),
            (
                "hostname",
                json!(format!("{short}-{}.lb.appdomain.cloud", r.region)),
            ),
            ("profile", prof),
            ("operating_status", json!("online")),
            (
                "subnets",
                json!(subnets
                    .iter()
                    .map(|s| self.reference(s))
                    .collect::<Vec<_>>()),
            ),
            ("private_ips", json!(private)),
            ("public_ips", json!(public)),
            ("security_groups", json!(groups)),
            ("security_groups_supported", json!(true)),
            ("logging", json!({"datapath": {"active": false}})),
            ("route_mode", json!(false)),
            ("udp_supported", json!(network)),
            ("source_ip_session_persistence_supported", json!(network)),
            ("instance_groups_supported", json!(!network)),
            ("asymmetric_routing_supported", json!(false)),
            ("mtls_supported", json!(false)),
            ("failsafe_policy_actions", json!(["forward", "fail"])),
            ("attached_load_balancer_pool_members", json!([])),
            (
                "_subnets",
                json!(subnets.iter().map(|s| s["id"].clone()).collect::<Vec<_>>()),
            ),
        ] {
            v.entry(k).or_insert(d);
        }
        let v = Value::Object(v);
        self.put(r, &LB, &v)?;
        Ok(v)
    }

    pub(crate) fn create_pool(
        &self,
        r: &Req,
        body: Map<String, Value>,
        lb: &str,
    ) -> Result<Value, CloudError> {
        let algorithm = one_of(
            "algorithm",
            body.get("algorithm").and_then(Value::as_str),
            &ALGORITHMS,
        )?;
        let protocol = one_of(
            "protocol",
            body.get("protocol").and_then(Value::as_str),
            &PROTOCOLS,
        )?;
        let hm = body
            .get("health_monitor")
            .cloned()
            .ok_or_else(|| invalid("health_monitor is required"))?;
        let (delay, retries, timeout) = (
            hm["delay"].as_u64().unwrap_or(5),
            hm["max_retries"].as_u64().unwrap_or(2),
            hm["timeout"].as_u64().unwrap_or(2),
        );
        if timeout >= delay {
            return Err(invalid(
                "health_monitor.timeout must be less than health_monitor.delay",
            ));
        }
        let hm_type = one_of(
            "health_monitor.type",
            hm["type"].as_str(),
            &["http", "https", "tcp"],
        )?;
        let mut monitor =
            json!({"delay": delay, "max_retries": retries, "timeout": timeout, "type": hm_type});
        if hm_type != "tcp" {
            monitor["url_path"] = json!(hm["url_path"].as_str().unwrap_or("/"));
        }
        if let Some(p) = hm["port"].as_u64() {
            monitor["port"] = json!(p);
        }
        let mut rest = body;
        rest.remove("health_monitor");
        rest.remove("members");
        let mut v = self.skeleton(r, &POOL, rest, Some(lb))?;
        v.insert("algorithm".into(), json!(algorithm));
        v.insert("protocol".into(), json!(protocol));
        v.insert("health_monitor".into(), monitor);
        v.entry("proxy_protocol").or_insert(json!("disabled"));
        v.insert("members".into(), json!([]));
        v.insert(
            "failsafe_policy".into(),
            json!({"action": "fail", "healthy_member_threshold_count": 0}),
        );
        let v = Value::Object(v);
        self.put(r, &POOL, &v)?;
        Ok(v)
    }

    pub(crate) fn create_listener(
        &self,
        r: &Req,
        body: Map<String, Value>,
        lb: &str,
    ) -> Result<Value, CloudError> {
        let protocol = one_of(
            "protocol",
            body.get("protocol").and_then(Value::as_str),
            &PROTOCOLS,
        )?;
        let port = body
            .get("port")
            .or_else(|| body.get("port_min"))
            .and_then(Value::as_u64)
            .filter(|p| (1..=65535).contains(p))
            .ok_or_else(|| invalid("port must be from 1 to 65535"))?;
        if self.children(r, &LISTENER, lb).iter().any(|l| {
            l["port"] == port
                && l["protocol"].as_str().map(|p| p == "udp") == Some(protocol == "udp")
        }) {
            return Err(
                conflict(format!("A listener on port {port} already exists"))
                    .with_code("load_balancer_listener_duplicate_port"),
            );
        }
        if let Some(pool) = body.get("default_pool").and_then(crate::id_of) {
            let p = self.get(r, &POOL, pool)?;
            if p["_parent"] != lb {
                return Err(invalid("default_pool must belong to the load balancer"));
            }
        }
        if protocol == "https" && body.get("certificate_instance").is_none() {
            return Err(invalid(
                "certificate_instance is required for https listeners",
            ));
        }
        let mut v = self.skeleton(r, &LISTENER, body, Some(lb))?;
        v.remove("name");
        v.insert("port".into(), json!(port));
        v.insert("port_min".into(), json!(port));
        v.insert("port_max".into(), json!(port));
        for (k, d) in [
            ("accept_proxy_protocol", json!(false)),
            ("idle_connection_timeout", json!(50)),
            ("policies", json!([])),
        ] {
            v.entry(k).or_insert(d);
        }
        let v = Value::Object(v);
        self.put(r, &LISTENER, &v)?;
        Ok(v)
    }
}
