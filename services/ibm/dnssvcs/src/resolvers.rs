//! Custom resolvers with their locations and forwarding rules, and global load balancers with
//! their pools and monitors. They are configuration only: nothing is forwarded or health
//! checked, and resolvers and origins report healthy.

use crate::{bad, strip, DnsSvcs, Req};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{conflict, Kind};
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};

static RESOLVER: Kind = Kind::new("dns.custom_resolver", "Custom resolver");
static RULE: Kind = Kind::new("dns.forwarding_rule", "Forwarding rule");
static CLEAR: Kind = Kind::new("dns.clear_cache", "Clear cache action");
static POOL: Kind = Kind::new("dns.pool", "Pool");
static MONITOR: Kind = Kind::new("dns.monitor", "Monitor");
static BALANCER: Kind = Kind::new("dns.load_balancer", "Load balancer");

fn page(r: &Req, key: &str, items: Vec<Value>) -> OpOutput {
    let n = |k: &str, d: usize| r.input.query(k).and_then(|v| v.parse().ok()).unwrap_or(d);
    let (offset, limit) = (n("offset", 0), n("limit", 200));
    let total = items.len();
    let shown: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
    let href = |o: usize| json!({"href": format!("{}?offset={o}&limit={limit}", r.input.path)});
    OpOutput::json(
        json!({"offset": offset, "limit": limit, "count": shown.len(),
        "total_count": total, "first": href(0),
        "last": href(total.saturating_sub(1) / limit.max(1) * limit), key: shown}),
    )
}

fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str, CloudError> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(format!("{k} is required")))
}

/// Copies the fields `body` sets among `fields` onto `v`.
fn merge(v: &mut Value, body: &Value, fields: &[&str]) {
    for k in fields {
        if let Some(x) = body.get(k).filter(|x| !x.is_null()) {
            v[*k] = x.clone();
        }
    }
}

const POOL_FIELDS: [&str; 9] = [
    "name",
    "description",
    "enabled",
    "healthy_origins_threshold",
    "origins",
    "monitor",
    "notification_channel",
    "healthcheck_region",
    "healthcheck_subnets",
];
const MONITOR_FIELDS: [&str; 13] = [
    "name",
    "description",
    "type",
    "port",
    "interval",
    "retries",
    "timeout",
    "method",
    "path",
    "headers",
    "allow_insecure",
    "expected_codes",
    "expected_body",
];
const BALANCER_FIELDS: [&str; 7] = [
    "name",
    "description",
    "enabled",
    "ttl",
    "fallback_pool",
    "default_pools",
    "az_pools",
];

impl DnsSvcs {
    fn owned(&self, r: &Req, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        self.records
            .find(r.ctx, kind, &format!("{}/{id}", r.instance))
            .ok_or_else(|| not_found(kind.noun, id))
    }

    fn all_of(&self, r: &Req, kind: &Kind) -> Vec<Value> {
        self.records.children(r.ctx, kind, "_instance", &r.instance)
    }

    fn save(&self, r: &Req, kind: &Kind, v: &Value) -> Result<(), CloudError> {
        let id = v["id"].as_str().unwrap_or_default();
        self.records
            .put(r.ctx, kind, &format!("{}/{id}", r.instance), v)
    }

    fn remove(&self, r: &Req, kind: &Kind, id: &str) -> Result<(), CloudError> {
        self.records
            .delete(r.ctx, kind, &format!("{}/{id}", r.instance))
            .map(|_| ())
    }

    /// Stamps a new object with its id and times and stores it.
    fn insert(&self, r: &Req, kind: &Kind, mut v: Value) -> Result<Value, CloudError> {
        let id = self.records.uuid();
        let now = self.records.now();
        if v["id"].is_null() {
            v["id"] = json!(id);
        }
        v["created_on"] = json!(now);
        v["modified_on"] = json!(now);
        v["_instance"] = json!(r.instance);
        let key = format!("{}/{}", r.instance, v["id"].as_str().unwrap_or_default());
        self.records.create(r.ctx, kind, &key, v.clone())?;
        Ok(v)
    }

    fn touch(&self, r: &Req, kind: &Kind, v: &mut Value) -> Result<OpOutput, CloudError> {
        v["modified_on"] = json!(self.records.now());
        self.save(r, kind, v)?;
        Ok(OpOutput::json(strip(v)))
    }

    fn location(&self, body: &Value) -> Result<Value, CloudError> {
        let subnet = text(body, "subnet_crn")?;
        if !subnet.starts_with("crn:") || !subnet.contains(":subnet:") {
            return Err(bad("subnet_crn must be a VPC subnet CRN"));
        }
        let id = self.records.uuid();
        let octet = u8::from_str_radix(&id[..2], 16).unwrap_or(1).clamp(4, 250);
        let enabled = body["enabled"] == true;
        Ok(json!({"id": id, "subnet_crn": subnet, "enabled": enabled,
            "healthy": enabled, "dns_server_ip": format!("10.240.0.{octet}")}))
    }

    fn resolver_view(&self, v: &Value) -> Value {
        let mut out = strip(v);
        out["health"] = json!(if v["enabled"] == true {
            "HEALTHY"
        } else {
            "CRITICAL"
        });
        out
    }

    pub(crate) fn resolvers(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        match op {
            "list_custom_resolvers" => {
                let items: Vec<Value> = self
                    .all_of(r, &RESOLVER)
                    .iter()
                    .map(|v| self.resolver_view(v))
                    .collect();
                return Ok(OpOutput::json(json!({"custom_resolvers": items})));
            }
            "create_custom_resolver" => {
                let name = text(body, "name")?;
                if self.all_of(r, &RESOLVER).iter().any(|v| v["name"] == name) {
                    return Err(conflict(format!("A custom resolver named {name} exists")));
                }
                let locations: Vec<Value> = body["locations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| self.location(l))
                    .collect::<Result<_, _>>()?;
                if locations.len() > 3 {
                    return Err(bad("A custom resolver has at most three locations"));
                }
                let mut v = json!({"name": name, "enabled": false, "locations": locations,
                    "description": body["description"].as_str().unwrap_or_default(),
                    "profile": "essential", "allow_disruptive_updates": false});
                merge(&mut v, body, &["profile", "allow_disruptive_updates"]);
                let v = self.insert(r, &RESOLVER, v)?;
                self.insert(
                    r,
                    &RULE,
                    json!({"type": "default", "match": ".", "description": "",
                        "forward_to": ["161.26.0.7", "161.26.0.8"], "_resolver": v["id"]}),
                )?;
                return Ok(OpOutput::json(self.resolver_view(&v)));
            }
            _ => {}
        }
        let rid = r.p("resolver_id");
        let mut resolver = self.owned(r, &RESOLVER, rid)?;
        let locations = resolver["locations"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let enabled = |l: &[Value]| l.iter().any(|x| x["enabled"] == true);
        match op {
            "get_custom_resolver" => Ok(OpOutput::json(self.resolver_view(&resolver))),
            "update_custom_resolver" => {
                merge(
                    &mut resolver,
                    body,
                    &["name", "description", "enabled", "profile"],
                );
                if body["enabled"] == true && !enabled(&locations) {
                    return Err(bad("Enable at least one location first"));
                }
                self.touch(r, &RESOLVER, &mut resolver)?;
                Ok(OpOutput::json(self.resolver_view(&resolver)))
            }
            "delete_custom_resolver" => {
                if resolver["enabled"] == true {
                    return Err(bad("Disable the custom resolver before deleting it"));
                }
                for (kind, field) in [(&RULE, "_resolver"), (&CLEAR, "_resolver")] {
                    for x in self.all_of(r, kind) {
                        if x[field] == rid {
                            self.remove(r, kind, x["id"].as_str().unwrap_or_default())?;
                        }
                    }
                }
                self.remove(r, &RESOLVER, rid)?;
                Ok(OpOutput::empty(204))
            }
            "add_custom_resolver_location" => {
                if locations.len() >= 3 {
                    return Err(bad("A custom resolver has at most three locations"));
                }
                let location = self.location(body)?;
                let mut all = locations;
                all.push(location.clone());
                resolver["locations"] = json!(all);
                self.touch(r, &RESOLVER, &mut resolver)?;
                Ok(OpOutput::json(location))
            }
            "update_custom_resolver_location" | "delete_custom_resolver_location" => {
                let lid = r.p("location_id");
                let mut all = locations;
                let i = all
                    .iter()
                    .position(|l| l["id"] == lid)
                    .ok_or_else(|| not_found("Location", lid))?;
                if op == "delete_custom_resolver_location" {
                    if all[i]["enabled"] == true {
                        return Err(bad("Disable the location before deleting it"));
                    }
                    all.remove(i);
                } else {
                    merge(&mut all[i], body, &["enabled", "subnet_crn"]);
                    all[i]["healthy"] = all[i]["enabled"].clone();
                    if resolver["enabled"] == true && !enabled(&all) {
                        return Err(bad("An enabled resolver needs an enabled location"));
                    }
                }
                let out = all.get(i).cloned();
                resolver["locations"] = json!(all);
                self.touch(r, &RESOLVER, &mut resolver)?;
                Ok(match out {
                    Some(l) if op.starts_with("update") => OpOutput::json(l),
                    _ => OpOutput::empty(204),
                })
            }
            "update_cr_locations_order" => {
                let order: Vec<&str> = body["locations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let ordered: Vec<Value> = order
                    .iter()
                    .filter_map(|id| locations.iter().find(|l| l["id"] == *id).cloned())
                    .collect();
                if ordered.len() != locations.len() || order.len() != locations.len() {
                    return Err(bad("locations must list every location id once"));
                }
                resolver["locations"] = json!(ordered);
                self.touch(r, &RESOLVER, &mut resolver)?;
                Ok(OpOutput::json(self.resolver_view(&resolver)))
            }
            "clear_custom_resolver_cache" => {
                // The resolver holds no cache, so there is nothing left to do.
                let now = self.records.now();
                let v = self.insert(
                    r,
                    &CLEAR,
                    json!({"status": "success", "_resolver": rid, "expires_on": now}),
                )?;
                Ok(OpOutput::json_status(202, strip(&v)))
            }
            "list_clear_cache_actions" | "get_clear_cache_action" => {
                let actions = self
                    .all_of(r, &CLEAR)
                    .into_iter()
                    .filter(|a| a["_resolver"] == rid);
                if op.starts_with("list") {
                    let items: Vec<Value> = actions.map(|a| strip(&a)).collect();
                    return Ok(OpOutput::json(
                        json!({"count": items.len(), "clear_cache_actions": items}),
                    ));
                }
                let id = r.p("action_id");
                let mut actions = actions;
                actions
                    .find(|a| a["id"] == id)
                    .map(|a| OpOutput::json(strip(&a)))
                    .ok_or_else(|| not_found("Clear cache action", id))
            }
            _ => self.rules(r, rid, op),
        }
    }

    fn rules(&self, r: &Req, resolver: &str, op: &str) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        let mine = || {
            self.all_of(r, &RULE)
                .into_iter()
                .filter(|x| x["_resolver"] == resolver)
                .collect::<Vec<_>>()
        };
        let found = || {
            let id = r.p("rule_id");
            mine()
                .into_iter()
                .find(|x| x["id"] == id)
                .ok_or_else(|| not_found("Forwarding rule", id))
        };
        let check_targets = |v: &Value| {
            let ok = v["forward_to"].as_array().is_some_and(|a| {
                !a.is_empty()
                    && a.iter().all(|x| {
                        x.as_str()
                            .is_some_and(|s| s.parse::<std::net::IpAddr>().is_ok())
                    })
            });
            match ok {
                true => Ok(()),
                false => Err(bad("forward_to must list IP addresses")),
            }
        };
        match op {
            "list_forwarding_rules" => Ok(page(
                r,
                "forwarding_rules",
                mine().iter().map(strip).collect(),
            )),
            "create_forwarding_rule" => {
                if body["type"].as_str().is_some_and(|t| t != "zone") {
                    return Err(bad("type must be zone"));
                }
                let name = text(body, "match")?;
                check_targets(body)?;
                if mine().iter().any(|x| x["match"] == name) {
                    return Err(conflict(format!("A rule matching {name} already exists")));
                }
                let v = json!({"type": "zone", "match": name, "forward_to": body["forward_to"],
                    "description": body["description"].as_str().unwrap_or_default(),
                    "_resolver": resolver});
                Ok(OpOutput::json(strip(&self.insert(r, &RULE, v)?)))
            }
            "get_forwarding_rule" => Ok(OpOutput::json(strip(&found()?))),
            "update_forwarding_rule" => {
                let mut v = found()?;
                merge(&mut v, body, &["description", "match", "forward_to"]);
                check_targets(&v)?;
                self.touch(r, &RULE, &mut v)
            }
            "delete_forwarding_rule" => {
                let v = found()?;
                if v["type"] == "default" {
                    return Err(bad("The default forwarding rule cannot be deleted"));
                }
                self.remove(r, &RULE, v["id"].as_str().unwrap_or_default())?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(CloudError::not_implemented("dnssvcs", op)),
        }
    }

    fn check_pool(&self, r: &Req, v: &mut Value) -> Result<(), CloudError> {
        text(v, "name")?;
        let origins = v["origins"]
            .as_array()
            .filter(|o| !o.is_empty())
            .ok_or_else(|| bad("origins is required"))?;
        let mut out = Vec::new();
        for o in origins {
            text(o, "name")?;
            text(o, "address")?;
            let mut o: Map<String, Value> = o.as_object().cloned().unwrap_or_default();
            o.entry("enabled").or_insert(json!(true));
            o.entry("description").or_insert(json!(""));
            out.push(Value::Object(o));
        }
        v["origins"] = json!(out);
        if let Some(m) = v["monitor"].as_str().filter(|m| !m.is_empty()) {
            self.owned(r, &MONITOR, m)?;
        }
        Ok(())
    }

    fn check_balancer(&self, r: &Req, zone: &Value, v: &mut Value) -> Result<(), CloudError> {
        let name = text(v, "name")?.to_ascii_lowercase();
        let zone_name = zone["name"].as_str().unwrap_or_default();
        v["name"] = json!(
            if name == zone_name || name.ends_with(&format!(".{zone_name}")) {
                name
            } else {
                format!("{name}.{zone_name}")
            }
        );
        let fallback = text(v, "fallback_pool")?;
        let pools = v["default_pools"]
            .as_array()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| bad("default_pools is required"))?;
        for p in pools.iter().filter_map(Value::as_str).chain([fallback]) {
            self.owned(r, &POOL, p)?;
        }
        Ok(())
    }

    fn pool_view(&self, v: &Value) -> Value {
        let mut out = strip(v);
        out["health"] = json!(if v["enabled"] == false {
            "CRITICAL"
        } else {
            "HEALTHY"
        });
        for o in out["origins"].as_array_mut().into_iter().flatten() {
            o["health"] = json!(o["enabled"] != false);
            o["health_failure_reason"] = json!("");
        }
        out
    }

    /// Pools and monitors of an instance, and the load balancers of a zone.
    pub(crate) fn balancing(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        let (verb, noun) = op.split_once('_').unwrap_or((op, ""));
        let zone = match noun.starts_with("load_balancer") {
            true => Some(self.zone(r)?),
            false => None,
        };
        let (kind, fields, id, list): (&Kind, &[&str], _, _) = match noun {
            "pool" | "pools" => (&POOL, &POOL_FIELDS, r.p("pool_id"), "pools"),
            "monitor" | "monitors" => (&MONITOR, &MONITOR_FIELDS, r.p("monitor_id"), "monitors"),
            _ => (&BALANCER, &BALANCER_FIELDS, r.p("lb_id"), "load_balancers"),
        };
        let view = |v: &Value| match list {
            "pools" => self.pool_view(v),
            "load_balancers" => {
                let mut out = strip(v);
                out["health"] = json!("HEALTHY");
                out
            }
            _ => strip(v),
        };
        let in_zone = |v: &Value| {
            zone.as_ref()
                .is_none_or(|z| v["_zone"] == z["id"].as_str().unwrap_or_default())
        };
        let check = |v: &mut Value| match list {
            "pools" => self.check_pool(r, v),
            "monitors" => text(v, "name").map(|_| ()),
            _ => match &zone {
                Some(z) => self.check_balancer(r, z, v),
                None => Ok(()),
            },
        };
        match verb {
            "list" => Ok(page(
                r,
                list,
                self.all_of(r, kind)
                    .iter()
                    .filter(|v| in_zone(v))
                    .map(view)
                    .collect(),
            )),
            "create" => {
                let mut v = match list {
                    "pools" => json!({"description": "", "enabled": true,
                        "healthy_origins_threshold": 1}),
                    "monitors" => json!({"description": "", "type": "HTTP", "port": 80,
                        "interval": 60, "retries": 1, "timeout": 5}),
                    _ => json!({"description": "", "enabled": true, "ttl": 60, "az_pools": []}),
                };
                merge(&mut v, body, fields);
                check(&mut v)?;
                if let Some(z) = &zone {
                    v["_zone"] = z["id"].clone();
                }
                if self
                    .all_of(r, kind)
                    .iter()
                    .any(|x| x["name"] == v["name"] && in_zone(x))
                {
                    return Err(conflict(format!("{} already exists", kind.noun)));
                }
                Ok(OpOutput::json(view(&self.insert(r, kind, v)?)))
            }
            _ => {
                let mut v = self.owned(r, kind, id)?;
                if !in_zone(&v) {
                    return Err(not_found(kind.noun, id));
                }
                match verb {
                    "get" => Ok(OpOutput::json(view(&v))),
                    "update" => {
                        merge(&mut v, body, fields);
                        check(&mut v)?;
                        self.touch(r, kind, &mut v)?;
                        Ok(OpOutput::json(view(&v)))
                    }
                    _ => {
                        let used = match list {
                            "pools" => self.all_of(r, &BALANCER).iter().any(|b| {
                                b["fallback_pool"] == id
                                    || b["default_pools"]
                                        .as_array()
                                        .is_some_and(|p| p.iter().any(|x| x == id))
                            }),
                            "monitors" => self.all_of(r, &POOL).iter().any(|p| p["monitor"] == id),
                            _ => false,
                        };
                        if used {
                            return Err(conflict(format!("The {} is in use", kind.noun)));
                        }
                        self.remove(r, kind, id)?;
                        Ok(OpOutput::empty(204))
                    }
                }
            }
        }
    }
}
