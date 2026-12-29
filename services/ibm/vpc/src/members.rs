//! Subnet reserved IPs a user creates, and load balancer pool members.

use crate::network::in_block;
use crate::{invalid, view, Req, Vpc, INSTANCE, LB, MEMBER, POOL, RESERVED_IP, SUBNET};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::conflict;
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};

impl Vpc {
    pub(crate) fn create_reserved_ip(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let sid = r.param("subnet_id").to_string();
        let subnet = self.get(r, &SUBNET, &sid)?;
        let block = subnet["ipv4_cidr_block"].as_str().unwrap_or_default();
        let body = r.input.body.as_object().cloned().unwrap_or_default();
        let taken: Vec<Value> = self
            .reserved_ips(r, &sid)
            .iter()
            .map(|ip| ip["address"].clone())
            .collect();
        let address = match body.get("address").and_then(Value::as_str) {
            Some(a) if !in_block(block, a) => {
                return Err(invalid(format!("Address {a} is not in subnet {block}"))
                    .with_code("reserved_ip_address_invalid"))
            }
            Some(a) if taken.iter().any(|t| t == a) => {
                return Err(conflict(format!("Address {a} is already in use"))
                    .with_code("reserved_ip_address_in_use"))
            }
            Some(a) => a.to_string(),
            None => loop {
                let (_, a) = self.allocate(r, &sid)?;
                if !taken.iter().any(|t| t == a.as_str()) {
                    break a;
                }
            },
        };
        let mut rest = Map::new();
        if let Some(n) = body.get("name") {
            rest.insert("name".into(), n.clone());
        }
        let mut v = self.skeleton(r, &RESERVED_IP, rest, Some(&sid))?;
        v.insert("address".into(), json!(address));
        v.insert(
            "auto_delete".into(),
            json!(body
                .get("auto_delete")
                .and_then(Value::as_bool)
                .unwrap_or(true)),
        );
        v.insert("owner".into(), json!("user"));
        if let Some(t) = body.get("target").filter(|t| !t.is_null()) {
            v.insert("target".into(), t.clone());
        }
        let v = Value::Object(v);
        self.put(r, &RESERVED_IP, &v)?;
        Ok(OpOutput::json_status(201, view(&v)))
    }

    pub(crate) fn change_reserved_ip(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let sid = r.param("subnet_id");
        self.get(r, &SUBNET, sid)?;
        let id = r.param("id");
        let owned = self
            .find(r, &RESERVED_IP, id)
            .is_some_and(|ip| ip["_parent"] == sid);
        if !owned {
            return Err(if self.reserved_ips(r, sid).iter().any(|x| x["id"] == id) {
                conflict("This reserved IP is bound to a resource and is managed by it")
                    .with_code("reserved_ip_in_use")
            } else {
                not_found("Reserved IP", id)
            });
        }
        if op.starts_with("delete") {
            self.remove(r, &RESERVED_IP, id)?;
            return Ok(OpOutput::empty(204));
        }
        let body = &r.input.body;
        if let Some(n) = body["name"].as_str() {
            let dup = self
                .children(r, &RESERVED_IP, sid)
                .iter()
                .any(|o| o["name"] == n && o["id"] != id);
            if dup {
                return Err(conflict(format!("Reserved IP name {n} is already in use"))
                    .with_code("validation_unique_failed"));
            }
        }
        let (v, ()) = self.records.modify(r.ctx, &RESERVED_IP.store, id, |v| {
            for k in ["name", "auto_delete"] {
                if let Some(x) = body.get(k).filter(|x| !x.is_null()) {
                    v[k] = x.clone();
                }
            }
            Ok(())
        })?;
        Ok(OpOutput::json(view(&v)))
    }

    pub(crate) fn member_target(&self, r: &Req, t: &Value) -> Result<Value, CloudError> {
        if let Some(a) = t["address"].as_str() {
            if a.parse::<std::net::Ipv4Addr>().is_err() {
                return Err(invalid(format!(
                    "target.address {a} is not an IPv4 address"
                )));
            }
            return Ok(json!({"address": a}));
        }
        let i = self.resolve(r, &INSTANCE, t)?;
        Ok(self.reference(&i))
    }

    pub(crate) fn pool_members(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let lb = r.param("load_balancer_id").to_string();
        let pool_id = r.param("pool_id").to_string();
        self.get(r, &LB, &lb)?;
        self.find(r, &POOL, &pool_id)
            .filter(|p| p["_parent"] == lb.as_str())
            .ok_or_else(|| not_found("Load balancer pool", &pool_id))?;
        let id = r.param("id").to_string();
        let body = &r.input.body;
        let members = self.children(r, &MEMBER, &pool_id);
        let port = |v: &Value| -> Result<Option<u64>, CloudError> {
            match v.get("port").filter(|p| !p.is_null()) {
                None => Ok(None),
                Some(p) => p
                    .as_u64()
                    .filter(|p| (1..=65535).contains(p))
                    .map(Some)
                    .ok_or_else(|| invalid("port must be between 1 and 65535")),
            }
        };
        let weight = |v: &Value| -> Result<Option<u64>, CloudError> {
            match v.get("weight").filter(|w| !w.is_null()) {
                None => Ok(None),
                Some(w) => w
                    .as_u64()
                    .filter(|w| *w <= 100)
                    .map(Some)
                    .ok_or_else(|| invalid("weight must be between 0 and 100")),
            }
        };
        let unique = |target: &Value, port: u64, except: &str| {
            if members
                .iter()
                .any(|m| m["target"] == *target && m["port"] == port && m["id"] != except)
            {
                Err(
                    conflict("A member with this target and port already exists")
                        .with_code("load_balancer_pool_member_duplicate"),
                )
            } else {
                Ok(())
            }
        };
        let owned = || {
            members
                .iter()
                .find(|m| m["id"] == id.as_str())
                .cloned()
                .ok_or_else(|| not_found("Load balancer pool member", &id))
        };
        match op {
            "list_load_balancer_pool_members" => Ok(OpOutput::json(
                json!({"members": members.iter().map(view).collect::<Vec<_>>()}),
            )),
            "get_load_balancer_pool_member" => Ok(OpOutput::json(view(&owned()?))),
            "create_load_balancer_pool_member" => {
                let p = port(body)?.ok_or_else(|| invalid("port is required"))?;
                let target = self.member_target(r, &body["target"])?;
                unique(&target, p, "")?;
                let mid = format!("r006-{}", self.records.uuid());
                let v = json!({
                    "id": mid, "port": p, "weight": weight(body)?.unwrap_or(50), "target": target,
                    "health": "ok", "provisioning_status": "active", "created_at": self.records.now(),
                    "href": format!("{}/load_balancers/{lb}/pools/{pool_id}/members/{mid}", r.base()),
                    "_parent": pool_id,
                });
                self.put(r, &MEMBER, &v)?;
                Ok(OpOutput::json_status(201, view(&v)))
            }
            "update_load_balancer_pool_member" => {
                let cur = owned()?;
                let p = port(body)?;
                let w = weight(body)?;
                let target = match body.get("target").filter(|t| !t.is_null()) {
                    Some(t) => Some(self.member_target(r, t)?),
                    None => None,
                };
                unique(
                    target.as_ref().unwrap_or(&cur["target"]),
                    p.unwrap_or_else(|| cur["port"].as_u64().unwrap_or(0)),
                    &id,
                )?;
                let (v, ()) = self.records.modify(r.ctx, &MEMBER.store, &id, |m| {
                    if let Some(p) = p {
                        m["port"] = json!(p);
                    }
                    if let Some(w) = w {
                        m["weight"] = json!(w);
                    }
                    if let Some(t) = &target {
                        m["target"] = t.clone();
                    }
                    Ok(())
                })?;
                Ok(OpOutput::json(view(&v)))
            }
            "delete_load_balancer_pool_member" => {
                owned()?;
                self.remove(r, &MEMBER, &id)?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(CloudError::not_implemented("vpc", op)),
        }
    }
}
