//! Instance groups. Members are ordinary instances made from the group's template; an enabled
//! autoscale manager holds the size within its bounds. Metric policies and scheduled actions are
//! records, as no metrics or clock drive them.

use crate::{
    invalid, view, Kind, Req, Vpc, IG, IG_ACTION, IG_MANAGER, IG_MEMBERSHIP, IG_POLICY, INSTANCE,
    MEMBER, POOL, SUBNET, TEMPLATE,
};
use mcle_cloud_ibm::records::conflict;
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};

const MAX_MEMBERS: u64 = 100;

impl Vpc {
    fn count_of(body: &Map<String, Value>) -> Result<Option<u64>, CloudError> {
        match body.get("membership_count").filter(|v| !v.is_null()) {
            None => Ok(None),
            Some(v) => v
                .as_u64()
                .filter(|n| *n <= MAX_MEMBERS)
                .map(Some)
                .ok_or_else(|| {
                    invalid(format!("membership_count must be from 0 to {MAX_MEMBERS}"))
                }),
        }
    }

    fn group_subnets(&self, r: &Req, v: &Value) -> Result<(Vec<Value>, Value), CloudError> {
        let list = v
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| invalid("subnets must name at least one subnet"))?;
        let mut refs = Vec::new();
        let mut vpc = Value::Null;
        for s in list {
            let s = self.resolve(r, &SUBNET, s)?;
            if !vpc.is_null() && vpc["id"] != s["vpc"]["id"] {
                return Err(invalid("The subnets must belong to one VPC"));
            }
            vpc = s["vpc"].clone();
            refs.push(self.reference(&s));
        }
        Ok((refs, vpc))
    }

    /// The pool a group's members join, checked together with the port they serve.
    fn group_pool(
        &self,
        r: &Req,
        body: &Map<String, Value>,
    ) -> Result<Option<(Value, u64)>, CloudError> {
        let Some(id) = body.get("load_balancer_pool").and_then(crate::id_of) else {
            return Ok(None);
        };
        if id.is_empty() {
            return Ok(None);
        }
        let pool = self.get(r, &POOL, id)?;
        let port = body
            .get("application_port")
            .and_then(Value::as_u64)
            .filter(|p| (1..=65535).contains(p))
            .ok_or_else(|| invalid("application_port is required with load_balancer_pool"))?;
        Ok(Some((pool, port)))
    }

    pub(crate) fn create_group(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let template = body
            .get("instance_template")
            .ok_or_else(|| invalid("instance_template is required"))?;
        let template = self.resolve(r, &TEMPLATE, template)?;
        let (subnets, vpc) = self.group_subnets(r, body.get("subnets").unwrap_or(&Value::Null))?;
        let count = Self::count_of(&body)?.unwrap_or(0);
        let pool = self.group_pool(r, &body)?;
        let mut rest = Map::new();
        for k in ["name", "resource_group"] {
            if let Some(v) = body.get(k) {
                rest.insert(k.into(), v.clone());
            }
        }
        let mut v = self.skeleton(r, &IG, rest, None)?;
        v.insert("instance_template".into(), self.reference(&template));
        v.insert("subnets".into(), json!(subnets));
        v.insert("vpc".into(), vpc);
        v.insert("updated_at".into(), v["created_at"].clone());
        if let Some((p, port)) = pool {
            v.insert("load_balancer_pool".into(), self.reference(&p));
            v.insert("application_port".into(), json!(port));
        }
        let v = Value::Object(v);
        self.put(r, &IG, &v)?;
        if let Err(e) = self.scale(r, &v, count) {
            self.drop_group(r, &v)?;
            return Err(e);
        }
        Ok(v)
    }

    pub(crate) fn members_of(&self, r: &Req, group: &str) -> Vec<Value> {
        self.children(r, &IG_MEMBERSHIP, group)
    }

    fn scale(&self, r: &Req, group: &Value, count: u64) -> Result<(), CloudError> {
        let id = group["id"].as_str().unwrap_or_default();
        let mut members = self.members_of(r, id);
        while members.len() as u64 > count {
            if let Some(m) = members.pop() {
                self.drop_member(r, &m, true)?;
            }
        }
        for n in members.len() as u64..count {
            self.add_member(r, group, n)?;
        }
        Ok(())
    }

    fn add_member(&self, r: &Req, group: &Value, n: u64) -> Result<(), CloudError> {
        let gid = group["id"].as_str().unwrap_or_default();
        let subnets = group["subnets"].as_array().cloned().unwrap_or_default();
        let subnet = self.resolve(r, &SUBNET, &subnets[n as usize % subnets.len().max(1)])?;
        let suffix = self.records.uuid();
        let gname = group["name"].as_str().unwrap_or_default();
        let name = format!("{gname}-{}", &suffix[..8]);
        let nic = json!({"subnet": {"id": subnet["id"]}});
        let template = self.get(
            r,
            &TEMPLATE,
            group["instance_template"]["id"]
                .as_str()
                .unwrap_or_default(),
        )?;
        let nic_key = if template["primary_network_attachment"].is_object() {
            (
                "primary_network_attachment",
                json!({"virtual_network_interface": nic}),
            )
        } else {
            ("primary_network_interface", nic)
        };
        let mut over = Map::new();
        over.insert("name".into(), json!(name));
        over.insert("zone".into(), json!({"name": subnet["zone"]["name"]}));
        over.insert("vpc".into(), json!({"id": group["vpc"]["id"]}));
        over.insert(nic_key.0.into(), nic_key.1);
        let body = self.expand_template(r, &group["instance_template"], &over)?;
        let instance = self.create_instance(r, body)?;
        let mut m = self.skeleton(r, &IG_MEMBERSHIP, Map::new(), Some(gid))?;
        m.insert("name".into(), json!(name));
        m.insert("instance".into(), self.reference(&instance));
        m.insert(
            "instance_template".into(),
            group["instance_template"].clone(),
        );
        m.insert("delete_instance_on_membership_delete".into(), json!(true));
        m.insert("status".into(), json!("healthy"));
        m.insert("updated_at".into(), m["created_at"].clone());
        if let Some(pool) = group["load_balancer_pool"]["id"].as_str() {
            let p = self.get(r, &POOL, pool)?;
            let mid = format!("r006-{}", self.records.uuid());
            let href = format!(
                "{}/load_balancers/{}/pools/{pool}/members/{mid}",
                r.base(),
                p["_parent"].as_str().unwrap_or_default()
            );
            let member = json!({"id": mid, "href": href, "port": group["application_port"],
                "weight": 50, "target": self.reference(&instance), "health": "ok",
                "provisioning_status": "active", "created_at": self.records.now(), "_parent": pool});
            self.put(r, &MEMBER, &member)?;
            m.insert("pool_member".into(), json!({"id": mid, "href": href}));
        }
        self.put(r, &IG_MEMBERSHIP, &Value::Object(m))
    }

    fn drop_member(&self, r: &Req, m: &Value, delete_instance: bool) -> Result<(), CloudError> {
        if let Some(pm) = m["pool_member"]["id"].as_str() {
            if self.find(r, &MEMBER, pm).is_some() {
                self.remove(r, &MEMBER, pm)?;
            }
        }
        self.remove(r, &IG_MEMBERSHIP, m["id"].as_str().unwrap_or_default())?;
        if delete_instance {
            let iid = m["instance"]["id"].as_str().unwrap_or_default();
            if let Some(i) = self.find(r, &INSTANCE, iid) {
                self.delete_instance(r, &i)?;
            }
        }
        Ok(())
    }

    pub(crate) fn drop_group(&self, r: &Req, group: &Value) -> Result<(), CloudError> {
        let id = group["id"].as_str().unwrap_or_default();
        self.scale(r, group, 0)?;
        self.cascade(r, &IG, id)
    }

    /// The bounds of the group's enabled autoscale manager.
    fn bounds(&self, r: &Req, group: &str) -> Option<(u64, u64)> {
        self.children(r, &IG_MANAGER, group)
            .into_iter()
            .find(|m| m["manager_type"] == "autoscale" && m["management_enabled"] == true)
            .map(|m| {
                (
                    m["min_membership_count"].as_u64().unwrap_or(1),
                    m["max_membership_count"].as_u64().unwrap_or(MAX_MEMBERS),
                )
            })
    }

    pub(crate) fn update_group(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        let group = self.get(r, &IG, id)?;
        let body = r.input.body.as_object().cloned().unwrap_or_default();
        let mut patch = Map::new();
        if let Some(n) = body.get("name").and_then(Value::as_str) {
            if self
                .all(r, &IG)
                .iter()
                .any(|o| o["name"] == n && o["id"] != id)
            {
                return Err(
                    conflict(format!("Instance group name {n} is already in use"))
                        .with_code("validation_unique_failed"),
                );
            }
            patch.insert("name".into(), json!(n));
        }
        if let Some(t) = body.get("instance_template").filter(|t| !t.is_null()) {
            let t = self.resolve(r, &TEMPLATE, t)?;
            patch.insert("instance_template".into(), self.reference(&t));
        }
        if let Some(s) = body.get("subnets").filter(|s| !s.is_null()) {
            let (refs, vpc) = self.group_subnets(r, s)?;
            if vpc["id"] != group["vpc"]["id"] {
                return Err(invalid("The subnets must belong to the group's VPC"));
            }
            patch.insert("subnets".into(), json!(refs));
        }
        if body.contains_key("load_balancer_pool") || body.contains_key("application_port") {
            let mut merged = group.as_object().cloned().unwrap_or_default();
            for (k, v) in &body {
                merged.insert(k.clone(), v.clone());
            }
            let pool = self.group_pool(r, &merged)?;
            let same = pool.as_ref().map(|p| &p.0["id"])
                == Some(&group["load_balancer_pool"]["id"])
                && pool.as_ref().map(|p| p.1) == group["application_port"].as_u64();
            if !same && !(pool.is_none() && group["load_balancer_pool"].is_null()) {
                if !self.members_of(r, id).is_empty() {
                    return Err(conflict(
                        "Set membership_count to 0 before changing the load balancer pool",
                    )
                    .with_code("instance_group_has_memberships"));
                }
                let (p, port) = match pool {
                    Some((p, port)) => (self.reference(&p), json!(port)),
                    None => (Value::Null, Value::Null),
                };
                patch.insert("load_balancer_pool".into(), p);
                patch.insert("application_port".into(), port);
            }
        }
        let count = Self::count_of(&body)?;
        if let (Some(c), Some((min, max))) = (count, self.bounds(r, id)) {
            if c < min || c > max {
                return Err(invalid(format!(
                    "membership_count must be from {min} to {max} while a manager is enabled"
                )));
            }
        }
        patch.insert("updated_at".into(), json!(self.records.now()));
        let (group, ()) = self.records.modify(r.ctx, &IG.store, id, |v| {
            if let Some(m) = v.as_object_mut() {
                for (k, x) in patch {
                    if x.is_null() {
                        m.remove(&k);
                    } else {
                        m.insert(k, x);
                    }
                }
            }
            Ok(())
        })?;
        if let Some(c) = count {
            self.scale(r, &group, c)?;
        }
        Ok(OpOutput::json(self.render(r, &IG, &group)))
    }

    pub(crate) fn create_manager(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
        group: &str,
    ) -> Result<Value, CloudError> {
        let ty = body
            .get("manager_type")
            .and_then(Value::as_str)
            .unwrap_or("autoscale")
            .to_string();
        if !matches!(ty.as_str(), "autoscale" | "scheduled") {
            return Err(invalid(format!("Unknown manager_type {ty}")));
        }
        if ty == "autoscale"
            && body
                .get("max_membership_count")
                .and_then(Value::as_u64)
                .is_none()
        {
            return Err(invalid("max_membership_count is required"));
        }
        body.insert("manager_type".into(), json!(ty));
        body.entry("management_enabled").or_insert(json!(true));
        if ty == "autoscale" {
            body.entry("min_membership_count").or_insert(json!(1));
            body.entry("aggregation_window").or_insert(json!(90));
            body.entry("cooldown").or_insert(json!(300));
            check_bounds(&body)?;
        }
        if self
            .children(r, &IG_MANAGER, group)
            .iter()
            .any(|m| m["manager_type"] == ty.as_str())
        {
            return Err(conflict(format!("The group already has a {ty} manager"))
                .with_code("instance_group_manager_exists"));
        }
        let mut v = self.skeleton(r, &IG_MANAGER, body, Some(group))?;
        v.insert("updated_at".into(), v["created_at"].clone());
        let v = Value::Object(v);
        self.put(r, &IG_MANAGER, &v)?;
        self.apply_bounds(r, group)?;
        Ok(v)
    }

    pub(crate) fn update_manager(
        &self,
        r: &Req,
        kind: &'static Kind,
        id: &str,
    ) -> Result<OpOutput, CloudError> {
        let cur = self.owned(r, kind, id)?;
        let body = r.input.body.as_object().cloned().unwrap_or_default();
        let mut merged = cur.as_object().cloned().unwrap_or_default();
        for (k, v) in &body {
            merged.insert(k.clone(), v.clone());
        }
        check_bounds(&merged)?;
        let out = self.update(r, kind, id)?;
        self.apply_bounds(r, r.param("instance_group_id"))?;
        Ok(out)
    }

    fn apply_bounds(&self, r: &Req, group: &str) -> Result<(), CloudError> {
        let Some((min, max)) = self.bounds(r, group) else {
            return Ok(());
        };
        let count = self.members_of(r, group).len() as u64;
        let want = count.max(min).min(max);
        if want != count {
            let group = self.get(r, &IG, group)?;
            self.scale(r, &group, want)?;
        }
        Ok(())
    }

    pub(crate) fn create_policy(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
        manager: &str,
    ) -> Result<Value, CloudError> {
        let metric = body.get("metric_type").and_then(Value::as_str);
        if !metric.is_some_and(|m| matches!(m, "cpu" | "memory" | "network_in" | "network_out")) {
            return Err(invalid(
                "metric_type must be cpu, memory, network_in or network_out",
            ));
        }
        if body.get("metric_value").and_then(Value::as_u64).is_none() {
            return Err(invalid("metric_value is required"));
        }
        body.entry("policy_type").or_insert(json!("target"));
        let mut v = self.skeleton(r, &IG_POLICY, body, Some(manager))?;
        v.insert("updated_at".into(), v["created_at"].clone());
        let v = Value::Object(v);
        self.put(r, &IG_POLICY, &v)?;
        Ok(v)
    }

    pub(crate) fn create_action(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
        manager: &str,
    ) -> Result<Value, CloudError> {
        let m = self.get(r, &IG_MANAGER, manager)?;
        if m["manager_type"] != "scheduled" {
            return Err(invalid("Only a scheduled manager takes actions"));
        }
        if !body.contains_key("run_at") && !body.contains_key("cron_spec") {
            return Err(invalid("run_at or cron_spec is required"));
        }
        if !body.contains_key("group") && !body.contains_key("manager") {
            return Err(invalid("group or manager is required"));
        }
        body.insert("status".into(), json!("active"));
        body.insert("action_type".into(), json!("scheduled"));
        body.insert("auto_delete".into(), json!(!body.contains_key("cron_spec")));
        body.entry("auto_delete_timeout").or_insert(json!(24));
        let mut v = self.skeleton(r, &IG_ACTION, body, Some(manager))?;
        v.insert("updated_at".into(), v["created_at"].clone());
        let v = Value::Object(v);
        self.put(r, &IG_ACTION, &v)?;
        Ok(v)
    }

    pub(crate) fn change_membership(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let gid = r.param("instance_group_id").to_string();
        self.get(r, &IG, &gid)?;
        match op {
            "delete_instance_group_memberships" => {
                for m in self.members_of(r, &gid) {
                    let delete = m["delete_instance_on_membership_delete"] == true;
                    self.drop_member(r, &m, delete)?;
                }
            }
            "delete_instance_group_load_balancer" => {
                for m in self.members_of(r, &gid) {
                    if let Some(pm) = m["pool_member"]["id"].as_str() {
                        if self.find(r, &MEMBER, pm).is_some() {
                            self.remove(r, &MEMBER, pm)?;
                        }
                    }
                    let mid = m["id"].as_str().unwrap_or_default();
                    self.records.modify(r.ctx, &IG_MEMBERSHIP.store, mid, |v| {
                        if let Some(o) = v.as_object_mut() {
                            o.remove("pool_member");
                        }
                        Ok(())
                    })?;
                }
                self.records.modify(r.ctx, &IG.store, &gid, |v| {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("load_balancer_pool");
                        o.remove("application_port");
                    }
                    Ok(())
                })?;
            }
            _ => {
                let m = self.owned(r, &IG_MEMBERSHIP, r.param("id"))?;
                let delete = m["delete_instance_on_membership_delete"] == true;
                self.drop_member(r, &m, delete)?;
            }
        }
        Ok(OpOutput::empty(204))
    }

    pub(crate) fn render_group(&self, r: &Req, v: &Value) -> Value {
        let id = v["id"].as_str().unwrap_or_default();
        let mut out = view(v);
        out["membership_count"] = json!(self.members_of(r, id).len());
        out["managers"] = json!(self
            .children(r, &IG_MANAGER, id)
            .iter()
            .map(|m| self.reference(m))
            .collect::<Vec<_>>());
        out
    }

    /// `409` while a group still uses the resource `id`.
    pub(crate) fn check_group_use(&self, r: &Req, id: &str) -> Result<(), CloudError> {
        let used = self.all(r, &IG).iter().any(|g| {
            g["instance_template"]["id"] == id
                || g["load_balancer_pool"]["id"] == id
                || g["subnets"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|x| x["id"] == id))
                || g["load_balancer_pool"]["id"]
                    .as_str()
                    .and_then(|p| self.find(r, &POOL, p))
                    .is_some_and(|p| p["_parent"] == id)
        });
        if used {
            return Err(conflict(format!("{id} is in use by an instance group"))
                .with_code("resource_in_use"));
        }
        Ok(())
    }

    /// Forgets the memberships of an instance deleted on its own.
    pub(crate) fn forget_member(&self, r: &Req, instance: &str) -> Result<(), CloudError> {
        for m in self.all(r, &IG_MEMBERSHIP) {
            if m["instance"]["id"] == instance {
                self.drop_member(r, &m, false)?;
            }
        }
        Ok(())
    }
}

fn check_bounds(m: &Map<String, Value>) -> Result<(), CloudError> {
    let n = |k: &str| m.get(k).and_then(Value::as_u64);
    if let (Some(min), Some(max)) = (n("min_membership_count"), n("max_membership_count")) {
        if min < 1 || min > max || max > MAX_MEMBERS {
            return Err(invalid(format!(
                "Membership bounds must satisfy 1 <= min <= max <= {MAX_MEMBERS}"
            )));
        }
    }
    Ok(())
}
