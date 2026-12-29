#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::databases::{self, ADMIN};
use mcle_cloud_ibm::records::{self, crn_instance, Kind, Records, RESOURCE_INSTANCE};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::sync::Arc;

/// Settings of a deployment that the resource instance does not hold.
static STATE: Kind = Kind::new("icd.deployment", "Deployment");
static TASK: Kind = Kind::new("icd.task", "Task");
static BACKUP: Kind = Kind::new("icd.backup", "Backup");

const TYPES: [&str; 7] = [
    "postgresql",
    "mysql",
    "redis",
    "mongodb",
    "elasticsearch",
    "etcd",
    "rabbitmq",
];

const REGIONS: [&str; 10] = [
    "us-south", "us-east", "ca-tor", "br-sao", "eu-de", "eu-gb", "eu-es", "jp-tok", "jp-osa",
    "au-syd",
];

/// Deployments are the resource controller's `databases-for-*` and `messages-for-rabbitmq`
/// instances. Changes complete at once and are reported as finished tasks.
pub struct CloudDatabases {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CloudDatabases {
        records: Records::new(host),
    })
}

fn kind_of(service: &str) -> Option<&'static str> {
    Some(match service {
        "databases-for-postgresql" => "postgresql",
        "databases-for-mysql" => "mysql",
        "databases-for-redis" => "redis",
        "databases-for-mongodb" => "mongodb",
        "databases-for-elasticsearch" => "elasticsearch",
        "databases-for-etcd" => "etcd",
        "messages-for-rabbitmq" => "rabbitmq",
        _ => return None,
    })
}

fn versions(kind: &str) -> &'static [&'static str] {
    match kind {
        "postgresql" => &["13", "14", "15", "16"],
        "mysql" => &["8.0", "8.4"],
        "redis" => &["6.2", "7.2"],
        "mongodb" => &["6.0", "7.0"],
        "elasticsearch" => &["8.12", "8.15"],
        "etcd" => &["3.5"],
        _ => &["3.13"],
    }
}

fn bad(msg: impl Into<String>) -> CloudError {
    records::invalid(msg)
}

fn check_password(p: &str) -> Result<(), CloudError> {
    if p.len() >= 15
        && p.chars().any(|c| c.is_ascii_alphabetic())
        && p.chars().any(|c| c.is_ascii_digit())
    {
        return Ok(());
    }
    Err(bad(
        "The password must be at least 15 characters long and contain a letter and a number.",
    ))
}

fn user_type(input: &OpInput) -> Result<String, CloudError> {
    match input.param("user_type").unwrap_or("database") {
        t @ ("database" | "ops_manager" | "read_only_replica") => Ok(t.to_string()),
        t => Err(bad(format!("Unknown user type {t}."))),
    }
}

/// An allowlist entry: an IP address or a CIDR block, with an optional description.
fn check_entry(e: &Value) -> Result<(), CloudError> {
    let address = e["address"].as_str().unwrap_or_default();
    let (ip, prefix) = match address.split_once('/') {
        Some((ip, p)) => (ip, Some(p)),
        None => (address, None),
    };
    let ok = ip.parse::<IpAddr>().is_ok_and(|ip| {
        let max = if ip.is_ipv4() { 32 } else { 128 };
        prefix.is_none_or(|p| p.parse::<u32>().is_ok_and(|p| p <= max))
    });
    if !ok {
        return Err(bad(format!(
            "'{address}' is not an IP address or CIDR block."
        )));
    }
    if !(e["description"].is_null() || e["description"].is_string()) {
        return Err(bad("description must be a string"));
    }
    Ok(())
}

/// The entity tag of an allowlist, for `If-Match` on a replacement.
fn etag(list: &Value) -> String {
    let h = list
        .to_string()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("\"{h:016x}\"")
}

/// One resource of a scaling request against the group's current limits.
fn check_scale(res: &str, field: &str, v: &Value, current: &Value) -> Result<i64, CloudError> {
    let n = v
        .as_i64()
        .ok_or_else(|| bad(format!("{res}.{field} must be an integer.")))?;
    let unit = field.trim_start_matches("allocation_");
    let of = |name: &str| current[format!("{name}_{unit}")].as_i64();
    if of("minimum").is_some_and(|m| n < m) || of("maximum").is_some_and(|m| n > m) {
        return Err(bad(format!("{res}.{field} is outside the allowed range.")));
    }
    if unit == "mb" && of("step_size").is_some_and(|step| step > 0 && n % step != 0) {
        return Err(bad(format!(
            "{res}.{field} must be a multiple of the step size."
        )));
    }
    if current["can_scale_down"] == false && current[field].as_i64().is_some_and(|c| n < c) {
        return Err(bad(format!("{res} cannot be scaled down.")));
    }
    Ok(n)
}

fn default_groups(kind: &str) -> Value {
    let members = if kind == "mysql" { 3 } else { 2 };
    json!([{
        "id": "member",
        "count": members,
        "members": {"units": "count", "allocation_count": members, "minimum_count": members, "maximum_count": 20,
            "step_size_count": 1, "is_adjustable": true, "is_optional": false, "can_scale_down": false},
        "memory": {"units": "mb", "allocation_mb": 8192, "minimum_mb": 2048, "maximum_mb": 229_376, "step_size_mb": 256,
            "is_adjustable": true, "is_optional": false, "can_scale_down": true,
            "cpu_enforcement_ratio_ceiling_mb": 16384, "cpu_enforcement_ratio_mb": 8192},
        "cpu": {"units": "count", "allocation_count": 0, "minimum_count": 0, "maximum_count": 56, "step_size_count": 2,
            "is_adjustable": true, "is_optional": true, "can_scale_down": true},
        "disk": {"units": "mb", "allocation_mb": 10240, "minimum_mb": 5120, "maximum_mb": 7_340_032, "step_size_mb": 1024,
            "is_adjustable": true, "is_optional": false, "can_scale_down": false},
        "host_flavor": {"id": "multitenant", "name": "multitenant", "hosting_size": ""},
    }])
}

fn default_autoscaling() -> Value {
    json!({
        "disk": {
            "scalers": {
                "capacity": {"enabled": false, "free_space_less_than_percent": 10},
                "io_utilization": {"enabled": false, "over_period": "30m", "above_percent": 45},
            },
            "rate": {"increase_percent": 10, "period_seconds": 900, "limit_mb_per_member": 3_670_016, "units": "mb"},
        },
        // The Terraform provider cannot read a deployment whose conditions lack `cpu`.
        "cpu": {
            "scalers": {},
            "rate": {"increase_percent": 10, "period_seconds": 900, "limit_count_per_member": 30, "units": "count"},
        },
        "memory": {
            "scalers": {"io_utilization": {"enabled": false, "over_period": "30m", "above_percent": 45}},
            "rate": {"increase_percent": 10, "period_seconds": 900, "limit_mb_per_member": 200_448, "units": "mb"},
        },
    })
}

/// Whether `patch` only names fields of `shape`, each with a value of the same type.
fn fits(shape: &Value, patch: &Value) -> bool {
    match (shape, patch) {
        (Value::Object(s), Value::Object(p)) => {
            p.iter().all(|(k, v)| s.get(k).is_some_and(|s| fits(s, v)))
        }
        (Value::Bool(_), Value::Bool(_)) | (Value::String(_), Value::String(_)) => true,
        (Value::Number(_), Value::Number(n)) => n.is_u64(),
        _ => false,
    }
}

/// Copies `patch` into `body`, recursing into objects.
fn merge(body: &mut Value, patch: &Value) {
    match (body, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, p) => *b = p.clone(),
    }
}

fn check_group(state: &Value, input: &OpInput) -> Result<(), CloudError> {
    let group = input.param("group_id").unwrap_or("member");
    state["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|g| g["id"] == group)
        .then_some(())
        .ok_or_else(|| not_found("Group", group))
}

impl CloudDatabases {
    fn deployment(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<(Value, &'static str), CloudError> {
        self.records
            .find(ctx, &RESOURCE_INSTANCE, crn_instance(id))
            .filter(|i| i["state"] != "removed")
            .and_then(|i| {
                let kind = kind_of(i["resource_id"].as_str().unwrap_or_default())?;
                Some((i, kind))
            })
            .ok_or_else(|| not_found("Deployment", id))
    }

    /// The deployment's settings record, created with defaults on first use.
    fn state(&self, ctx: &RequestContext, inst: &Value, kind: &str) -> Result<Value, CloudError> {
        let guid = inst["guid"].as_str().unwrap_or_default();
        if let Some(s) = self.records.find(ctx, &STATE, guid) {
            return Ok(s);
        }
        let s = json!({
            "groups": default_groups(kind),
            "autoscaling": default_autoscaling(),
            "allowlist": [],
            "configuration": {},
            "users": {"database": {ADMIN: {}}},
        });
        // Another request may have created it just now.
        match self.records.create(ctx, &STATE, guid, s) {
            Ok(s) => Ok(s),
            Err(_) => self.records.get(ctx, &STATE, guid),
        }
    }

    fn update_state(
        &self,
        ctx: &RequestContext,
        inst: &Value,
        kind: &str,
        change: impl FnOnce(&mut Value) -> Result<(), CloudError>,
    ) -> Result<(), CloudError> {
        self.state(ctx, inst, kind)?;
        self.records
            .modify(
                ctx,
                &STATE,
                inst["guid"].as_str().unwrap_or_default(),
                change,
            )
            .map(|_| ())
    }

    /// A finished task for a change to the deployment.
    fn task(
        &self,
        ctx: &RequestContext,
        inst: &Value,
        description: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = format!(
            "{}:{}",
            inst["crn"]
                .as_str()
                .unwrap_or_default()
                .trim_end_matches(':'),
            self.records.uuid()
        );
        let task = json!({
            "id": id, "description": description, "status": "completed",
            "deployment_id": inst["crn"], "progress_percent": 100, "created_at": self.records.now(),
        });
        self.records.put(ctx, &TASK, &id, &task)?;
        Ok(OpOutput::json_status(202, json!({ "task": task })))
    }

    async fn connection(
        &self,
        ctx: &RequestContext,
        inst: &Value,
        kind: &str,
        user: &str,
        password: Option<&str>,
    ) -> Result<Value, CloudError> {
        let ep = databases::ensure(self.records.host(), ctx, inst).await?;
        let (host, port, user, secret) = match &ep {
            Some(ep) if ep.external => (
                ep.host.clone(),
                ep.port,
                ep.user.clone(),
                Some(ep.password.clone()),
            ),
            Some(ep) => (
                ep.host.clone(),
                ep.port,
                user.to_string(),
                password.map(str::to_string),
            ),
            None => (
                format!(
                    "{}.databases.appdomain.cloud",
                    inst["guid"].as_str().unwrap_or_default()
                ),
                match kind {
                    "mysql" => 32_250,
                    "redis" => 31_456,
                    _ => 31_045,
                },
                user.to_string(),
                password.map(str::to_string),
            ),
        };
        let user = if kind == "redis" && ep.as_ref().is_some_and(|e| !e.external) {
            String::new()
        } else {
            user
        };
        let database = ep
            .as_ref()
            .filter(|e| e.external)
            .map(|e| e.database.as_str());
        let conn = databases::connection(
            inst,
            &host,
            port,
            &user,
            secret.as_deref(),
            ep.is_some(),
            database,
        );
        Ok(json!({ "connection": conn }))
    }

    async fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let ok = |v: Value| Ok(OpOutput::json(v));
        match op {
            "list_deployables" => {
                let list: Vec<Value> = TYPES
                    .iter()
                    .map(|k| {
                        let vs = versions(k);
                        json!({"type": k, "versions": vs.iter().map(|v| json!({
                            "version": v, "status": "stable", "is_preferred": Some(v) == vs.last(), "transitions": [],
                        })).collect::<Vec<_>>()})
                    })
                    .collect();
                return ok(json!({ "deployables": list }));
            }
            "list_regions" => return ok(json!({ "regions": REGIONS })),
            "get_default_scaling_groups" => {
                let kind = input.param("type").unwrap_or_default();
                if !TYPES.contains(&kind) {
                    return Err(not_found("Deployment type", kind));
                }
                return ok(json!({ "groups": default_groups(kind) }));
            }
            "get_task" => {
                let id = input.param("id").unwrap_or_default();
                let t = self.records.get(ctx, &TASK, id)?;
                return ok(json!({ "task": t }));
            }
            "get_backup_info" => {
                let id = input.param("backup_id").unwrap_or_default();
                return ok(json!({ "backup": self.records.get(ctx, &BACKUP, id)? }));
            }
            _ => {}
        }
        let (inst, kind) = self.deployment(ctx, input.param("id").unwrap_or_default())?;
        let crn = inst["crn"].clone();
        match op {
            "get_deployment_v4" => ok(json!({"deployment": {
                "id": crn, "name": inst["name"], "type": kind, "version": databases::version(&inst),
                "admin_username": ADMIN,
                "platform_options": {"key_protect_key_id": "", "disk_encryption_key_crn": "", "backup_encryption_key_crn": ""},
            }})),
            "get_configuration_schema" => ok(json!({"schema": {}})),
            "get_deployment_info" => ok(json!({"deployment": {
                "id": crn, "name": inst["name"], "type": kind, "version": databases::version(&inst),
                "platform_options": {"key_protect_key_id": "", "disk_encryption_key_crn": "", "backup_encryption_key_crn": ""},
                "admin_usernames": {"database": ADMIN},
                "enable_public_endpoints": inst["parameters"]["service-endpoints"] != "private",
                "enable_private_endpoints": inst["parameters"]["service-endpoints"].as_str().is_some_and(|e| e != "public"),
            }})),
            "create_database_user" => {
                let user = input.body.get("user").cloned().unwrap_or_default();
                let name = user["username"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| bad("user.username is required"))?;
                let password = user["password"]
                    .as_str()
                    .ok_or_else(|| bad("user.password is required"))?;
                check_password(password)?;
                let ty = user_type(input)?;
                if self.state(ctx, &inst, kind)?["users"][&ty]
                    .get(name)
                    .is_some()
                {
                    return Err(records::conflict(format!("User {name} already exists.")));
                }
                if let Some(ep) = databases::ensure(self.records.host(), ctx, &inst).await? {
                    databases::login(self.records.host(), ctx, &inst, &ep, name, password).await?;
                }
                let name = name.to_string();
                self.update_state(ctx, &inst, kind, |s| {
                    if s["users"][&ty].get(&name).is_some() {
                        return Err(records::conflict(format!("User {name} already exists.")));
                    }
                    s["users"][&ty][&name] = json!({});
                    Ok(())
                })?;
                self.task(ctx, &inst, "Creating user.")
            }
            "update_user" => {
                let name = input.param("username").unwrap_or_default().to_string();
                let ty = user_type(input)?;
                if self.state(ctx, &inst, kind)?["users"][&ty]
                    .get(&name)
                    .is_none()
                {
                    return Err(not_found("User", &name));
                }
                let (password, role) = (
                    input.body["user"]["password"].as_str(),
                    input.body["user"]["role"].as_str(),
                );
                if password.is_none() && role.is_none() {
                    return Err(bad("user.password or user.role is required"));
                }
                if let Some(p) = password {
                    check_password(p)?;
                    if let Some(ep) = databases::ensure(self.records.host(), ctx, &inst).await? {
                        databases::login(self.records.host(), ctx, &inst, &ep, &name, p).await?;
                    }
                }
                self.task(ctx, &inst, "Updating user.")
            }
            "delete_database_user" => {
                let name = input.param("username").unwrap_or_default().to_string();
                let ty = user_type(input)?;
                if name == ADMIN {
                    return Err(bad("The admin user cannot be deleted."));
                }
                self.update_state(ctx, &inst, kind, |s| {
                    s["users"][&ty]
                        .as_object_mut()
                        .and_then(|u| u.remove(&name))
                        .map(|_| ())
                        .ok_or_else(|| not_found("User", &name))
                })?;
                self.task(ctx, &inst, "Deleting user.")
            }
            "get_connection" | "complete_connection" => {
                let user = input.param("user_id").unwrap_or(ADMIN);
                let ty = user_type(input)?;
                let endpoint = input.param("endpoint_type").unwrap_or("public");
                if !matches!(endpoint, "public" | "private") {
                    return Err(bad("endpoint_type must be public or private."));
                }
                let enabled = inst["parameters"]["service-endpoints"].as_str();
                if enabled.is_some_and(|e| e != "public-and-private" && e != endpoint) {
                    return Err(bad(format!("The deployment has no {endpoint} endpoint.")));
                }
                if self.state(ctx, &inst, kind)?["users"][&ty]
                    .get(user)
                    .is_none()
                {
                    return Err(not_found("User", user));
                }
                let password = input.body.get("password").and_then(Value::as_str);
                ok(self.connection(ctx, &inst, kind, user, password).await?)
            }
            "update_database_configuration" => {
                let cfg = input
                    .body
                    .get("configuration")
                    .cloned()
                    .ok_or_else(|| bad("configuration is required"))?;
                self.update_state(ctx, &inst, kind, |s| {
                    merge(&mut s["configuration"], &cfg);
                    Ok(())
                })?;
                self.task(ctx, &inst, "Applying configuration changes.")
            }
            "list_remotes" => ok(json!({"remotes": {"leader": "", "replicas": []}})),
            "list_deployment_tasks" => {
                let tasks = self.records.children(
                    ctx,
                    &TASK,
                    "deployment_id",
                    crn.as_str().unwrap_or_default(),
                );
                ok(json!({ "tasks": tasks }))
            }
            "list_deployment_backups" => {
                let backups = self.records.children(
                    ctx,
                    &BACKUP,
                    "deployment_id",
                    crn.as_str().unwrap_or_default(),
                );
                ok(json!({ "backups": backups }))
            }
            "start_ondemand_backup" => {
                let id = format!(
                    "{}:backup:{}",
                    crn.as_str().unwrap_or_default().trim_end_matches(':'),
                    self.records.uuid()
                );
                let b = json!({
                    "id": id, "deployment_id": crn, "type": "on_demand", "status": "completed",
                    "is_downloadable": true, "is_restorable": true, "created_at": self.records.now(),
                });
                self.records.put(ctx, &BACKUP, &id, &b)?;
                self.task(ctx, &inst, "Creating an on-demand backup.")
            }
            "get_pitr_data" => {
                if !matches!(kind, "postgresql" | "mysql" | "mongodb") {
                    return Err(bad(format!(
                        "Point-in-time recovery is not available for {kind}."
                    )));
                }
                ok(json!({"point_in_time_recovery_data": {
                    "earliest_point_in_time_recovery_time": inst["created_at"],
                }}))
            }
            "list_deployment_scaling_groups" => {
                ok(json!({ "groups": self.state(ctx, &inst, kind)?["groups"] }))
            }
            "set_deployment_scaling_group" => {
                let group = input.param("group_id").unwrap_or("member").to_string();
                let patch = input
                    .body
                    .get("group")
                    .cloned()
                    .ok_or_else(|| bad("group is required"))?;
                self.update_state(ctx, &inst, kind, |s| {
                    let g = s["groups"]
                        .as_array_mut()
                        .and_then(|gs| gs.iter_mut().find(|g| g["id"] == group.as_str()))
                        .ok_or_else(|| not_found("Group", &group))?;
                    for (res, field) in [
                        ("members", "allocation_count"),
                        ("memory", "allocation_mb"),
                        ("cpu", "allocation_count"),
                        ("disk", "allocation_mb"),
                    ] {
                        if let Some(v) = patch[res].get(field) {
                            let n = check_scale(res, field, v, &g[res])?;
                            g[res][field] = json!(n);
                        }
                    }
                    if let Some(n) = patch["members"].get("allocation_count") {
                        g["count"] = n.clone();
                    }
                    if let Some(h) = patch["host_flavor"].get("id") {
                        g["host_flavor"] = json!({"id": h, "name": h, "hosting_size": ""});
                    }
                    Ok(())
                })?;
                self.task(ctx, &inst, "Scaling deployment.")
            }
            "get_autoscaling_conditions" => {
                let state = self.state(ctx, &inst, kind)?;
                check_group(&state, input)?;
                ok(json!({ "autoscaling": state["autoscaling"] }))
            }
            "set_autoscaling_conditions" => {
                let patch = input
                    .body
                    .get("autoscaling")
                    .cloned()
                    .ok_or_else(|| bad("autoscaling is required"))?;
                if !patch.as_object().is_some_and(|p| !p.is_empty())
                    || !fits(&default_autoscaling(), &patch)
                {
                    return Err(bad(
                        "autoscaling takes the disk and memory settings it reports.",
                    ));
                }
                self.update_state(ctx, &inst, kind, |s| {
                    check_group(s, input)?;
                    merge(&mut s["autoscaling"], &patch);
                    Ok(())
                })?;
                self.task(ctx, &inst, "Setting autoscaling conditions.")
            }
            "get_allowlist" => {
                let list = self.state(ctx, &inst, kind)?["allowlist"].clone();
                let tag = etag(&list);
                Ok(OpOutput::json(json!({ "ip_addresses": list })).with_header("etag", tag))
            }
            "set_allowlist" => {
                let list = input.body.get("ip_addresses").cloned().unwrap_or(json!([]));
                list.as_array()
                    .ok_or_else(|| bad("ip_addresses must be a list"))?
                    .iter()
                    .try_for_each(check_entry)?;
                self.update_state(ctx, &inst, kind, |s| {
                    if let Some(tag) = input.header("if-match") {
                        if tag != "*" && tag != etag(&s["allowlist"]) {
                            return Err(
                                records::conflict("The allowlist has changed.").with_status(412)
                            );
                        }
                    }
                    s["allowlist"] = list;
                    Ok(())
                })?;
                self.task(ctx, &inst, "Updating allowlist.")
            }
            "add_allowlist_entry" => {
                let entry = input
                    .body
                    .get("ip_address")
                    .cloned()
                    .ok_or_else(|| bad("ip_address is required"))?;
                check_entry(&entry)?;
                self.update_state(ctx, &inst, kind, |s| {
                    let list = s["allowlist"]
                        .as_array_mut()
                        .ok_or_else(|| bad("allowlist"))?;
                    if list.iter().any(|e| e["address"] == entry["address"]) {
                        return Err(bad(format!(
                            "{} is already in the allowlist.",
                            entry["address"].as_str().unwrap_or_default()
                        )));
                    }
                    list.push(entry);
                    Ok(())
                })?;
                self.task(ctx, &inst, "Adding an allowlist entry.")
            }
            "delete_allowlist_entry" => {
                let addr = input.param("ipaddress").unwrap_or_default().to_string();
                self.update_state(ctx, &inst, kind, |s| {
                    let list = s["allowlist"]
                        .as_array_mut()
                        .ok_or_else(|| bad("allowlist"))?;
                    let n = list.len();
                    list.retain(|e| e["address"] != addr.as_str());
                    if list.len() == n {
                        return Err(not_found("Allowlist entry", &addr));
                    }
                    Ok(())
                })?;
                self.task(ctx, &inst, "Deleting an allowlist entry.")
            }
            _ => Err(CloudError::not_implemented(&ctx.service, op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CloudDatabases {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.handle(ctx, meta.name, &input).await
    }
}
